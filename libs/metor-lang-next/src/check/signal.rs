//! Checks signals, which are functions that return a `Signal[..]`.
//!
//! One is a class that nothing in source writes. Its `__init__` takes the parameters
//! that are fixed, and its `__call__` has the body, which is one step. It has a field for
//! each fixed parameter, for each `keep`, and for each signal that it calls. So all that
//! comes after this only sees a class.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use salsa::{Database, SalsaValue};

use super::call::{args, parameter, split_type_args};
use super::{Checked, Checker, Expr, ExprKind, Ty, VarId, VarKind};
use crate::db::{Def, DefKind, SourceFile, method_name, resolve};
use crate::syntax::{Error, Span};
use crate::tree::{Body, Stmt};
use crate::types::{Field, class_errors, reaches_itself, signature, written_types};

/// A field that is not a fixed parameter.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(super) struct Kept<'db> {
    name: Name,
    ty: Ty<'db>,
    /// What it starts as. This names a fixed parameter as the field that it is.
    start: Expr<'db>,
}

/// What a checker knows of the signal whose body it checks.
pub(super) struct Memory<'db> {
    /// The names of the fixed parameters, which are the first fields.
    fixed: Vec<Name>,
    kept: Vec<Kept<'db>>,
    /// Variables that stand for a field, and that. Nothing is in the variable.
    names: Vec<(VarId, usize)>,
}

/// What is in a signal.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(super) struct Signal<'db> {
    /// Of its `__call__`.
    pub body: Body<'db>,
    kept: Vec<Kept<'db>>,
}

/// The `self` of both methods.
const SELF: VarId = 0;

fn method<'db>(db: &'db dyn Database, signal: Def<'db>, name: &str) -> Def<'db> {
    let file: SourceFile = signal.file(db);
    resolve(db, file, method_name(signal.name(db), name)).expect("each signal has both")
}

/// Checks the body of a signal, and finds what it remembers.
#[salsa::tracked(returns(ref), cycle_result = signal_cycle)]
pub fn checked_signal<'db>(db: &'db dyn Database, def: Def<'db>) -> Checked<Signal<'db>> {
    let step = method(db, def, "__call__");
    let mut checker = Checker::for_function(db, step);
    // Source cannot write this, but an error can.
    checker.vars[SELF].name = Some("this signal".into());
    checker.is_method = false;
    let params = &signature(db, method(db, def, "__init__")).params[1..];
    checker.memory = Some(Memory {
        fixed: params.iter().map(|param| param.name.clone()).collect(),
        kept: Vec::new(),
        names: Vec::new(),
    });
    for (field, param) in params.iter().enumerate() {
        let var = checker.new_var(Some(param.name.clone()), param.ty, VarKind::Local);
        checker.names().push((var, field));
    }
    let body = &step.function(db).expect("it is one").body;
    let mut stmts = checker.block(body);
    checker.settle_all(&mut stmts);
    let memory = checker.memory.take().expect("nothing else takes it");
    let mut kept = memory.kept;
    for field in &mut kept {
        checker.settle(&mut field.start);
        field.ty = checker.settled(field.ty);
        if field.ty.has_slice(db) {
            checker.broken = true;
            checker
                .errors
                .push(cannot_keep(db, field.ty, field.start.span));
        }
    }
    for (var, _) in memory.names {
        checker.vars[var].ty = Ty::None;
    }
    checker.finish(|vars| Signal {
        body: Body { vars, stmts },
        kept,
    })
}

fn signal_cycle<'db>(db: &'db dyn Database, _: salsa::Id, def: Def<'db>) -> Checked<Signal<'db>> {
    let message = reaches_itself(def.name(db));
    Checked {
        found: None,
        errors: vec![Error::new(def.name_span(db), message)],
    }
}

/// Makes the body of the `__init__` of a signal, which sets all that it has.
pub(super) fn start_body<'db>(
    db: &'db dyn Database,
    class: Def<'db>,
    init: Def<'db>,
) -> Checked<Body<'db>> {
    let mut checker = Checker::for_function(db, init);
    let Some(signal) = &checked_signal(db, class).found else {
        checker.broken = true;
        return checker.finish(|vars| Body {
            vars,
            stmts: Vec::new(),
        });
    };
    let own = checker.vars[SELF].ty;
    let place = |field, ty, span| {
        let own = Expr::new(own, span, ExprKind::Var(SELF));
        Expr::new(ty, span, ExprKind::Field(Box::new(own), field))
    };
    let fixed = checker.vars.len() - 1;
    let mut stmts = Vec::with_capacity(fixed + signal.kept.len());
    for (i, kept) in signal.kept.iter().enumerate() {
        let mut value = kept.start.clone();
        name_params(&mut value);
        stmts.push(Stmt::Set(place(fixed + i, kept.ty, value.span), value));
    }
    // This moves them, so it comes last.
    let span = class.name_span(db);
    for field in 0..fixed {
        let ty = checker.vars[field + 1].ty;
        let value = checker.take(Expr::new(ty, span, ExprKind::Var(field + 1)));
        stmts.push(Stmt::Set(place(field, ty, span), value));
    }
    checker.finish(|vars| Body { vars, stmts })
}

