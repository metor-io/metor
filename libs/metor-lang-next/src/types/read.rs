//! Reads the types that source writes.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use salsa::{Database, SalsaValue};

use super::classes::{HAS_DEFAULT, written_fields};
use super::functions::inside_mode;
use super::generic::show_all;
use super::protocols::{EXIT, declared_errors};
use super::type_args::in_brackets;
use super::{Array, Instance, Mode, Tuple, Ty, Union, type_params, written_type_params};
use crate::db::{Def, DefKind, Project, SourceFile, export, exported_by, is_signal, named};
use crate::syntax::{Error, Span, is_empty, name_of};

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Param<'db> {
    pub name: Name,
    pub ty: Ty<'db>,
    pub mode: Mode,
    pub has_default: bool,
    /// Whether it comes before a `/`.
    pub positional_only: bool,
    /// Whether it comes after a `*`.
    pub keyword_only: bool,
}

/// What a caller needs to know of a function.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Signature<'db> {
    pub params: Vec<Param<'db>>,
    /// Whether the first of those is a `self`.
    pub has_self: bool,
    pub returns: Ty<'db>,
    /// Whether it returns a `mut[T]` or a `ref[T]`, which is a part of an argument.
    pub lends: Option<Mode>,
    /// The C function that this is, as in `@extern("nox_inverse")`.
    pub external: Option<String>,
    pub errors: Vec<Error>,
}

impl Signature<'_> {
    /// Whether calling it can change something that the caller has.
    pub(crate) fn can_change(&self) -> bool {
        self.params.iter().any(|param| param.mode == Mode::Change)
    }

    /// Whether it returns an address, once `returns` is what its result is. A `ref`
    /// to a scalar is that scalar, as it is for a parameter.
    pub(crate) fn returns_address<'db>(&self, db: &'db dyn Database, returns: Ty<'db>) -> bool {
        match self.lends {
            Some(Mode::Read) => !returns.payload(db).is_scalar(),
            lends => lends.is_some(),
        }
    }
}

