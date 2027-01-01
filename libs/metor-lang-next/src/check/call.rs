//! Checks calls.

use std::borrow::Cow;

use ruff_python_ast as ast;
use ruff_text_size::Ranged;
use salsa::Database;

use super::index::SET_SLICE;
use super::{Checked, Checker, Expr, ExprKind, Ty, default, written_default};
use crate::db::{Def, DefKind, method_name, prelude, resolve};
use crate::syntax::{Span, name_of};
use crate::types::{CALL, Instance, Mode, Param, class, init, signature, type_params};

/// An argument, as source writes it.
pub(super) struct Arg<'a> {
    name: Option<&'a str>,
    pub value: &'a ast::Expr,
    /// Whether it is a `*xs` or a `**xs`.
    unpacks: bool,
}

/// The arguments of a call, in the order of the source.
pub(super) fn args(call: &ast::ExprCall) -> impl Iterator<Item = Arg<'_>> {
    let all = call.arguments.iter_source_order();
    all.map(|arg| match arg {
        ast::ArgOrKeyword::Arg(value) => Arg {
            name: None,
            value,
            unpacks: value.is_starred_expr(),
        },
        ast::ArgOrKeyword::Keyword(keyword) => Arg {
            name: keyword.arg.as_ref().map(ast::Identifier::as_str),
            value: &keyword.value,
            unpacks: keyword.arg.is_none(),
        },
    })
}

