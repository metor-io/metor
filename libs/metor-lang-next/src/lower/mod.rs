//! Turns the typed tree into MIR. Nothing can go wrong here.
//!
//! A call becomes a statement, whose result is a temporary. So whatever comes
//! before a call in an expression has to be kept, which [`Lower::keep`] does.

mod array;
mod call;
mod value;

use salsa::Database;

use crate::check;
use crate::db::{Def, DefKind};
use crate::host::default_values;
use crate::mir::{
    Borrow, Call, CompareOp, Expr, ExprKind as M, Function, Home, Local, LocalId, Op, Place,
    Scalar, Stmt,
};
use crate::syntax::Span;
use crate::tree::{self, ExprKind, VarId, VarKind};
use crate::types::{Instance, Int, Mode, Ty, class, signature, size, tag_offset};

/// A generic body with a type for each of its type parameters.
#[salsa::tracked(returns(ref))]
fn replaced<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<tree::Body<'db>> {
    let body = check::body(db, instance.def(db)).found.as_ref()?;
    Some(body.replace(db, instance.types(db)))
}

/// Lowers a function, unless the checker found something wrong. An extern has only
/// parameters.
#[salsa::tracked]
pub fn lower<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<Function<'db>> {
    let (def, types) = (instance.def(db), instance.types(db));
    let has_code = def.function(db).is_some() && def.kind(db) != DefKind::Signal;
    if !has_code && def.made(db).is_none() {
        return None;
    }
    let body = match types.is_empty() {
        true => check::body(db, def).found.as_ref()?,
        false => replaced(db, instance).as_ref()?,
    };
    let sig = signature(db, def);
    let returns = sig.returns.replace(db, types);
    let returns_address = sig.returns_address(db, returns);
    let has_out = !returns_address && returns != Ty::None && !returns.is_scalar();
    let lends = sig.lends.filter(|_| returns_address);
    let mut lower = Lower::new(db, &body.vars, lends);
    if has_out {
        lower.local(Home::Pointer);
    }
    let mut params = lower.locals.len() + sig.params.len();
    for var in &body.vars {
        let home = match var.kind {
            VarKind::Param(Mode::Change) | VarKind::Borrow(Mode::Change) => Home::Pointer,
            VarKind::Local if var.is_lent => Home::Memory(size(db, var.ty)),
            _ if var.ty.is_scalar() => Home::Register(lower.scalar_of(var.ty)),
            VarKind::Param(_) | VarKind::Borrow(_) | VarKind::Element => Home::Pointer,
            VarKind::Local => Home::Memory(size(db, var.ty)),
        };
        lower.homes.push(lower.locals.len());
        lower.locals.push(Local {
            home,
            name: var.name.clone(),
            owned: matches!(var.kind, VarKind::Local | VarKind::Param(Mode::Own)),
            has_slice: var.ty.can_borrow(db),
        });
    }
    if sig.external.is_some() {
        for constant in instance.constants(db) {
            lower.local(Home::Register(scalar_of(db, constant.ty(db))));
            params += 1;
        }
    } else if def.is_intrinsic(db) {
        lower.intrinsic(def.name(db), returns);
    } else {
        lower.copy_params();
        lower.block(&body.stmts);
    }
    let is_init = matches!(sig.params.first(), Some(first) if first.mode == Mode::Init);
    Some(Function {
        locals: lower.locals,
        params,
        result: match returns {
            Ty::None => None,
            _ if returns_address => Some(Scalar::Address),
            ty => ty.is_scalar().then(|| scalar_of(db, ty)),
        },
        init: def.method(db).filter(|_| is_init).map(|(class, _)| {
            // An `__init__` has only the type parameters of its class.
            Instance::new(db, class, types.to_vec())
        }),
        body: lower.out,
        calls: lower.calls,
    })
}

/// Makes the function that returns the defaults of another, or of a class.
#[salsa::tracked]
pub fn lower_defaults<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Function<'db>> {
    let values = default_values(db, def)?;
    let mut lower = Lower::new(db, &[], None);
    let out = Place::local(lower.local(Home::Pointer));
    Lower::into(&mut lower, &values, out);
    lower.out.push(Stmt::Return(None, values.span));
    Some(Function {
        locals: lower.locals,
        params: 1,
        result: None,
        init: None,
        body: lower.out,
        calls: lower.calls,
    })
}