#[salsa::tracked]
pub fn signature<'db>(db: &'db dyn Database, def: Def<'db>) -> Signature<'db> {
    let mut reader = Reader::new(db, def.file(db));
    let mut signature = Signature {
        params: Vec::new(),
        has_self: false,
        returns: Ty::None,
        lends: None,
        external: None,
        errors: Vec::new(),
    };
    if let Some(made) = def.made(db) {
        let param = |name, ty| Param {
            name,
            ty,
            mode: Mode::Read,
            has_default: false,
            positional_only: true,
            keyword_only: false,
        };
        let own = Ty::Class(Instance::own(db, def));
        let params = made.params.iter().enumerate();
        let params = params.map(|(i, ty)| param(Name::from(format!("x{i}")), *ty));
        let own = param(Name::new_static("self"), own);
        signature.params = std::iter::once(own).chain(params).collect();
        signature.has_self = true;
        signature.returns = made.returns;
        return signature;
    }
    let Some(f) = def.function(db) else {
        return signature;
    };
    let method = def.method(db);
    let is_init = method.is_some_and(|(_, name)| name == "__init__");
    let class = method.map_or(def, |(class, _)| class);
    reader.is_signal = class.kind(db) == DefKind::Signal;
    reader.class = method.map(|(class, _)| class);
    let is_static = reader.decorators(f, def.kind(db) == DefKind::Method, is_init);
    signature.has_self = def.kind(db) == DefKind::Method && !is_static;
    signature.external = f.decorator_list.iter().find_map(external);
    if f.is_async {
        reader.error(f.name.range, "`async` is not supported");
    }
    let (type_params, errors) = written_type_params(db, def);
    reader.scope.clone_from(type_params);
    let unnamed = type_params.iter().rev().copied();
    reader.functions = unnamed.take_while(|ty| ty.is_unnamed(db)).collect();
    reader.errors.extend_from_slice(errors);
    if let Some(params) = f.type_params.as_ref().filter(|_| is_init) {
        reader.error(params.range, "`__init__` cannot be generic");
    }
    let p = &*f.parameters;
    // An `__exit__` takes nothing, but ty wants it to take what Python passes.
    let is_exit = method.is_some_and(|(_, name)| name == EXIT);
    let ignored = p
        .vararg
        .as_ref()
        .filter(|extra| is_exit && extra.name.as_str() == "_");
    let extra = p.vararg.as_ref().filter(|_| ignored.is_none());
    for extra in extra.into_iter().chain(&p.kwarg) {
        reader.error(extra.range, "`*args` and `**kwargs` are not supported");
    }
    let either = p.posonlyargs.len()..p.posonlyargs.len() + p.args.len();
    for (i, param) in p.iter_non_variadic_params().enumerate() {
        let keyword_only = i >= either.end;
        let (name, span) = (&param.parameter.name, param.parameter.range);
        if signature
            .params
            .iter()
            .any(|other| other.name == name.as_str())
        {
            reader.error(span, format!("`{name}` is declared twice"));
        }
        let written = param.parameter.annotation.as_deref();
        let (ty, mode) = match method {
            Some((class, _)) if signature.has_self && signature.params.is_empty() => {
                if name.as_str() != "self" {
                    reader.error(def.name_span(db), "a method's first parameter is `self`");
                }
                if keyword_only {
                    reader.error(span, "`self` cannot be keyword-only");
                }
                if param.default.is_some() {
                    reader.error(span, "`self` cannot have a default");
                }
                let ty = class.self_ty(db);
                match reader.is_signal && !is_init {
                    true => (ty, Mode::Change),
                    false => reader.receiver(ty, written, is_init, span),
                }
            }
            _ if let Some(written) = written.filter(|e| reader.is_function(inside_mode(e))) => {
                let ty = reader.functions.pop().expect("each has a type parameter");
                let mode = mode_around(written).map_or(Mode::Own, |(mode, _)| mode);
                match reader.is_signal {
                    true => (ty, reader.fixed_mode(mode, span)),
                    false => (ty, mode),
                }
            }
            _ if reader.is_signal => reader.signal_param(name, param, span),
            _ => reader.param(name, written, span),
        };
        if param.default.is_some() && reader.scope.iter().any(|of| ty.mentions(db, *of)) {
            reader.error(span, HAS_DEFAULT);
        }
        signature.params.push(Param {
            name: name.id.clone(),
            ty,
            mode,
            has_default: param.default.is_some(),
            positional_only: i < either.start,
            keyword_only,
        });
    }
    if signature.has_self && signature.params.is_empty() {
        reader.error(def.name_span(db), "a method's first parameter is `self`");
        signature.has_self = false;
    }
    if let Some(ty) = &f.returns {
        (signature.returns, signature.lends) = reader.returns(def, ty);
        if is_init && !matches!(signature.returns, Ty::None | Ty::Error) {
            reader.error(ty.range(), "`__init__` returns nothing");
            signature.returns = Ty::Error;
        }
    }
    if method.is_some_and(|(class, _)| class.kind(db) == DefKind::Protocol) {
        for (at, message) in declared_errors(f, is_static) {
            reader.error(at, message);
        }
    }
    signature.errors = reader.errors;
    signature
}

/// The types that the head of a definition has, and where.
pub(crate) fn written_types<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<(Ty<'db>, Span)> {
    match def.tree(db) {
        ast::Stmt::FunctionDef(f) => {
            let sig = signature(db, def);
            let types = sig.params.iter().map(|param| param.ty);
            let params = f.parameters.iter_non_variadic_params();
            let params = types.zip(params.map(|param| param.parameter.range));
            let returns = f.returns.as_ref().map(|ty| (sig.returns, ty.range()));
            params.chain(returns).collect()
        }
        ast::Stmt::TypeAlias(written) => vec![(alias(db, def).0, written.value.range())],
        _ => written_fields(db, def),
    }
}

/// The type that a `type` definition stands for, and what is wrong with it.
#[salsa::tracked(cycle_result = circular)]
pub fn alias<'db>(db: &'db dyn Database, def: Def<'db>) -> (Ty<'db>, Vec<Error>) {
    let mut reader = Reader::new(db, def.file(db));
    let ty = match def.tree(db) {
        ast::Stmt::TypeAlias(alias) => {
            if let Some(params) = &alias.type_params {
                reader.error(params.range, "generic types are not supported yet");
            }
            reader.ty(&alias.value)
        }
        _ => Ty::Error,
    };
    (ty, reader.errors)
}

fn circular<'db>(db: &'db dyn Database, _: salsa::Id, def: Def<'db>) -> (Ty<'db>, Vec<Error>) {
    let message = format!("`{}` names itself", def.name(db));
    (Ty::Error, vec![Error::new(def.name_span(db), message)])
}