impl<'db> Checker<'db> {
    pub(super) fn call(&mut self, call: &ast::ExprCall) -> Expr<'db> {
        let before = self.lifted();
        let result = self.call_once(call);
        let name = match split_type_args(&call.func).0 {
            ast::Expr::Attribute(func) => func.attr.as_str(),
            func => name_of(func).unwrap_or("this"),
        };
        self.applied(before, name, result)
    }

    fn call_once(&mut self, call: &ast::ExprCall) -> Expr<'db> {
        let (func, type_args) = split_type_args(&call.func);
        let at = func.range();
        if name_of(func).is_some_and(|name| self.var(name).is_some()) {
            let value = self.expr(&call.func);
            return self.call_value(value, call);
        }
        let name = match func {
            ast::Expr::Name(name) => name.id.as_str(),
            ast::Expr::Attribute(func) if self.module(&func.value).is_some() => &func.attr,
            ast::Expr::Attribute(func) => return self.call_method(func, call),
            func => {
                let value = self.expr(func);
                return self.call_value(value, call);
            }
        };
        let def = self.named(func);
        let kind = def.map(|def| def.kind(self.db));
        if let Some(type_args) = type_args.filter(|_| {
            !matches!(
                kind,
                Some(DefKind::Function | DefKind::Class | DefKind::Signal)
            )
        }) {
            return self.error(
                type_args.range(),
                format!("`{name}` has no type parameters"),
            );
        }
        let Some(def) = def else {
            let from = func.as_attribute_expr().and_then(|e| self.module(&e.value));
            return match from {
                Some(module) => self.not_in(module, name, at),
                None => self.call_builtin(name, call),
            };
        };
        match def.kind(self.db) {
            DefKind::Function | DefKind::Method => self.call_function(def, &[], None, call),
            DefKind::Class => self.make(def, call),
            DefKind::Signal => self.call_signal(def, call),
            DefKind::Enum => self.member_of(def, call),
            DefKind::Protocol => self.error(
                at,
                format!("`{name}` is a protocol; make a class that names it"),
            ),
            DefKind::Impl => self.error(at, format!("`{name}` only holds methods")),
            DefKind::Alias => self.error(at, format!("`{name}` is a type, not a function")),
            DefKind::Export => self.error(at, format!("`{name}` is a decorator, not a function")),
            DefKind::Const => self.error(at, format!("`{name}` is a constant, not a function")),
        }
    }

    /// Calls something that is a value: a function, or what has a `__call__`.
    pub(super) fn call_value(&mut self, value: Expr<'db>, call: &ast::ExprCall) -> Expr<'db> {
        let ty = self.known_ty(value.ty);
        if let Some(function) = ty.function(self.db) {
            let types = function.types(self.db);
            return self.call_function(function.def(self.db), types, None, call);
        }
        if ty == Ty::Error {
            return self.already_reported(value.span);
        }
        let Some(callee) = self.method_of(ty, CALL, value.span) else {
            let ty = ty.show(self.db);
            return self.error(value.span, format!("a `{ty}` cannot be called"));
        };
        if !signature(self.db, callee.def(self.db)).has_self {
            return self.error(value.span, "a `__call__` needs a `self`");
        }
        self.call_function(
            callee.def(self.db),
            callee.types(self.db),
            Some(value),
            call,
        )
    }

    /// Whether `func` is the builtin of this name, and nothing else is.
    pub(super) fn is_builtin(&self, func: &ast::Expr, name: &str) -> bool {
        name_of(func) == Some(name)
            && self.var(name).is_none()
            && resolve(self.db, self.file, name.into()).is_none()
    }

    fn call_builtin(&mut self, name: &str, call: &ast::ExprCall) -> Expr<'db> {
        let span = call.range;
        if let Some(ty) = Ty::number(name) {
            return match self.only_arg(name, call) {
                Some(arg) => self.convert(arg, ty, span),
                None => self.already_reported(span),
            };
        }
        match name {
            "copy" => {
                let Some(arg) = self.only_arg(name, call) else {
                    return self.already_reported(span);
                };
                let value = self.expr(arg);
                if value.ty.is_scalar() || !value.is_place(self.db) {
                    return value;
                }
                if value.ty.is_host_made(self.db) {
                    let ty = value.ty.show(self.db);
                    let message = format!("only a host can make an `{ty}`, so it cannot be copied");
                    return self.error(arg.range(), message);
                }
                Expr::new(value.ty, span, ExprKind::Copy(Box::new(value)))
            }
            "start" => self.start(call),
            "keep" => {
                let message = match self.memory {
                    Some(_) => "`keep` only works as in `name = keep(x)`",
                    None => "only a function that returns a `Signal` can `keep` something",
                };
                self.error(span, message)
            }
            "len" => match self.only_arg(name, call) {
                Some(arg) => self.len(arg, span),
                None => self.already_reported(span),
            },
            "range" | "enumerate" | "zip" => self.error(
                span,
                format!("`{name}` only works as in `for i in {name}(..)`"),
            ),
            CALLER => {
                let message = "`caller` only works as the default of a parameter or a field";
                self.error(span, message)
            }
            "borrow" | "borrow_mut" => {
                let message = format!("`{name}` only works as in `name = {name}(x)`");
                self.error(span, message)
            }
            _ => self.error(span, format!("no function is named `{name}`")),
        }
    }

    /// The argument of a builtin that takes one, which has no name.
    pub(super) fn only_arg<'a>(
        &mut self,
        name: &str,
        call: &'a ast::ExprCall,
    ) -> Option<&'a ast::Expr> {
        match (&call.arguments.args[..], &call.arguments.keywords[..]) {
            ([arg], []) if !arg.is_starred_expr() => Some(arg),
            _ => {
                self.error(call.range, format!("`{name}` takes one value"));
                None
            }
        }
    }

    fn call_method(&mut self, func: &ast::ExprAttribute, call: &ast::ExprCall) -> Expr<'db> {
        let (name, span) = (func.attr.as_str(), call.range);
        // `Class.method(..)`
        let (value, type_args) = split_type_args(&func.value);
        if let Some(def) = self.named(value)
            && matches!(
                def.kind(self.db),
                DefKind::Class | DefKind::Enum | DefKind::Alias | DefKind::Protocol
            )
        {
            let class = def.name(self.db);
            return match method(self.db, def, name) {
                Some(found) if !signature(self.db, found).has_self => {
                    self.check_private(def, name, span);
                    let types = self.type_args(def, &[], type_args);
                    self.call_function(found, &types, None, call)
                }
                None if def.kind(self.db) != DefKind::Alias => {
                    self.error(span, format!("`{class}` has no `{name}`"))
                }
                _ => self.error(span, "call a method on a value, not on its class"),
            };
        }
        if let Some(ty) = name_of(value).and_then(Ty::number)
            && self.is_builtin(value, &ty.show(self.db))
        {
            return self.call_number(ty, func, call);
        }
        let mut receiver = self.expr(&func.value);
        while self.is_wrapper(receiver.ty) && !self.has_member(receiver.ty, name) {
            receiver = self.lift(receiver);
        }
        let ty = self.known_ty(receiver.ty);
        let Some(callee) = self.method_of(ty, name, span) else {
            let value = self.field(receiver, name, func.range);
            return self.call_value(value, call);
        };
        let found = callee.def(self.db);
        let (class, _) = found.method(self.db).expect("it was found as one");
        self.check_private(class, name, span);
        if name == "__init__" {
            return self.error(span, "only making a value calls `__init__`");
        }
        // That can rely on the elements being `Copy`, which only `xs[a:b] = ..` checks.
        if name == SET_SLICE {
            return self.error(span, "write this as `xs[a:b] = ..`");
        }
        if !signature(self.db, found).has_self {
            let class = class.name(self.db);
            return self.error(
                span,
                format!("this has no `self`; write `{class}.{name}(..)`"),
            );
        }
        self.call_function(found, callee.types(self.db), Some(receiver), call)
    }

    /// Checks `f64.parse(text)`, which is all that a type of number has.
    fn call_number(
        &mut self,
        ty: Ty<'db>,
        func: &ast::ExprAttribute,
        call: &ast::ExprCall,
    ) -> Expr<'db> {
        let (name, span) = (func.attr.as_str(), call.range);
        if name != "parse" {
            let ty = ty.show(self.db);
            return self.error(span, format!("`{ty}` has no `{name}`"));
        }
        let Some(text) = self.only_arg(name, call) else {
            return self.already_reported(span);
        };
        let text = self.expr(text);
        let parse = prelude(self.db, "_parse_text").expect("the prelude has it");
        let parse = Instance::new(self.db, parse, vec![ty]);
        self.operate(parse, [(0, text)], span)
    }

    fn call_function(
        &mut self,
        def: Def<'db>,
        class_types: &[Ty<'db>],
        receiver: Option<Expr<'db>>,
        call: &ast::ExprCall,
    ) -> Expr<'db> {
        let (func, written) = split_type_args(&call.func);
        // In `fs[0](x)`, that is an index.
        let is_value = name_of(func).is_some_and(|name| self.var(name).is_some());
        let written = written.filter(|_| !is_value);
        if let Some(written) = written.filter(|_| def.version(self.db).is_some()) {
            let message = "leave this out; the arguments say which version this calls";
            return self.error(written.range(), message);
        }
        let first = usize::from(receiver.is_some());
        let Some((def, given)) = self.version(def, class_types, first, call) else {
            return self.already_reported(call.range);
        };
        let types = self.type_args(def, class_types, written);
        let callee = Instance::new(self.db, def, types);
        let sig = callee.signature(self.db);
        let params = &sig.params;
        let mut all = Vec::with_capacity(params.len());
        if let (Some(receiver), Some(param)) = (receiver, params.first()) {
            all.push((0, self.pass(receiver, param, def.called(self.db))));
        }
        let of = (def, callee.types(self.db));
        self.bind(of, params, first, call, given, &mut all);
        self.connect(def, callee.types(self.db), call.range);
        match self.known_ty(sig.returns) {
            Ty::Error => self.already_reported(call.range),
            ty => Expr::new(ty, call.range, ExprKind::Call(callee, all)),
        }
    }

    /// Parameters with these types for the type parameters.
    pub(super) fn replaced<'a>(
        &self,
        params: &'a [Param<'db>],
        types: &[Ty<'db>],
    ) -> Cow<'a, [Param<'db>]> {
        let mut params = Cow::Borrowed(params);
        if !types.is_empty() {
            for param in params.to_mut() {
                param.ty = param.ty.replace(self.db, types);
            }
        }
        params
    }

    /// Checks a call of a class, which makes one.
    pub(super) fn make(&mut self, def: Def<'db>, call: &ast::ExprCall) -> Expr<'db> {
        let types = self.type_args(def, &[], split_type_args(&call.func).1);
        let of = Instance::new(self.db, def, types);
        let (ty, span) = (Ty::Class(of), call.range);
        let mut all = Vec::new();
        if let Some(init) = init(self.db, def) {
            let types = of.types(self.db);
            let Some((init, given)) = self.version(init, types, 1, call) else {
                return self.already_reported(span);
            };
            let params = self.replaced(&signature(self.db, init).params, types);
            self.bind((init, types), &params, 1, call, given, &mut all);
            self.connect(init, types, span);
            let init = Instance::new(self.db, init, types.to_vec());
            return Expr::new(ty, span, ExprKind::Call(init, all));
        }
        let class = class(self.db, def);
        if !class.dataclass {
            let name = def.name(self.db);
            let message = format!(
                "`{name}` has neither `@dataclass` nor an `__init__`, so only a host can make one"
            );
            return self.error(span, message);
        }
        let fields = class.fields.iter().map(|field| Param {
            name: field.name.clone(),
            ty: field.ty.replace(self.db, of.types(self.db)),
            mode: Mode::Own,
            has_default: field.has_default,
            positional_only: false,
            keyword_only: false,
        });
        let fields: Vec<_> = fields.collect();
        self.bind(
            (def, of.types(self.db)),
            &fields,
            0,
            call,
            Vec::new(),
            &mut all,
        );
        self.connect(def, of.types(self.db), span);
        Expr::new(ty, span, ExprKind::Make(all))
    }

    /// Checks `Mode(x)`, which finds the member of that number.
    fn member_of(&mut self, def: Def<'db>, call: &ast::ExprCall) -> Expr<'db> {
        let name = def.name(self.db);
        let Some(arg) = self.only_arg(name, call) else {
            return self.already_reported(call.range);
        };
        let value = self.expr(arg);
        match value.ty {
            // One that turns out to be a float is reported then.
            Ty::Int(_) | Ty::Unknown { .. } => {
                let ty = Ty::Enum(def).optional(self.db);
                Expr::new(ty, call.range, ExprKind::Member(Box::new(value)))
            }
            Ty::Error => value,
            ty => {
                let ty = ty.show(self.db);
                self.error(
                    arg.range(),
                    format!("`{name}` takes an integer, not a `{ty}`"),
                )
            }
        }
    }

    /// Checks arguments for the parameters of `def` from `first` on, and adds
    /// them to `all` in the order that they run in. Those that are `given` are checked
    /// already, which is all or none.
    fn bind(
        &mut self,
        (def, types): (Def<'db>, &[Ty<'db>]),
        params: &[Param<'db>],
        first: usize,
        call: &ast::ExprCall,
        given: Vec<Expr<'db>>,
        all: &mut Vec<(usize, Expr<'db>)>,
    ) {
        let mut matched = true;
        let mut given = given.into_iter();
        for (i, arg) in args(call).enumerate() {
            match parameter(params, first, first + i, &arg) {
                Ok(param) if all.iter().any(|(other, _)| *other == param) => {
                    matched = false;
                    let message = format!("`{}` is given twice", params[param].name);
                    self.error(arg.value.range(), message);
                }
                Ok(i) => {
                    let param = &params[i];
                    // Each of these is a field.
                    if def.kind(self.db) == DefKind::Class {
                        self.check_private(def, &param.name, arg.value.range());
                    }
                    let value = match (given.next(), param.mode) {
                        (Some(value), _) => value,
                        (None, Mode::Change) => self.expr(arg.value),
                        _ => self.wanted(arg.value, self.known_ty(param.ty)),
                    };
                    let mut value = value;
                    while self.has_to_lift_arg(&value, param, def, types) {
                        value = self.lift(value);
                    }
                    all.push((i, self.pass(value, param, def.called(self.db))));
                }
                Err(message) => {
                    matched = false;
                    self.error(arg.value.range(), message);
                }
            }
        }
        for (i, param) in params.iter().enumerate().skip(first) {
            if all.iter().any(|(given, _)| *given == i) {
                continue;
            }
            if !param.has_default {
                // One that is not for any parameter may have been for this.
                if matched {
                    self.error(call.range, format!("`{}` is missing", param.name));
                }
                continue;
            }
            if written_default(self.db, def, i).is_some_and(|value| is_caller(self.db, def, value))
            {
                let here = self.location(call.range);
                all.push((i, self.fit(here, param.ty, true)));
                continue;
            }
            let Checked { found, .. } = default(self.db, def, i);
            let value = match found {
                Some(value) => Expr {
                    span: call.range,
                    ..value.clone()
                },
                None => self.already_reported(call.range),
            };
            all.push((i, value));
        }
    }

    /// Whether a parameter only takes what is in the wrapper that `value` is.
    fn has_to_lift_arg(
        &mut self,
        value: &Expr<'db>,
        param: &Param<'db>,
        def: Def<'db>,
        types: &[Ty<'db>],
    ) -> bool {
        if param.mode == Mode::Change || !self.is_wrapper(value.ty) {
            return false;
        }
        // A `T` can be anything that has what it needs.
        let own = type_params(self.db, def).iter().zip(types);
        let own = own.filter(|(_, ty)| **ty == param.ty).map(|(own, _)| *own);
        let own = own.collect::<Vec<_>>();
        !self.attempt(|checker| {
            let ty = checker.settled(value.ty);
            checker.fits(param.ty, value.ty)
                && own
                    .iter()
                    .all(|own| own.unfit(checker.db, ty, types).is_none())
        })
    }

    /// Whether a class has a method or a field of this name.
    pub(super) fn has_member(&self, ty: Ty<'db>, name: &str) -> bool {
        let Ty::Class(of) = self.known_ty(ty) else {
            return false;
        };
        let def = of.def(self.db);
        method(self.db, def, name).is_some() || class(self.db, def).field(name).is_some()
    }

    /// Makes `value` what a parameter of `callee` takes.
    pub(super) fn pass(&mut self, value: Expr<'db>, param: &Param<'db>, callee: &str) -> Expr<'db> {
        if param.mode != Mode::Change {
            return self.fit(value, param.ty, param.mode == Mode::Own);
        }
        let ty = self.unify(param.ty, value.ty, value.span);
        if ty.is_none_or(|ty| ty == Ty::Error) {
            return self.mismatch(param.ty, &value);
        }
        if !value.is_place(self.db) {
            return value;
        }
        let span = value.span;
        match self.changeable(value) {
            Ok(value) => {
                self.lend(&value);
                value
            }
            Err(reason) => {
                let ty = self.known_ty(param.ty).show(self.db);
                let reason = reason.split(';').next().unwrap_or_default();
                let message = format!("`{callee}` needs `mut[{ty}]`, but {reason}");
                self.error(span, message)
            }
        }
    }

    /// Checks `i32(x)`.
    fn convert(&mut self, e: &ast::Expr, ty: Ty<'db>, span: Span) -> Expr<'db> {
        let is_float = matches!(ty, Ty::Float(_));
        let mut value = self.expr(e);
        while self.is_wrapper(value.ty) {
            value = self.lift(value);
        }
        if is_literal(e) && self.unify(value.ty, ty, span).is_some() {
            return value;
        }
        match value.ty {
            from if from == ty => value,
            Ty::Error => self.already_reported(span),
            Ty::Bool | Ty::Enum(_) if is_float => self.no_conversion(value.ty, ty, span),
            from if from.is_scalar() => Expr::new(ty, span, ExprKind::Convert(Box::new(value))),
            from => self.no_conversion(from, ty, span),
        }
    }

    fn no_conversion(&mut self, from: Ty<'db>, to: Ty<'db>, span: Span) -> Expr<'db> {
        let (from, to) = (from.show(self.db), to.show(self.db));
        self.error(span, format!("a `{from}` does not convert to `{to}`"))
    }
}

/// What a call names, and what is in the brackets after that, as in the `f[i32]` of
/// `f[i32](x)`.
pub(super) fn split_type_args(func: &ast::Expr) -> (&ast::Expr, Option<&ast::Expr>) {
    match func {
        ast::Expr::Subscript(of) if of.value.is_name_expr() || of.value.is_attribute_expr() => {
            (&of.value, Some(&of.slice))
        }
        func => (func, None),
    }
}

/// Whether `e` is only literals, so that `u8(e)` says what they are rather than
/// converts them.
fn is_literal(e: &ast::Expr) -> bool {
    match e {
        ast::Expr::NumberLiteral(_) => true,
        ast::Expr::UnaryOp(e) => e.op != ast::UnaryOp::Not && is_literal(&e.operand),
        ast::Expr::BinOp(e) => is_literal(&e.left) && is_literal(&e.right),
        _ => false,
    }
}

/// Finds which parameter an argument is for, which is the one at `i` if it has
/// no name.
pub(super) fn parameter(
    params: &[Param<'_>],
    first: usize,
    i: usize,
    arg: &Arg<'_>,
) -> Result<usize, String> {
    if arg.unpacks {
        return Err("`*` and `**` arguments are not supported".into());
    }
    if let Some(name) = arg.name {
        let mut found = (first..params.len()).filter(|i| params[*i].name == name);
        return match found.next() {
            Some(found) if params[found].positional_only => Err(format!(
                "`{name}` is positional-only; pass it without `{name}=`"
            )),
            Some(found) => Ok(found),
            None => Err(format!("there is no `{name}`")),
        };
    }
    match params.get(i) {
        Some(param) if param.keyword_only => Err(format!("write `{}=`", param.name)),
        Some(_) => Ok(i),
        None => Err("too many arguments".into()),
    }
}

/// What a default is written as that is where the call is.
const CALLER: &str = "caller";

/// Whether a default that is written in the head of `def` is `caller()`.
pub(super) fn is_caller<'db>(db: &'db dyn Database, def: Def<'db>, value: &ast::Expr) -> bool {
    let call = value.as_call_expr();
    call.is_some_and(|call| {
        name_of(&call.func) == Some(CALLER)
            && call.arguments.is_empty()
            && resolve(db, def.file(db), CALLER.into()).is_none()
    })
}

/// The method `name` of a class.
pub(super) fn method<'db>(db: &'db dyn Database, class: Def<'db>, name: &str) -> Option<Def<'db>> {
    resolve(db, class.file(db), method_name(class.name(db), name))
}
