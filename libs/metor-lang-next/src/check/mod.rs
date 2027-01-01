//! Finds the type of everything in a function, and makes its [`tree`](crate::tree).
//!
//! A number that source writes has no type of its own, and neither has a
//! variable that is made of one. Each gets a [`Ty::Unknown`], which whatever it
//! is used with settles. So `i = 0` is an `i32` if `i < n` is, for an `i32` `n`.
//! Once all is checked, [`settle`] goes through the tree again, and checks what
//! depends on those types.
//!
//! What is known of a variable at one point of the function is in [`Known`].

mod apply;
mod array;
mod call;
mod expr;
mod format;
mod generic;
mod index;
mod loops;
mod overload;
mod pattern;
mod place;
mod settle;
mod signal;
mod stmt;
mod text;
mod with;

#[cfg(feature = "verify")]
pub(crate) use settle::floor_div;
pub(crate) use signal::signal_fields;

use std::collections::BTreeSet;

use ruff_python_ast as ast;
use ruff_text_size::Ranged;
use salsa::{Database, SalsaValue};

use self::apply::Hole;
use self::call::is_caller;
use self::signal::{Memory, checked_signal, start_body};
use self::with::Entered;
use crate::compiler::deep;
use crate::db::{Def, DefKind, SourceFile, export};
use crate::host;
use crate::syntax::{Error, Span};
use crate::tree::{Body, Expr, ExprKind, Op, Var, VarId, VarKind};
use crate::types::{
    CanBe, Mode, Reader, Ty, alias, class, class_errors, field_default, signature, type_params,
    written_types,
};

/// How many expressions a constant or a default can be made of, with all those
/// that it uses. Each can use another twice, so they could grow without end.
const MAX_SIZE: usize = 4_096;

/// What came of a check.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Checked<T> {
    /// Only there if nothing in it is wrong. If it is not and there are no
    /// errors, then something that this uses reports one.
    pub found: Option<T>,
    pub errors: Vec<Error>,
}

/// Checks a function's body.
#[salsa::tracked]
pub fn body<'db>(db: &'db dyn Database, def: Def<'db>) -> Checked<Body<'db>> {
    match def.method(db) {
        Some((class, "__init__")) if class.kind(db) == DefKind::Signal => {
            return start_body(db, class, def);
        }
        Some((class, _)) if class.kind(db) == DefKind::Signal => {
            return checked_signal(db, class).clone().map(|signal| signal.body);
        }
        _ => {}
    }
    if let Some(made) = def.made(db) {
        return Checked {
            found: Some(apply::made_body(db, def, made)),
            errors: Vec::new(),
        };
    }
    let mut checker = Checker::for_function(db, def);
    let mut stmts = match def.function(db) {
        Some(f) => checker.block(&f.body),
        None => Vec::new(),
    };
    checker.settle_all(&mut stmts);
    checker.finish(|vars| Body { vars, stmts })
}

/// Checks a constant, which each use of it gets a copy of.
#[salsa::tracked(cycle_result = constant_cycle)]
pub fn constant<'db>(db: &'db dyn Database, def: Def<'db>) -> Checked<Expr<'db>> {
    let mut checker = Checker::new(db, def.file(db));
    let value = match def.tree(db) {
        ast::Stmt::Assign(a) => checker.value(&a.value, None),
        ast::Stmt::AnnAssign(a) if let Some(value) = &a.value => {
            let ty = checker.ty(&a.annotation);
            checker.value(value, Some(ty))
        }
        _ => checker.already_reported(def.name_span(db)),
    };
    checker.finish(|_| value)
}

fn constant_cycle<'db>(db: &'db dyn Database, _: salsa::Id, def: Def<'db>) -> Checked<Expr<'db>> {
    circular(def, db, def.name(db))
}

/// Checks the default of a function's parameter, or of a class's field, by where
/// that is in the head. Each call that leaves it out gets a copy.
#[salsa::tracked(cycle_result = default_cycle)]
pub fn default<'db>(db: &'db dyn Database, def: Def<'db>, slot: usize) -> Checked<Expr<'db>> {
    let mut checker = Checker::new(db, def.file(db));
    let ty = match def.function(db) {
        Some(_) => signature(db, def).params[slot].ty,
        None => class(db, def).fields[slot].ty,
    };
    let value = match written_default(db, def, slot) {
        // Each call has another, but it has to fit.
        Some(value) if is_caller(db, def, value) => {
            let here = checker.location(value.range());
            checker.fit(here, ty, true)
        }
        Some(value) => checker.value(value, Some(ty)),
        None => checker.already_reported(def.name_span(db)),
    };
    checker.finish(|_| value)
}

/// How source writes the default of a parameter or a field.
fn written_default<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    slot: usize,
) -> Option<&'db ast::Expr> {
    let Some(f) = def.function(db) else {
        return field_default(db, def, slot);
    };
    let mut params = f.parameters.iter_non_variadic_params();
    params.nth(slot)?.default.as_deref()
}