/// Makes each field of the signal that `e` has in it the parameter that the field is for.
fn name_params(e: &mut Expr<'_>) {
    if let Some(field) = field_of_self(e) {
        e.kind = ExprKind::Var(field + 1);
        return;
    }
    for part in e.parts_mut() {
        name_params(part);
    }
}

/// The field that `e` is of the signal, if it is one.
fn field_of_self(e: &Expr<'_>) -> Option<usize> {
    match &e.kind {
        ExprKind::Field(base, field) if base.kind == ExprKind::Var(SELF) => Some(*field),
        _ => None,
    }
}

/// The fields of the class that a signal is.
pub(crate) fn signal_fields<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Field<'db>> {
    let params = &signature(db, method(db, def, "__init__")).params[1..];
    let params = params.iter().map(|param| (&param.name, param.ty));
    let kept = checked_signal(db, def)
        .found
        .iter()
        .flat_map(|signal| &signal.kept);
    let all = params.chain(kept.map(|kept| (&kept.name, kept.ty)));
    let fields = all.map(|(name, ty)| Field {
        name: name.clone(),
        ty,
        has_default: false,
    });
    fields.collect()
}

/// Finds what is wrong with a signal, and not with its methods.
pub(super) fn errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = signature(db, def).errors.clone();
    let decorators = def.function(db).into_iter().flat_map(|f| &f.decorator_list);
    errors.extend(decorators.map(|decorator| {
        let message = "a signal has no decorators; a function that is exported can take it \
                       started, as a `mut[Started[..]]`";
        Error::new(decorator.range, message)
    }));
    errors.extend(class_errors(db, def));
    // The first is `self`.
    let fixed = written_types(db, method(db, def, "__init__"))
        .into_iter()
        .skip(1);
    errors.extend(
        fixed
            .filter(|(ty, _)| ty.has_slice(db))
            .map(|(ty, span)| cannot_keep(db, ty, span)),
    );
    errors
}

fn cannot_keep<'db>(db: &'db dyn Database, ty: Ty<'db>, span: Span) -> Error {
    let ty = ty.show(db);
    Error::new(
        span,
        format!("a signal cannot keep a `{ty}`, which borrows something"),
    )
}

impl<'db> Checker<'db> {
    fn names(&mut self) -> &mut Vec<(VarId, usize)> {
        &mut self.memory.as_mut().expect("this is a signal").names
    }

    /// The field that a variable stands for, if it does.
    pub(super) fn remembered(&self, var: VarId) -> Option<usize> {
        let mut names = self.memory.as_ref()?.names.iter();
        names
            .find(|(name, _)| *name == var)
            .map(|(_, field)| *field)
    }

