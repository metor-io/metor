//! Runs what works on a `T` on a class that has one inside, by the `__apply__` of that
//! class.
//!
//! Whatever finds that it cannot take a wrapper calls [`lift`](Checker::lift), and goes on
//! with a variable for what is inside. Once the whole operation is checked,
//! [`applied`](Checker::applied) makes a function of it, and passes that to `__apply__`.
//! What else the operation uses is worked out before that, and is then in the function.

use salsa::Database;

use super::{Checker, Expr, ExprKind, Mode, Ty, Var, VarId, VarKind};
use crate::db::{Def, DefKind};
use crate::syntax::Error;
use crate::tree::{Body, Lambda, Made, Stmt};
use crate::types::{APPLY, CanBe, Instance, RETURNS_SLICE, Tuple, signature};

/// A variable for what is inside a wrapper, and that.
pub(super) struct Hole<'db> {
    var: VarId,
    wrapper: Expr<'db>,
    /// How many wrappers this one is in.
    depth: usize,
}

/// An `__apply__`, with what its function takes and returns.
struct Apply<'db> {
    method: Instance<'db>,
    takes: Vec<Ty<'db>>,
    returns: Ty<'db>,
}

/// The function that an `__apply__` takes, as its types and what it returns.
fn takes_function<'db>(
    db: &'db dyn Database,
    method: Def<'db>,
) -> Option<(&'db [Ty<'db>], Ty<'db>)> {
    let function = signature(db, method).params.get(1)?;
    function.ty.as_function(db)?.as_call(db)
}

/// Finds what is wrong with an `__apply__`.
pub(super) fn errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let Some((class, APPLY)) = def.method(db) else {
        return Vec::new();
    };
    let params = &signature(db, def).params;
    let sides = params.len().saturating_sub(1);
    let is_read = |mode| matches!(mode, Mode::Read | Mode::Own);
    let own = Instance::own(db, class).ty(db);
    let other = params.get(2).map(|param| param.ty);
    let is_right = class.kind(db) == DefKind::Class
        && signature(db, def).has_self
        && (1..=2).contains(&sides)
        && params
            .iter()
            .all(|param| is_read(param.mode) && !param.has_default)
        && (params[0].mode == Mode::Read || own.is_copy(db))
        && takes_function(db, def).is_some_and(|(takes, _)| takes.len() == sides)
        && other.is_none_or(|ty| ty.instance(db).is_some_and(|of| of.def(db) == class));
    let versions = def.versions(db);
    let same = |other: &&Def<'db>| signature(db, **other).params.len() == sides + 1;
    let message = if !is_right {
        let name = own.show(db);
        format!(
            "this has to be `def __apply__[R](self, f: Fn[[T], R]) -> ..`, and with `@overload` \
             also `def __apply__[U, R](self, f: Fn[[T, U], R], other: {name}) -> ..`"
        )
    } else if versions.iter().filter(same).count() > 1 {
        "there is another `__apply__` for as many values".into()
    } else if versions
        .iter()
        .all(|def| signature(db, *def).params.len() == 3)
    {
        "this also needs an `__apply__` for one value, as in `def __apply__[R](self, f: Fn[[T], R])`"
            .into()
    } else {
        return Vec::new();
    };
    vec![Error::new(def.name_span(db), message)]
}