fn default_cycle<'db>(
    db: &'db dyn Database,
    _: salsa::Id,
    def: Def<'db>,
    slot: usize,
) -> Checked<Expr<'db>> {
    let name = match def.kind(db) {
        DefKind::Class => &class(db, def).fields[slot].name,
        _ => &signature(db, def).params[slot].name,
    };
    circular(def, db, name)
}

fn circular<'db, T>(def: Def<'db>, db: &'db dyn Database, name: &str) -> Checked<T> {
    let message = format!("`{name}` needs its own value");
    Checked {
        found: None,
        errors: vec![Error::new(def.name_span(db), message)],
    }
}

/// Finds all that is wrong with `def` but does not depend on the order that
/// things run in.
pub(crate) fn type_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = Vec::new();
    let has_default: Vec<bool> = match def.kind(db) {
        DefKind::Function | DefKind::Method => {
            let sig = signature(db, def);
            errors.extend_from_slice(&sig.errors);
            errors.extend_from_slice(&body(db, def).errors);
            errors.extend(overload::errors(db, def));
            errors.extend(apply::errors(db, def));
            if export(db, def).is_some() {
                errors.extend(host::errors(db, def));
            }
            if sig.external.is_some() {
                errors.extend(host::extern_errors(db, def));
            }
            sig.params.iter().map(|param| param.has_default).collect()
        }
        DefKind::Signal => {
            errors.extend(signal::errors(db, def));
            Vec::new()
        }
        DefKind::Class | DefKind::Enum | DefKind::Protocol | DefKind::Impl => {
            errors.extend(class_errors(db, def));
            let fields = class(db, def).fields.iter();
            fields.map(|field| field.has_default).collect()
        }
        DefKind::Alias => {
            errors.extend_from_slice(&alias(db, def).1);
            Vec::new()
        }
        DefKind::Const => {
            errors.extend_from_slice(&constant(db, def).errors);
            Vec::new()
        }
        DefKind::Export => Vec::new(),
    };
    for (ty, span) in written_types(db, def) {
        errors.extend(ty.misfit(db).map(|reason| Error::new(span, reason)));
    }
    for slot in (0..has_default.len()).filter(|slot| has_default[*slot]) {
        errors.extend_from_slice(&default(db, def, slot).errors);
    }
    errors
}

/// What is known at a point in a function, which depends on how it got there.
/// Lowering has to know nothing of it, because the tree says what came of it.
#[derive(Clone, Default)]
struct Known {
    /// Whether anything gets there.
    reachable: bool,
    /// Optional variables that are not `None`.
    present: BTreeSet<VarId>,
    /// Variables that may hold a copy of something else that still has a name, as
    /// what a `case` or a parameter makes.
    copied: BTreeSet<VarId>,
}

impl Known {
    /// What is known after either of two paths.
    fn join(self, other: Known) -> Known {
        match (self.reachable, other.reachable) {
            (_, false) => self,
            (false, _) => other,
            _ => Known {
                reachable: true,
                present: &self.present & &other.present,
                copied: &self.copied | &other.copied,
            },
        }
    }
}

struct Checker<'db> {
    db: &'db dyn Database,
    /// Whose names are in scope.
    file: SourceFile,
    /// The type parameters that it can name.
    scope: Vec<Ty<'db>>,
    /// The class that a method is in.
    class: Option<Def<'db>>,
    /// The parameters come first.
    vars: Vec<Var<'db>>,
    /// While the guard of a `case` is checked, the variables that the pattern
    /// sets, and the parts of the value that they will have. The guard reads
    /// those, because nothing sets the variables before it holds.
    captures: Vec<(VarId, Expr<'db>)>,
    /// What each [`Ty::Unknown`] turned out to be, which can be another of them,
    /// and what said so.
    unknowns: Vec<Option<(Ty<'db>, Span)>>,
    /// Which of those got a type, in order, so that an attempt can be undone.
    set: Vec<usize>,
    returns: Ty<'db>,
    lends: Option<Mode>,
    is_method: bool,
    known: Known,
    /// What is known where each loop around this ends.
    loops: Vec<Known>,
    /// Each wrapper whose inside stands for it in what is being checked.
    holes: Vec<Hole<'db>>,
    /// The variables that are only in a function that this made.
    in_lambdas: Vec<VarId>,
    /// What this signal remembers, if it is one.
    memory: Option<Memory<'db>>,
    /// Each `with` around this.
    entered: Vec<Entered<'db>>,
    errors: Vec<Error>,
    /// Whether anything is wrong, here or in what this uses.
    broken: bool,
}

impl<T> Checked<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Checked<U> {
        Checked {
            found: self.found.map(f),
            errors: self.errors,
        }
    }
}