/// Reads types that are written in one file.
pub(crate) struct Reader<'db> {
    pub(super) db: &'db dyn Database,
    pub(super) file: SourceFile,
    /// The type parameters that it can name, each of them a [`Ty::Param`].
    pub scope: Vec<Ty<'db>>,
    /// Those of its parameters that are a `Fn[..]` and not read yet, the last one first.
    functions: Vec<Ty<'db>>,
    /// Whether this is a signal, or one of its two methods.
    is_signal: bool,
    /// The class that this is in, which is what `Self` means.
    pub class: Option<Def<'db>>,
    pub errors: Vec<Error>,
}

impl<'db> Reader<'db> {
    pub(crate) fn new(db: &'db dyn Database, file: SourceFile) -> Self {
        Reader {
            db,
            file,
            scope: Vec::new(),
            functions: Vec::new(),
            is_signal: false,
            class: None,
            errors: Vec::new(),
        }
    }

    pub(super) fn error(&mut self, span: Span, message: impl Into<String>) -> Ty<'db> {
        self.errors.push(Error::new(span, message));
        Ty::Error
    }

    pub(crate) fn ty(&mut self, expr: &ast::Expr) -> Ty<'db> {
        let span = expr.range();
        match expr {
            ast::Expr::NoneLiteral(_) => Ty::None,
            ast::Expr::Name(_) | ast::Expr::Attribute(_) => match self.named(expr) {
                Ok(ty) => ty,
                Err(message) => self.error(span, message),
            },
            ast::Expr::BinOp(b) if b.op == ast::Operator::BitOr => {
                let (left, right) = (self.ty(&b.left), self.ty(&b.right));
                self.union(left, right, span)
            }
            ast::Expr::Subscript(s) => {
                let message = match name_of(&s.value) {
                    Some("tuple") => return self.tuple(&s.slice, span),
                    Some("Array") => return self.array(&s.slice, span),
                    Some("Started") => return self.started(&s.slice),
                    Some("Signal") => {
                        "only a function at the top level can have a `Signal`, and it has to return one"
                    }
                    Some("own") => {
                        "leave out the `own`; a parameter that is no `ref` or `mut` is one"
                    }
                    Some("Literal") => "this is a constant, not a type",
                    Some("ref") => "only a parameter or a result can be `ref`",
                    Some("mut") => "only a parameter or a result can be `mut`",
                    _ => {
                        let def = named(self.db, self.file, &s.value);
                        let class = def.filter(|def| def.kind(self.db) == DefKind::Class);
                        return match class {
                            Some(class) => self.class(class, &s.slice),
                            None if self.is_protocol(expr) => self.error(span, NOT_A_TYPE),
                            None => self.error(span, "this type is not in metor-lang-next yet"),
                        };
                    }
                };
                self.error(span, message)
            }
            _ => self.error(span, "expected a type"),
        }
    }

    /// Reads what is in the brackets of `Started[rate]` or `Started[rate[f64]]`.
    fn started(&mut self, expr: &ast::Expr) -> Ty<'db> {
        let (name, types) = match expr {
            ast::Expr::Subscript(of) => (&*of.value, Some(&*of.slice)),
            expr => (expr, None),
        };
        let def = named(self.db, self.file, name);
        let Some(def) = def.filter(|def| def.kind(self.db) == DefKind::Signal) else {
            let message = "this names a signal, as in `Started[rate]`";
            return self.error(expr.range(), message);
        };
        match (types, type_params(self.db, def)) {
            (Some(types), _) => self.class(def, types),
            (None, []) => Ty::Class(Instance::new(self.db, def, Vec::new())),
            (None, params) => {
                let (name, params) = (def.name(self.db), show_all(self.db, params));
                let message = format!("`{name}` needs types, as in `Started[{name}[{params}]]`");
                self.error(expr.range(), message)
            }
        }
    }

    /// Reads what is in the brackets of `Pair[A, B]`, for a class.
    fn class(&mut self, def: Def<'db>, written: &ast::Expr) -> Ty<'db> {
        let Some(args) = self.type_args(def, 0, written) else {
            return Ty::Error;
        };
        let message = "write what this is; only a call can work it out";
        let args = args.into_iter();
        let types: Vec<_> = args
            .map(|arg| arg.unwrap_or_else(|| self.error(written.range(), message)))
            .collect();
        match types.contains(&Ty::Error) {
            true => Ty::Error,
            false => Instance::new(self.db, def, types).ty(self.db),
        }
    }

    /// Reads what is in the brackets of `tuple[A, B]`.
    fn tuple(&mut self, parts: &ast::Expr, span: Span) -> Ty<'db> {
        let parts = in_brackets(parts);
        let all: Vec<_> = parts.iter().map(|part| self.ty(part)).collect();
        if all.contains(&Ty::Error) {
            return Ty::Error;
        }
        if all.contains(&Ty::None) {
            return self.error(span, "a tuple cannot hold `None`");
        }
        if all.len() < 2 {
            return self.error(span, "a tuple has at least two parts");
        }
        Ty::Tuple(Tuple::new(self.db, all))
    }

    /// Reads what is in the brackets of `Array[T, Literal[2], Literal[3]]`.
    fn array(&mut self, args: &ast::Expr, span: Span) -> Ty<'db> {
        let (element, dims) = match in_brackets(args) {
            [element, dims @ ..] if !dims.is_empty() => (element, dims),
            _ => {
                return self.error(
                    span,
                    "an array needs a length, as in `Array[f64, Literal[3]]`",
                );
            }
        };
        let mut ty = self.ty(element);
        if ty == Ty::None {
            ty = self.error(element.range(), "an array cannot hold `None`");
        }
        for dim in dims.iter().rev() {
            let len = self.len(dim);
            ty = match (ty, len) {
                (Ty::Error, _) | (_, Ty::Error) => Ty::Error,
                (ty, len) => Ty::Array(Array::new(self.db, ty, len)),
            };
        }
        ty
    }

    pub(super) fn named(&self, expr: &ast::Expr) -> Result<Ty<'db>, String> {
        let name = match expr {
            ast::Expr::Attribute(e) => e.attr.as_str(),
            expr => name_of(expr).ok_or("expected a type")?,
        };
        if let Some(ty) = self.type_param(name).filter(|_| expr.is_name_expr()) {
            return match ty.constant_ty(self.db) {
                Some(_) => Err(format!("`{name}` is a constant, not a type")),
                None => Ok(ty),
            };
        }
        if let Some(def) = named(self.db, self.file, expr) {
            return match def.kind(self.db) {
                DefKind::Alias => Ok(alias(self.db, def).0),
                DefKind::Class => match type_params(self.db, def) {
                    [] => Ok(Ty::Class(Instance::new(self.db, def, Vec::new()))),
                    params => {
                        let params = show_all(self.db, params);
                        Err(format!("`{name}` needs types, as in `{name}[{params}]`"))
                    }
                },
                DefKind::Enum => Ok(Ty::Enum(def)),
                DefKind::Protocol => Err(NOT_A_TYPE.into()),
                _ => Err(format!("`{name}` is not a type")),
            };
        }
        if expr.is_attribute_expr() {
            return Err(format!("no type is named `{name}` there"));
        }
        if let Some(ty) = Ty::number(name) {
            return Ok(ty);
        }
        match name {
            "bool" => Ok(Ty::Bool),
            "Self" if let Some(class) = self.class => Ok(class.self_ty(self.db)),
            "Timestamp" | "Duration" => Err(format!("`{name}` is not in metor-lang-next yet")),
            "int" => Err("`int` exists only at compile time; pick a width, as in `i32`".into()),
            "usize" => Err("there is no `usize`; a length or an index is a `u32`".into()),
            "float" => Err("`float` is not a type; use `f64` or `f32`".into()),
            _ => Err(format!("no type is named `{name}`")),
        }
    }

    /// Joins two types that source writes as `a | b`.
    fn union(&mut self, a: Ty<'db>, b: Ty<'db>, span: Span) -> Ty<'db> {
        let mut nones = 0;
        let mut all = Vec::new();
        for ty in [a, b] {
            nones += u32::from(matches!(ty, Ty::None | Ty::Option(_)));
            match ty.payload(self.db) {
                Ty::Error => return Ty::Error,
                Ty::None => {}
                Ty::Union(more) => all.extend_from_slice(more.all(self.db)),
                ty => all.push(ty),
            }
        }
        if nones > 1 {
            return self.error(span, "`None` appears twice");
        }
        // A `case` names only the class, whatever its types are.
        let twice = (1..all.len()).find(|i| {
            let mut before = all[..*i].iter();
            before.any(|ty| ty.has_name_of(self.db, all[*i]))
        });
        if let Some(i) = twice {
            let message = format!("`{}` appears twice", all[i].show(self.db));
            return self.error(span, message);
        }
        let ty = match all[..] {
            [one] => one,
            // The tag is one byte.
            _ if all.len() > 255 => {
                return self.error(span, "a union holds at most 255 classes");
            }
            _ if all.iter().all(|ty| matches!(ty, Ty::Class(_))) => {
                Ty::Union(Union::new(self.db, all))
            }
            _ => {
                let message = "a union holds classes, or any one type and `None`";
                return self.error(span, message);
            }
        };
        if nones == 1 { ty.optional(self.db) } else { ty }
    }

    fn param(&mut self, name: &str, written: Option<&ast::Expr>, span: Span) -> (Ty<'db>, Mode) {
        let Some(written) = written else {
            let ty = self.error(span, format!("`{name}` needs a type"));
            return (ty, Mode::Own);
        };
        match self.moded(written) {
            (Ty::None, mode) => {
                let ty = self.error(span, "a parameter cannot be only `None`");
                (ty, mode)
            }
            found => found,
        }
    }

    /// Reads a parameter of a signal. What is no `Signal[..]` is fixed.
    fn signal_param(
        &mut self,
        name: &str,
        param: &ast::ParameterWithDefault,
        span: Span,
    ) -> (Ty<'db>, Mode) {
        let written = param.parameter.annotation.as_deref();
        let Some(inner) = written.and_then(inside_signal) else {
            let (ty, mode) = self.param(name, written, span);
            return (ty, self.fixed_mode(mode, span));
        };
        if param.default.is_some() {
            self.error(span, "a `Signal` cannot have a default");
        }
        let ty = match self.ty(inner) {
            Ty::None => self.error(span, "a parameter cannot be only `None`"),
            ty => ty,
        };
        let payload = ty.payload(self.db);
        match payload.is_scalar() || matches!(payload, Ty::Slice(_)) {
            true => (ty, Mode::Own),
            false => (ty, Mode::Read),
        }
    }

    /// What the mode of a fixed parameter is, however it is written.
    fn fixed_mode(&mut self, written: Mode, span: Span) -> Mode {
        if written != Mode::Own {
            let message = "this is fixed when the signal starts, and then its own; \
                           leave out the `ref` or `mut`";
            self.error(span, message);
        }
        Mode::Own
    }

    /// Reads a type, and the `mut` or `ref` that may be around it.
    fn moded(&mut self, expr: &ast::Expr) -> (Ty<'db>, Mode) {
        let present = beside_none(expr);
        let Some((mode, inner)) = mode_around(present.unwrap_or(expr)) else {
            return (self.ty(expr), Mode::Own);
        };
        let ty = match self.ty(inner) {
            Ty::Slice(_) => self.error(expr.range(), "a `Slice` is always a read-only borrow"),
            Ty::Option(_) if mode == Mode::Read => {
                self.error(expr.range(), "write this as `ref[..] | None`")
            }
            ty if present.is_none() && !matches!(ty, Ty::Option(_)) => ty,
            _ if mode == Mode::Change => self.error(expr.range(), "this cannot be optional yet"),
            ty @ (Ty::None | Ty::Error) => ty,
            ty => ty.optional(self.db),
        };
        (ty, mode)
    }

    /// Reads how a method takes its `self`, which is an `own`.
    fn receiver(
        &mut self,
        own: Ty<'db>,
        written: Option<&ast::Expr>,
        is_init: bool,
        span: Span,
    ) -> (Ty<'db>, Mode) {
        if is_init {
            if written.is_some() {
                let message = "`__init__` always writes to `self`; leave its type out";
                self.error(span, message);
            }
            return (own, Mode::Init);
        }
        let Some(written) = written else {
            return (own, Mode::Read);
        };
        match mode_around(written).unwrap_or((Mode::Own, written)) {
            (mode, inner) if name_of(inner) == Some("Self") => (own, mode),
            // Only some arrays have an operator, such as those of numbers. Nothing but
            // an operator looks at this type.
            (mode, inner) if self.file == Project::get(self.db).prelude(self.db) => {
                (self.ty(inner), mode)
            }
            // ty takes the `self` of an `@impl` to be one of that.
            (mode, inner) if self.is_in_impl() && self.ty(inner) == own => (own, mode),
            _ => {
                let message = "`self` is a `mut[Self]`, a `Self`, or has no type";
                self.error(span, message);
                // Rather than report each change to it as well.
                (own, Mode::Change)
            }
        }
    }

    fn is_in_impl(&self) -> bool {
        let kind = self.class.map(|class| class.kind(self.db));
        kind == Some(DefKind::Impl)
    }

    /// Reads what a function returns, and how that is lent if it is.
    fn returns(&mut self, def: Def<'db>, expr: &ast::Expr) -> (Ty<'db>, Option<Mode>) {
        if let Some(inner) = inside_signal(expr).filter(|_| self.is_signal) {
            return (self.ty(inner), None);
        }
        let (ty, mode) = self.moded(expr);
        if mode == Mode::Own {
            return (ty, None);
        }
        if export(self.db, def).is_some() {
            let message = "what a host calls cannot lend its result; return a value";
            return (self.error(expr.range(), message), None);
        }
        (if ty == Ty::None { Ty::Error } else { ty }, Some(mode))
    }

    /// Checks a function's decorators, and says whether it is static.
    fn decorators(&mut self, f: &ast::StmtFunctionDef, in_class: bool, is_init: bool) -> bool {
        let (mut is_static, mut exported) = (false, false);
        for decorator in &f.decorator_list {
            let name = name_of(&decorator.expression);
            let called = decorator.expression.as_call_expr();
            let message = match name {
                Some("intrinsic")
                    if Project::get(self.db).library(self.db).contains(&self.file) =>
                {
                    if f.body.iter().all(is_empty) {
                        continue;
                    }
                    "the compiler makes the body of an intrinsic"
                }
                Some("overload") => continue,
                _ if is_init => "`__init__` always writes to `self`",
                Some("mut") => "not a decorator; write `self: mut[Self]`",
                Some("staticmethod") if in_class => {
                    is_static = true;
                    continue;
                }
                None if external(decorator).is_some_and(|name| is_symbol(&name)) => {
                    if !in_class || self.is_in_impl() {
                        continue;
                    }
                    "a method cannot be an extern"
                }
                _ if name.or(called.and_then(|call| name_of(&call.func))) == Some("extern") => {
                    "name a C function and whose it is, as in `@extern(\"nox_inverse\")`"
                }
                Some("export") if in_class => "a method cannot be exported",
                _ if in_class => "unknown decorator",
                _ if exported_by(self.db, self.file, decorator).is_some() => {
                    if !std::mem::replace(&mut exported, true) {
                        continue;
                    }
                    "this is exported already"
                }
                _ if called.and_then(|call| name_of(&call.func)) == Some("export") => {
                    "say what this is, as in `@export(\"task\")`"
                }
                _ => "unknown decorator",
            };
            self.error(decorator.range, message);
        }
        is_static
    }
}