impl<'db> Checker<'db> {
    /// The `__apply__` of a class for a function of this many values.
    fn apply_of(&mut self, ty: Ty<'db>, sides: usize) -> Option<Apply<'db>> {
        let db = self.db;
        let Ty::Class(of) = self.known_ty(ty) else {
            return None;
        };
        let first = super::call::method(db, of.def(db), APPLY)?;
        let mut all = first.versions(db).into_iter();
        let method = all.find(|def| signature(db, *def).params.len() == sides + 1)?;
        let (takes, returns) = takes_function(db, method)?;
        if takes.len() != sides {
            return None;
        }
        let types = self.type_args(method, of.types(db), None);
        Some(Apply {
            takes: takes.iter().map(|ty| ty.replace(db, &types)).collect(),
            returns: returns.replace(db, &types),
            method: Instance::new(db, method, types),
        })
    }

    /// Whether what is inside a value of this type can be used in its place.
    pub(super) fn is_wrapper(&self, ty: Ty<'db>) -> bool {
        let Ty::Class(of) = self.known_ty(ty) else {
            return false;
        };
        let method = super::call::method(self.db, of.def(self.db), APPLY);
        method.is_some_and(|def| {
            let mut all = def.versions(self.db).into_iter();
            all.any(|def| takes_function(self.db, def).is_some_and(|(takes, _)| takes.len() == 1))
        })
    }

    /// Stands for what is inside a wrapper, until [`applied`](Self::applied). Anything else
    /// stays as it is.
    pub(super) fn lift(&mut self, e: Expr<'db>) -> Expr<'db> {
        let Some(apply) = self.apply_of(e.ty, 1) else {
            return e;
        };
        let (ty, span) = (self.known_ty(apply.takes[0]), e.span);
        let var = self.new_var(None, ty, VarKind::Param(Mode::Read));
        let around = match e.kind {
            ExprKind::Var(var) => self.holes.iter().find(|hole| hole.var == var),
            _ => None,
        };
        let depth = around.map_or(0, |hole| hole.depth + 1);
        self.holes.push(Hole {
            var,
            wrapper: e,
            depth,
        });
        Expr::new(ty, span, ExprKind::Var(var))
    }

    /// Whether a variable stands for what is inside a wrapper.
    pub(super) fn is_inside(&self, var: VarId) -> bool {
        self.holes.iter().any(|hole| hole.var == var)
    }

    /// How many wrappers are lifted by now.
    pub(super) fn lifted(&self) -> usize {
        self.holes.len()
    }

    /// Has the wrappers that were lifted since there were `before` run `body`, if there
    /// are any. `name` is how source calls what that does.
    pub(super) fn applied(&mut self, before: usize, name: &str, mut body: Expr<'db>) -> Expr<'db> {
        let mut holes = self.holes.split_off(before);
        if !holes.is_empty() && is_wrong(&body) {
            return self.already_reported(body.span);
        }
        // A wrapper that is in another runs first, and the other then runs that.
        while !holes.is_empty() {
            let depths = holes.iter().map(|hole| hole.depth);
            let deepest = depths.max().expect("there is one");
            let (inner, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut holes)
                .into_iter()
                .partition(|hole| hole.depth == deepest);
            holes = rest;
            body = self.run_all(name, inner, body);
            if body.ty == Ty::Error {
                return body;
            }
        }
        body
    }

    /// Has some wrappers of one kind run `body`.
    fn run_all(&mut self, name: &str, mut holes: Vec<Hole<'db>>, mut body: Expr<'db>) -> Expr<'db> {
        let span = body.span;
        let types = holes.iter().map(|hole| self.known_ty(hole.wrapper.ty));
        let types: Vec<_> = types.collect();
        if let Some(other) = types.iter().find(|ty| !ty.has_name_of(self.db, types[0])) {
            let [a, b] = [types[0], *other].map(|ty| ty.show(self.db));
            let message = format!(
                "`{name}` has to run on what is in a `{a}` and in a `{b}`, and either could be \
                 the outer one"
            );
            return self.error(span, message);
        }
        while holes.len() > 2 {
            let rest = holes.split_off(2);
            let Some(pair) = self.pair(name, holes, &mut body) else {
                return self.already_reported(span);
            };
            holes = vec![pair];
            holes.extend(rest);
        }
        self.run(name, holes, body)
    }

    /// Makes one wrapper of two, with both values in it. `body` then uses that.
    fn pair(
        &mut self,
        name: &str,
        holes: Vec<Hole<'db>>,
        body: &mut Expr<'db>,
    ) -> Option<Hole<'db>> {
        let span = body.span;
        let depth = holes[0].depth;
        let vars: Vec<_> = holes.iter().map(|hole| hole.var).collect();
        let types: Vec<_> = vars.iter().map(|var| self.vars[*var].ty).collect();
        let parts = vars.iter().zip(&types).enumerate();
        let parts =
            parts.map(|(i, (var, ty))| (i, self.take(Expr::new(*ty, span, ExprKind::Var(*var)))));
        let parts = parts.collect();
        let ty = Ty::Tuple(Tuple::new(self.db, types));
        let both = self.run(name, holes, Expr::new(ty, span, ExprKind::Make(parts)));
        let both = self.lift(both);
        let ExprKind::Var(pair) = both.kind else {
            return None;
        };
        let mut hole = self.holes.pop().expect("this lifted it");
        hole.depth = depth;
        name_parts(body, &vars, &Expr::new(both.ty, span, ExprKind::Var(pair)));
        Some(hole)
    }

    /// Calls the `__apply__` for one or two wrappers.
    fn run(&mut self, name: &str, holes: Vec<Hole<'db>>, mut body: Expr<'db>) -> Expr<'db> {
        let span = body.span;
        let Some(apply) = self.apply_of(holes[0].wrapper.ty, holes.len()) else {
            let ty = self.known_ty(holes[0].wrapper.ty).show(self.db);
            let message = format!(
                "`{ty}` has no `__apply__` for two values, so `{name}` does not work on two of them"
            );
            return self.error(span, message);
        };
        let params: Vec<_> = holes.iter().map(|hole| hole.var).collect();
        for (param, wanted) in params.iter().zip(&apply.takes) {
            let ty = self.vars[*param].ty;
            if self.unify(*wanted, ty, span).is_none() {
                let found = Expr::new(ty, span, ExprKind::Var(*param));
                return self.mismatch(*wanted, &found);
            }
        }
        let mut captures = Vec::new();
        if !self.take_out(name, &mut body, &params, &mut captures) {
            return self.already_reported(span);
        }
        let body = self.take(body);
        if body.ty == Ty::Error {
            return self.already_reported(span);
        }
        if self.unify(apply.returns, body.ty, span).is_none() {
            return self.mismatch(apply.returns, &body);
        }
        // What a function reads from itself runs as one, before that is passed.
        let starts = captures
            .iter()
            .map(|(_, e): &(_, Expr<'db>)| e.span.start());
        let at = starts.clone().min();
        let last = starts.max();
        let mut args = Vec::with_capacity(3);
        let mut is_split = false;
        for (param, hole) in [0, 2].into_iter().zip(holes) {
            let start = hole.wrapper.span.start();
            is_split |= at < Some(start) && Some(start) < last;
            args.push((param, hole.wrapper));
        }
        let mut values = args
            .iter()
            .map(|(_, e)| e)
            .chain(captures.iter().map(|(_, e)| e));
        if is_split && values.any(|e| e.has_effect(self.db)) {
            let message = "give each of these a name first, so that all of them run in order";
            return self.error(span, message);
        }
        let lambda = Lambda {
            name: name.into(),
            params,
            captures,
            body,
        };
        let ty = self.unknown(CanBe::Any);
        let lambda = Expr::new(ty, span, ExprKind::Lambda(Box::new(lambda)));
        args.push((1, lambda));
        args.sort_by_key(|(param, e)| match (param, at) {
            (1, Some(at)) => at,
            (1, None) => span.end(),
            _ => e.span.start(),
        });
        self.operate(apply.method, args, span)
    }

    /// Takes all out of `e` that does not use one of `params`, so that it runs once and
    /// before. Returns whether that is possible.
    fn take_out(
        &mut self,
        name: &str,
        e: &mut Expr<'db>,
        params: &[VarId],
        captures: &mut Vec<(VarId, Expr<'db>)>,
    ) -> bool {
        use ExprKind::{Bool, Const, Float, FromEnd, Int, None};
        if let Int(_) | Float(_) | Bool(_) | Const(_) | FromEnd(_) | None = e.kind {
            return true;
        }
        // A function in this one stays there, and only what it takes along is taken out.
        if uses(e, params) || matches!(e.kind, ExprKind::Lambda(_)) {
            if let ExprKind::Call(callee, args) = &e.kind {
                let sig = signature(self.db, callee.def(self.db));
                let mut modes = args.iter().map(|(param, _)| sig.params[*param].mode);
                if modes.any(|mode| mode == Mode::Change) {
                    let called = callee.def(self.db).called(self.db);
                    let message = format!(
                        "`{called}` changes what it is given, so it cannot run on what is in a wrapper"
                    );
                    self.error(e.span, message);
                    return false;
                }
            }
            let mut parts = e.parts_mut().into_iter();
            return parts.all(|part| self.take_out(name, part, params, captures));
        }
        let (ty, span) = (self.known_ty(e.ty), e.span);
        if !ty.is_copy(self.db) {
            let ty = ty.show(self.db);
            let message = format!(
                "`{name}` runs on what is in a wrapper here, and can only take what is `Copy` \
                 along, which `{ty}` is not"
            );
            self.error(span, message);
            return false;
        }
        let var = self.new_var(Option::None, ty, VarKind::Param(Mode::Read));
        let place = Expr::new(ty, span, ExprKind::Var(var));
        let place = match e.is_place(self.db) {
            true => place,
            // Whatever gets a value of its own can change that.
            false => self.take(place),
        };
        let value = std::mem::replace(e, place);
        captures.push((var, self.take(value)));
        true
    }

    /// Makes a function of a [`Lambda`], now that all its types are known.
    pub(super) fn settle_lambda(&mut self, e: &mut Expr<'db>) {
        let ExprKind::Lambda(lambda) = std::mem::replace(&mut e.kind, ExprKind::Error) else {
            unreachable!("this is only for one");
        };
        let Lambda {
            name,
            params,
            mut captures,
            mut body,
        } = *lambda;
        self.settle(&mut body);
        for (_, value) in &mut captures {
            self.settle(value);
        }
        let ids: Vec<_> = params
            .iter()
            .chain(captures.iter().map(|(var, _)| var))
            .copied()
            .collect();
        let types: Vec<_> = ids
            .iter()
            .map(|var| self.settled(self.vars[*var].ty))
            .collect();
        self.in_lambdas.extend_from_slice(&ids);
        // An error in it is reported by now.
        if body.ty == Ty::Error || types.contains(&Ty::Error) {
            *e = self.already_reported(e.span);
            return;
        }
        if body.ty.has_slice(self.db) {
            *e = self.error(e.span, RETURNS_SLICE);
            return;
        }
        if !number(&mut body, &ids) {
            let message = "text cannot be put together in here; give it a name first";
            *e = self.error(e.span, message);
            return;
        }
        let made = Made {
            scope: self.scope.clone(),
            returns: body.ty,
            fields: types[params.len()..].to_vec(),
            params: types[..params.len()].to_vec(),
            body,
        };
        let def = Def::of_made(self.db, self.file, name, e.span, made);
        let ty = Ty::Class(Instance::own(self.db, def));
        self.unify(e.ty, ty, e.span);
        let values = captures.into_iter().map(|(_, value)| value);
        *e = Expr::new(ty, e.span, ExprKind::Make(values.enumerate().collect()));
    }
}

/// The body of a function that [`settle_lambda`](Checker::settle_lambda) made. Its `self`
/// is the first variable, and has what comes after its parameters in fields.
pub(super) fn made_body<'db>(db: &'db dyn Database, def: Def<'db>, made: &Made<'db>) -> Body<'db> {
    let vars = signature(db, def).params.iter().map(|param| Var {
        name: Some(param.name.clone()),
        ty: param.ty,
        kind: VarKind::Param(param.mode),
        is_lent: false,
        is_set: false,
    });
    let vars: Vec<_> = vars.collect();
    let mut body = made.body.clone();
    name_fields(&mut body, vars[0].ty, made.params.len());
    Body {
        vars,
        stmts: vec![Stmt::Return(Some(body))],
    }
}

/// Makes each variable of a [`Made`] a parameter, or else a field of `own`.
fn name_fields<'db>(e: &mut Expr<'db>, own: Ty<'db>, params: usize) {
    if let ExprKind::Var(var) = e.kind {
        e.kind = match var.checked_sub(params) {
            Option::None => ExprKind::Var(var + 1),
            Some(field) => {
                let own = Expr::new(own, e.span, ExprKind::Var(0));
                ExprKind::Field(Box::new(own), field)
            }
        };
    } else {
        for part in e.parts_mut() {
            name_fields(part, own, params);
        }
    }
}