pub(crate) fn scalar_of<'db>(db: &'db dyn Database, ty: Ty<'db>) -> Scalar {
    match ty {
        Ty::Int(int) => Scalar::Int(int),
        Ty::Float(float) => Scalar::Float(float),
        Ty::Enum(def) => Scalar::Int(class(db, def).repr()),
        Ty::Unknown { .. } => unreachable!("the checker settles every type"),
        // One that is given no value, and so is never used, can have any type.
        _ => Scalar::Bool,
    }
}

fn address<'db>(of: Place<'db>, span: Span) -> Expr<'db> {
    Expr::new(Scalar::Address, M::Pointer(of, span))
}

struct Lower<'db> {
    db: &'db dyn Database,
    vars: &'db [tree::Var<'db>],
    /// The local of each variable.
    homes: Vec<LocalId>,
    /// What for the function returns an address, if it does.
    lends: Option<Mode>,
    locals: Vec<Local>,
    /// The statements so far.
    out: Vec<Stmt<'db>>,
    calls: Vec<Call<'db>>,
    /// How many loops this is in the `else` of, inside the loop that a `break`
    /// ends. Each runs in its own loop.
    elses: u32,
}

impl<'db> Lower<'db> {
    fn new(db: &'db dyn Database, vars: &'db [tree::Var<'db>], lends: Option<Mode>) -> Self {
        Lower {
            db,
            vars,
            homes: Vec::with_capacity(vars.len()),
            lends,
            locals: Vec::new(),
            out: Vec::new(),
            calls: Vec::new(),
            elses: 0,
        }
    }

    fn scalar_of(&self, ty: Ty<'db>) -> Scalar {
        scalar_of(self.db, ty)
    }

    /// Collects the statements that `f` makes.
    fn aside<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> (T, Vec<Stmt<'db>>) {
        let outer = std::mem::take(&mut self.out);
        let result = f(self);
        (result, std::mem::replace(&mut self.out, outer))
    }

    /// Adds a temporary.
    fn local(&mut self, home: Home) -> LocalId {
        self.locals.push(Local {
            home,
            name: None,
            owned: true,
            has_slice: false,
        });
        self.locals.len() - 1
    }

    /// Adds a temporary that has room for a `ty`, even if that is a scalar.
    fn memory(&mut self, ty: Ty<'db>) -> Place<'db> {
        let local = self.local(Home::Memory(size(self.db, ty)));
        self.locals[local].has_slice = ty.can_borrow(self.db);
        Place::local(local)
    }

    /// Whether `e` is a `ref[T] | None`: a pointer to a value, or to nothing.
    fn is_nullable(&self, e: &tree::Expr<'db>) -> bool {
        let is_lent = match &e.kind {
            ExprKind::Var(var) => matches!(
                self.vars[*var].kind,
                VarKind::Param(Mode::Read) | VarKind::Borrow(Mode::Read)
            ),
            // An element can be an optional itself.
            ExprKind::Call(callee, _) => {
                self.gives_address(*callee, e.ty) && !e.is_element(self.db)
            }
            _ => false,
        };
        is_lent && matches!(e.ty, Ty::Option(_))
    }

    /// The pointer that `e` is, if it [is one](Self::is_nullable).
    fn nullable(&mut self, e: &tree::Expr<'db>) -> Option<LocalId> {
        self.is_nullable(e).then(|| self.place(e).local)
    }

    /// Makes the body of a function that the library marks with `@intrinsic`.
    fn intrinsic(&mut self, name: &str, returns: Ty<'db>) {
        match name {
            // What these make stays unset.
            "MaybeUninit.__init__" | "uninit_array" => {}
            "MaybeUninit.unsafe_take" | "_transmute" => self.same_bytes(returns),
            "_move_items" => self.move_items(),
            "_Float.sqrt" => {
                let (x, span) = (Place::local(self.homes[0]), Span::default());
                let ty = self.scalar_of(returns);
                let root = M::Sqrt(Box::new(Expr::new(ty, M::Load(x, span))));
                self.out.push(Stmt::Return(Some(Expr::new(ty, root)), span));
            }
            // Each call of these is written in place.
            _ if name.starts_with("Array.") || name.starts_with("Slice.") => {}
            _ => unreachable!("`{name}` is no intrinsic"),
        }
    }

    /// Returns the bytes of the first argument, as a value of the type `returns`.
    fn same_bytes(&mut self, returns: Ty<'db>) {
        let (from, span) = (Place::local(self.homes[0]), Span::default());
        if returns.is_scalar() {
            let value = Expr::new(self.scalar_of(returns), M::Load(from, span));
            return self.out.push(Stmt::Return(Some(value), span));
        }
        self.out.push(Stmt::Copy {
            to: Place::local(0),
            from,
            ty: returns,
            size: size(self.db, returns).size,
            count: None,
            takes: !returns.is_copy(self.db),
            span,
        });
    }

    /// Copies parameters that this changes to memory of its own. A scalar comes in
    /// a register, which is enough unless it is lent. All else that is `Copy` comes
    /// as a pointer to what the caller may still use.
    fn copy_params(&mut self) {
        for (
            var,
            tree::Var {
                ty,
                kind,
                is_lent,
                is_set,
                ..
            },
        ) in self.vars.iter().enumerate()
        {
            let is_changed = *is_lent || *is_set && !ty.is_scalar();
            if *kind != VarKind::Param(Mode::Own) || !is_changed || !ty.is_copy(self.db) {
                continue;
            }
            let from = Place::local(self.homes[var]);
            let to = self.memory(*ty);
            self.locals[to.local].name = self.vars[var].name.clone();
            self.homes[var] = to.local;
            let (span, size) = (Span::default(), size(self.db, *ty).size);
            self.out.push(Stmt::New(to.clone(), size, span));
            self.out.push(match ty.is_scalar() {
                true => {
                    let value = Expr::new(self.scalar_of(*ty), M::Load(from, span));
                    Stmt::Set(to, value, span)
                }
                false => Stmt::Copy {
                    to,
                    from,
                    ty: *ty,
                    size,
                    count: None,
                    takes: false,
                    span,
                },
            });
        }
    }

    fn var(&self, var: VarId) -> LocalId {
        self.homes[var]
    }

    fn set(&mut self, to: Place<'db>, value: Expr<'db>, span: Span) {
        self.out.push(Stmt::Set(to, value, span));
    }

    /// Works `value` out now, so that it can be used more than once.
    fn once(&mut self, value: Expr<'db>) -> Expr<'db> {
        if let M::Int(_) | M::Float(_) | M::Bool(_) = value.kind {
            return value;
        }
        let ty = value.ty;
        let local = Place::local(self.local(Home::Register(ty)));
        self.set(local.clone(), value, Span::default());
        Expr::new(ty, M::Load(local, Span::default()))
    }

    /// Works `value` out now if there is a call `before` it is used, so that all
    /// happens in the order of the source. What is only in registers stays as
    /// it is.
    fn keep(&mut self, value: Expr<'db>, before: bool) -> Expr<'db> {
        match before && self.depends_on_order(&value) {
            true => self.once(value),
            false => value,
        }
    }

    /// Whether a value could be another after a call, or could trap.
    fn depends_on_order(&self, value: &Expr<'db>) -> bool {
        let here = match &value.kind {
            M::Load(place, _) => !matches!(self.locals[place.local].home, Home::Register(_)),
            M::Binary(Op::FloorDiv | Op::Mod, ..) => true,
            _ => false,
        };
        here || value.parts().into_iter().any(|e| self.depends_on_order(e))
    }

    fn block(&mut self, stmts: &[tree::Stmt<'db>]) {
        for stmt in stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &tree::Stmt<'db>) {
        let stmt = match stmt {
            tree::Stmt::Set(place, value) => return self.assign(place, value),
            tree::Stmt::Borrow(var, place) => return self.stand_for(*var, place),
            tree::Stmt::Eval(e) => return self.eval(e),
            tree::Stmt::Return(None) => Stmt::Return(None, Span::default()),
            tree::Stmt::Return(Some(e)) => {
                let value = if let Some(mode) = self.lends {
                    let to = self.local(Home::Pointer);
                    match (mode, e.ty) {
                        (Mode::Read, Ty::Option(_)) => self.optional(to, e),
                        (Mode::Read, _) => self.borrow(to, e, Borrow::Read),
                        _ => self.borrow(to, e, Borrow::Change),
                    }
                    Some(address(Place::local(to), e.span))
                } else if e.ty == Ty::None {
                    self.eval(e);
                    None
                } else if e.ty.is_scalar() {
                    Some(self.scalar(e))
                } else {
                    // Nothing else can see where the result goes.
                    self.into(e, Place::local(0));
                    None
                };
                Stmt::Return(value, e.span)
            }
            tree::Stmt::If {
                test,
                then,
                or_else,
            } => {
                let test = self.scalar(test);
                let ((), then) = self.aside(|l| l.block(then));
                let ((), or_else) = self.aside(|l| l.block(or_else));
                Stmt::If {
                    test,
                    then,
                    or_else,
                }
            }
            tree::Stmt::While {
                test,
                body,
                or_else,
            } => {
                let ((), body) = self.aside(|l| {
                    let test = l.scalar(test);
                    if test.kind != M::Bool(true) {
                        l.elses += 1;
                        let ((), mut then) = l.aside(|l| l.block(or_else));
                        l.elses -= 1;
                        then.push(Stmt::Break(0));
                        l.out.push(Stmt::If {
                            test: Expr::bool(M::Not(Box::new(test))),
                            then,
                            or_else: Vec::new(),
                        });
                    }
                    let around = std::mem::take(&mut l.elses);
                    l.block(body);
                    l.elses = around;
                });
                Stmt::Loop(body)
            }
            tree::Stmt::Break => Stmt::Break(self.elses),
            tree::Stmt::Continue => Stmt::Continue(self.elses),
        };
        self.out.push(stmt);
    }

    /// Makes `var` stand for a place.
    fn stand_for(&mut self, var: VarId, place: &tree::Expr<'db>) {
        let (to, kind) = (self.var(var), self.vars[var].kind);
        let how = match kind {
            VarKind::Element | VarKind::Borrow(Mode::Read) => Borrow::Read,
            _ => Borrow::Change,
        };
        // What has a `T` for a type can be a scalar. Nothing changes it while this has
        // its name.
        if how == Borrow::Read && place.ty.is_scalar() {
            let value = self.scalar(place);
            return self.set(Place::local(to), value, place.span);
        }
        match (kind, place.ty) {
            (VarKind::Borrow(Mode::Read), Ty::Option(_)) => self.optional(to, place),
            _ => self.borrow(to, place, how),
        }
    }

    /// Works out what a `Let` names.
    fn name_all(&mut self, names: &[(VarId, tree::Expr<'db>)]) {
        for (var, value) in names {
            match self.vars[*var].kind {
                VarKind::Borrow(_) => self.stand_for(*var, value),
                _ => {
                    let place = ExprKind::Var(*var);
                    self.assign(&tree::Expr::new(value.ty, value.span, place), value);
                }
            }
        }
    }

    /// Works `e` out only for what else it does. It may have no value.
    fn eval(&mut self, e: &tree::Expr<'db>) {
        match &e.kind {
            ExprKind::None => {}
            ExprKind::Call(callee, args)
                if callee.built_in(self.db).is_some() && e.ty == Ty::None =>
            {
                self.set_slice(args);
            }
            ExprKind::Call(callee, args) if e.ty == Ty::None => {
                self.call(None, None, *callee, args, e.span);
            }
            ExprKind::If(parts) if e.ty == Ty::None => {
                let [test, then, or_else] = &**parts;
                let test = self.scalar(test);
                let ((), then) = self.aside(|l| l.eval(then));
                let ((), or_else) = self.aside(|l| l.eval(or_else));
                self.out.push(Stmt::If {
                    test,
                    then,
                    or_else,
                });
            }
            _ if e.ty.is_scalar() => {
                let value = self.scalar(e);
                self.once(value);
            }
            _ if self.nullable(e).is_some() => {}
            _ => {
                let to = self.local(Home::Pointer);
                self.borrow(to, e, Borrow::Read);
            }
        }
    }

    /// Points `to` to `e`, which this works out first if it is not a place.
    fn borrow(&mut self, to: LocalId, e: &tree::Expr<'db>, how: Borrow) {
        let place = self.place(e);
        self.point(to, place, e.ty, how, e.span);
    }

    fn point(&mut self, to: LocalId, place: Place<'db>, ty: Ty<'db>, how: Borrow, span: Span) {
        self.out.push(Stmt::Borrow {
            to,
            place,
            size: size(self.db, ty).size,
            how,
            span,
        });
    }

    /// Whether a call returns the address of its result, which is a `ty`.
    fn gives_address(&self, callee: Instance<'db>, ty: Ty<'db>) -> bool {
        signature(self.db, callee.def(self.db)).returns_address(self.db, ty)
    }

    /// Where `e` is. If it is not a place, this makes a temporary for it.
    fn place(&mut self, e: &tree::Expr<'db>) -> Place<'db> {
        match &e.kind {
            ExprKind::Var(var) => Place::local(self.var(*var)),
            ExprKind::Let(names, last) => {
                self.name_all(names);
                self.place(last)
            }
            ExprKind::Field(base, field) => self.place(base).field(self.db, base.ty, *field),
            // It is at the start of the whole.
            ExprKind::Inside(whole) => self.place(whole),
            ExprKind::Call(_, args) if e.is_element(self.db) => {
                self.element(&args[0].1, &args[1].1)
            }
            ExprKind::Call(callee, args) if self.gives_address(*callee, e.ty) => {
                let to = self.local(Home::Pointer);
                self.call(Some(to), None, *callee, args, e.span);
                Place::local(to)
            }
            _ => {
                let to = self.memory(e.ty);
                self.fill(e, to.clone());
                to
            }
        }
    }

    /// Whether `e` uses `local`, or anything that could borrow it.
    fn mentions(&self, e: &tree::Expr<'db>, local: LocalId) -> bool {
        let here = match e.kind {
            ExprKind::Var(var) => {
                let is_borrow =
                    matches!(self.vars[var].kind, VarKind::Borrow(_) | VarKind::Element);
                self.var(var) == local || is_borrow || self.vars[var].ty.can_borrow(self.db)
            }
            _ => false,
        };
        here || e.parts().into_iter().any(|part| self.mentions(part, local))
    }

    fn assign(&mut self, place: &tree::Expr<'db>, value: &tree::Expr<'db>) {
        if let ExprKind::Let(names, last) = &value.kind {
            self.name_all(names);
            return self.assign(place, last);
        }
        if value.ty.is_scalar() {
            let value = self.scalar(value);
            // Python works out an index after the value.
            let value = self.keep(value, place.has_call(self.db));
            let to = self.place(place);
            if to.fields.is_empty() && matches!(self.locals[to.local].home, Home::Memory(_)) {
                return self.renew(to, value, place);
            }
            return self.set(to, value, place.span);
        }
        // Python works out all of the place after the value.
        if !place.has_call(self.db) && (!place.has_index(self.db) || !value.has_effect(self.db)) {
            let to = self.place(place);
            return self.build(value, to, place.span);
        }
        let from = self.memory(value.ty);
        self.fill(value, from.clone());
        let to = self.place(place);
        self.replace(to, from, value.ty, place.span);
    }

    /// Gives a scalar variable that is in memory a value, which may be its first.
    fn renew(&mut self, to: Place<'db>, value: Expr<'db>, var: &tree::Expr<'db>) {
        let value = self.once(value);
        let size = size(self.db, var.ty).size;
        self.out.push(Stmt::New(to.clone(), size, var.span));
        self.set(to, value, var.span);
    }

    /// Replaces what is in `to` with `e`.
    fn build(&mut self, e: &tree::Expr<'db>, to: Place<'db>, span: Span) {
        if e.ty.is_scalar() {
            let value = self.scalar(e);
            return self.set(to, value, span);
        }
        let size = size(self.db, e.ty).size;
        if !self.mentions(e, to.local) {
            self.out.push(Stmt::New(to.clone(), size, span));
            return self.into(e, to);
        }
        // It could need what is there until all of it is worked out.
        let from = self.memory(e.ty);
        self.fill(e, from.clone());
        self.replace(to, from, e.ty, span);
    }

    /// Replaces what is in `to` with what is in `from`, which is not used again.
    fn replace(&mut self, to: Place<'db>, from: Place<'db>, ty: Ty<'db>, span: Span) {
        let size = size(self.db, ty).size;
        self.out.push(Stmt::New(to.clone(), size, span));
        self.out.push(Stmt::Copy {
            to,
            from,
            ty,
            size,
            count: None,
            takes: true,
            span,
        });
    }

    /// Puts `e` in `to`, a new temporary.
    fn fill(&mut self, e: &tree::Expr<'db>, to: Place<'db>) {
        let size = size(self.db, e.ty).size;
        self.out.push(Stmt::New(to.clone(), size, e.span));
        self.into(e, to);
    }
}