const NOT_A_TYPE: &str =
    "a protocol is not a type; use it for a `T`, as in `def f[T: Filter](x: ref[T])`";

/// The name in `@extern("name")`.
fn external(decorator: &ast::Decorator) -> Option<String> {
    let call = decorator.expression.as_call_expr()?;
    match (&call.arguments.args[..], &call.arguments.keywords[..]) {
        ([ast::Expr::StringLiteral(name)], []) if name_of(&call.func) == Some("extern") => {
            Some(name.value.to_str().into())
        }
        _ => None,
    }
}

/// Whether C could call a function this, and it starts with whose it is, so that it
/// clashes with nothing else in a program.
fn is_symbol(name: &str) -> bool {
    let is_word = |part: &str| part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let owned = name.split_once('_');
    owned.is_some_and(|(owner, rest)| {
        owner.starts_with(|c: char| c.is_ascii_alphabetic())
            && is_word(owner)
            && !rest.is_empty()
            && is_word(rest)
    })
}

/// The type inside a `Signal[..]`.
fn inside_signal(expr: &ast::Expr) -> Option<&ast::Expr> {
    let of = expr.as_subscript_expr().filter(|_| is_signal(expr))?;
    Some(&of.slice)
}

/// The other side of a `.. | None`.
fn beside_none(expr: &ast::Expr) -> Option<&ast::Expr> {
    let either = expr.as_bin_op_expr()?;
    match (&*either.left, &*either.right) {
        _ if either.op != ast::Operator::BitOr => None,
        (present, ast::Expr::NoneLiteral(_)) | (ast::Expr::NoneLiteral(_), present) => {
            Some(present)
        }
        _ => None,
    }
}

/// The type inside a `mut[..]` or `ref[..]`, and which of them it is.
fn mode_around(expr: &ast::Expr) -> Option<(Mode, &ast::Expr)> {
    let subscript = expr.as_subscript_expr()?;
    match name_of(&subscript.value) {
        Some("mut") => Some((Mode::Change, &*subscript.slice)),
        Some("ref") => Some((Mode::Read, &*subscript.slice)),
        _ => None,
    }
}