impl<'db> Checker<'db> {
    /// One that knows the head of a function, for its body.
    fn for_function(db: &'db dyn Database, def: Def<'db>) -> Self {
        let mut checker = Checker::new(db, def.file(db));
        let sig = signature(db, def);
        checker.scope = type_params(db, def).to_vec();
        checker.class = def.method(db).map(|(class, _)| class);
        checker.returns = sig.returns;
        checker.lends = sig.lends;
        checker.is_method = sig.has_self;
        checker.vars = sig
            .params
            .iter()
            .map(|param| Var {
                name: Some(param.name.clone()),
                ty: param.ty,
                kind: VarKind::Param(param.mode),
                is_lent: false,
                is_set: false,
            })
            .collect();
        let copied = checker.vars.iter().enumerate().filter(|(_, var)| {
            let is_own = var.kind == VarKind::Param(Mode::Own);
            is_own && var.ty.is_copy(db) && var.ty.has_parts(db)
        });
        checker.known.copied = copied.map(|(var, _)| var).collect();
        checker
    }

    fn new(db: &'db dyn Database, file: SourceFile) -> Self {
        Checker {
            db,
            file,
            scope: Vec::new(),
            class: None,
            vars: Vec::new(),
            captures: Vec::new(),
            unknowns: Vec::new(),
            set: Vec::new(),
            returns: Ty::None,
            lends: None,
            is_method: false,
            known: Known {
                reachable: true,
                ..Known::default()
            },
            loops: Vec::new(),
            holes: Vec::new(),
            in_lambdas: Vec::new(),
            memory: None,
            entered: Vec::new(),
            errors: Vec::new(),
            broken: false,
        }
    }

    fn finish<T>(mut self, make: impl FnOnce(Vec<Var<'db>>) -> T) -> Checked<T> {
        for var in self.in_lambdas {
            self.vars[var].ty = Ty::None;
            self.vars[var].kind = VarKind::Local;
        }
        Checked {
            found: (!self.broken).then(|| make(self.vars)),
            errors: self.errors,
        }
    }

    /// Reports an error, and gives an expression to go on with.
    fn error(&mut self, span: Span, message: impl Into<String>) -> Expr<'db> {
        self.errors.push(Error::new(span, message));
        self.already_reported(span)
    }

    /// Goes on after an error that something else reports.
    fn already_reported(&mut self, span: Span) -> Expr<'db> {
        self.broken = true;
        Expr::new(Ty::Error, span, ExprKind::Error)
    }

    fn mismatch(&mut self, expected: Ty<'db>, found: &Expr<'db>) -> Expr<'db> {
        let (expected, ty) = (self.known_ty(expected), self.known_ty(found.ty));
        if expected == Ty::Error || ty == Ty::Error {
            return self.already_reported(found.span);
        }
        let expected = expected.show(self.db);
        let ty = match ty {
            Ty::Unknown {
                can_be: CanBe::Number | CanBe::Int,
                ..
            } => "an integer".into(),
            ty => format!("`{}`", ty.show(self.db)),
        };
        let mut error = Error::new(found.span, format!("expected `{expected}`, found {ty}"));
        error.labels.extend(self.why(found));
        self.errors.push(error);
        self.already_reported(found.span)
    }

    /// Reads a type that is written where a value could be.
    fn ty(&mut self, e: &ast::Expr) -> Ty<'db> {
        let ty = self.read(|reader| reader.ty(e));
        if let Some(reason) = ty.misfit(self.db) {
            self.error(e.range(), reason);
        }
        ty
    }

    /// Reads something about types with what is in scope here.
    fn read<T>(&mut self, read: impl FnOnce(&mut Reader<'db>) -> T) -> T {
        let mut reader = Reader::new(self.db, self.file);
        reader.scope.clone_from(&self.scope);
        reader.class = self.class;
        let found = read(&mut reader);
        self.broken |= !reader.errors.is_empty();
        self.errors.append(&mut reader.errors);
        found
    }

    /// Checks a value that is used where its text is not.
    fn value(&mut self, e: &ast::Expr, ty: Option<Ty<'db>>) -> Expr<'db> {
        // One can use another, however little of the stack is left.
        let value = deep(|| {
            let mut value = match ty {
                Some(ty) => self.expect(e, ty),
                None => self.expr(e),
            };
            self.settle(&mut value);
            value
        });
        if value.ty == Ty::None {
            return self.error(e.range(), "a constant needs a value");
        }
        // Each use has variables of its own.
        if self.vars.len() > self.in_lambdas.len() {
            return self.error(
                e.range(),
                "an f-string cannot be a part of a constant or a default",
            );
        }
        if value.node_count() > MAX_SIZE {
            let message = "this needs too many constants and defaults inside one another";
            return self.error(e.range(), message);
        }
        value
    }
}