/// Makes each variable in `e` its place in `vars`. Returns whether all are there.
fn number(e: &mut Expr<'_>, vars: &[VarId]) -> bool {
    if let ExprKind::Var(var) = &mut e.kind {
        let found = vars.iter().position(|other| other == var);
        *var = found.unwrap_or(*var);
        return found.is_some();
    }
    let mut parts = e.parts_mut().into_iter();
    parts.all(|part| number(part, vars))
}

/// Whether something in `e` is an error that is reported already.
fn is_wrong(e: &Expr<'_>) -> bool {
    e.ty == Ty::Error || e.parts().into_iter().any(is_wrong)
}

/// Whether `e` uses one of these variables.
fn uses(e: &Expr<'_>, vars: &[VarId]) -> bool {
    match &e.kind {
        ExprKind::Var(var) => vars.contains(var),
        _ => e.parts().into_iter().any(|part| uses(part, vars)),
    }
}

/// Makes each of `vars` in `e` that part of `pair`.
fn name_parts<'db>(e: &mut Expr<'db>, vars: &[VarId], pair: &Expr<'db>) {
    if let ExprKind::Var(var) = e.kind
        && let Some(part) = vars.iter().position(|other| *other == var)
    {
        e.kind = ExprKind::Field(Box::new(pair.clone()), part);
        return;
    }
    for part in e.parts_mut() {
        name_parts(part, vars, pair);
    }
}