    /// The field of the signal that this checks.
    pub(super) fn memory_place(&self, field: usize, ty: Ty<'db>, span: Span) -> Expr<'db> {
        let own = Expr::new(self.vars[SELF].ty, span, ExprKind::Var(SELF));
        Expr::new(ty, span, ExprKind::Field(Box::new(own), field))
    }

    /// The fixed parameter that a place is.
    pub(super) fn fixed(&self, place: &Expr<'db>) -> Option<&Name> {
        let memory = self.memory.as_ref()?;
        memory.fixed.get(field_of_self(place)?)
    }

    /// Adds a field, and returns which it is.
    fn remember(&mut self, name: Name, ty: Ty<'db>, start: Expr<'db>) -> usize {
        let memory = self.memory.as_mut().expect("this is a signal");
        memory.kept.push(Kept { name, ty, start });
        memory.fixed.len() + memory.kept.len() - 1
    }

    /// Reports what is remembered in a loop. Returns whether this is in one.
    fn is_in_loop(&mut self, span: Span) -> bool {
        let is_in_loop = !self.loops.is_empty();
        if is_in_loop {
            let message = "a signal cannot remember something for each round of a loop yet";
            self.error(span, message);
        }
        is_in_loop
    }

    /// The name of a fixed parameter, if a step knows by now that it is not `None`.
    fn checked_before(&self, whole: &Expr<'db>) -> Option<Name> {
        let field = field_of_self(whole)?;
        let mut names = self.memory.as_ref()?.names.iter();
        let (var, _) = names.find(|(_, other)| *other == field)?;
        let is_present = self.known.present.contains(var);
        self.vars[*var].name.clone().filter(|_| is_present)
    }

    /// Reports the first in `e` that is not known when this signal starts. Returns whether
    /// there is none.
    fn known_at_start(&mut self, e: &Expr<'db>) -> bool {
        if let ExprKind::Inside(whole) = &e.kind
            && let Some(name) = self.checked_before(whole)
        {
            let message = format!(
                "`{name}` can be `None` when this signal starts, which is before any check of it; \
                 check it in here, as in `0.0 if {name} is None else {name}`"
            );
            self.error(e.span, message);
            return false;
        }
        let memory = self.memory.as_ref().expect("this is a signal");
        let name = match (&e.kind, field_of_self(e)) {
            (_, Some(field)) => match field.checked_sub(memory.fixed.len()) {
                None => return true,
                Some(kept) => Some(&memory.kept[kept].name),
            },
            (ExprKind::Let(..), _) => {
                let message = "an f-string cannot be a part of what a signal starts with yet";
                self.error(e.span, message);
                return false;
            }
            (ExprKind::Var(var), _) => self.vars[*var].name.as_ref(),
            _ => return e.parts().into_iter().all(|part| self.known_at_start(part)),
        };
        let name = name.map_or("this".into(), |name| format!("`{name}`"));
        let message = format!(
            "{name} is not known when this signal starts, which this needs; \
             only parameters that are no `Signal` and constants are"
        );
        self.error(e.span, message);
        false
    }

    /// Checks `name = keep(value)`.
    pub(super) fn keep(
        &mut self,
        (name, at): (&str, Span),
        ty: Option<Ty<'db>>,
        call: &ast::ExprCall,
    ) {
        if self.var(name).is_some() {
            let message = format!("`{name}` stands for something else already; use a new name");
            self.error(at, message);
            return;
        }
        let Some(arg) = self.only_arg("keep", call) else {
            return;
        };
        let value = match ty {
            Some(ty) => self.expect(arg, ty),
            None => {
                let value = self.expr(arg);
                self.take(value)
            }
        };
        self.known_at_start(&value);
        let is_in_loop = self.is_in_loop(call.range);
        let var = self.declare(name, at, ty.unwrap_or(value.ty));
        if !is_in_loop {
            let field = self.remember(name.into(), self.vars[var].ty, value);
            self.names().push((var, field));
        }
    }

    /// Checks `start(rate, ..)`, which calls the `__init__` that `rate` has.
    pub(super) fn start(&mut self, call: &ast::ExprCall) -> Expr<'db> {
        let mut call = call.clone();
        let mut args = std::mem::take(&mut call.arguments.args).into_iter();
        let signal = args.next();
        call.arguments.args = args.collect();
        let named = signal
            .as_ref()
            .and_then(|e| self.named(split_type_args(e).0));
        match (named, signal) {
            (Some(def), Some(signal)) if def.kind(self.db) == DefKind::Signal => {
                *call.func = signal;
                self.make(def, &call)
            }
            (_, signal) => {
                let at = signal.map_or(call.range, |e| e.range());
                let message = "`start` takes the name of a signal first, as in `start(rate, ..)`";
                self.error(at, message)
            }
        }
    }

    /// Checks a call of a signal in another. `rate(x, 0.1)` is the same as
    /// `r = keep(start(rate, 0.1))` and then `r(x)`.
    pub(super) fn call_signal(&mut self, def: Def<'db>, call: &ast::ExprCall) -> Expr<'db> {
        let (db, name, span) = (self.db, def.name(self.db), call.range);
        if self.memory.is_none() {
            let message = format!(
                "`{name}` remembers something from call to call, so start it first, \
                 as in `x = start({name}, ..)`, and then call `x`"
            );
            return self.error(span, message);
        }
        let (start, step) = split_call(db, def, call);
        let start = self.make(def, &start);
        let is_known = self.known_at_start(&start);
        if self.is_in_loop(span) || !is_known {
            return self.already_reported(span);
        }
        let ty = start.ty;
        let field = self.remember(name.clone(), ty, start);
        self.call_value(self.memory_place(field, ty, span), &step)
    }
}

/// Splits a call of a signal into one with what is fixed, and one with the rest.
fn split_call<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    call: &ast::ExprCall,
) -> (ast::ExprCall, ast::ExprCall) {
    let params = &signature(db, def).params;
    let fixed = &signature(db, method(db, def, "__init__")).params[1..];
    let is_fixed: Vec<_> = args(call)
        .enumerate()
        .map(|(i, arg)| {
            let param = parameter(params, 0, i, &arg).map(|param| &params[param].name);
            param.is_ok_and(|name| fixed.iter().any(|param| param.name == *name))
        })
        .collect();
    let part = |takes_fixed: bool| {
        let mut call = call.clone();
        let mut wanted = is_fixed.iter().map(|is_fixed| *is_fixed == takes_fixed);
        let mut is_wanted = || wanted.next().expect("there is one for each argument");
        let mut positional = std::mem::take(&mut call.arguments.args).into_vec();
        positional.retain(|_| is_wanted());
        call.arguments.args = positional.into();
        let mut named = std::mem::take(&mut call.arguments.keywords).to_vec();
        named.retain(|_| is_wanted());
        call.arguments.keywords = named.into();
        call
    };
    let (start, mut step) = (part(true), part(false));
    // The types are those of what is called by then.
    *step.func = split_type_args(&call.func).0.clone();
    (start, step)
}
