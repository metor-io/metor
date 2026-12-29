//! Checks that MIR is well formed.
//!
//! Both backends and the interpreter take lowering's word for
//! this. A mistake there is wrong in all of them alike, so comparing them does
//! not find it. This runs on every function before any code is made for it.
//!
//! It checks that:
//!
//! - every local exists, and is read only after it was set on every path;
//! - operands, results, and arguments have the types that they are used as;
//! - an access at a place known here stays inside the value it is in, and a
//!   copy does not overlap itself;
//! - `break` and `continue` are in a loop, and every path returns a result.

use salsa::Database;

use crate::db::{Def, Instance};
use crate::describe;
use crate::entry::{invoke, record};
use crate::lower::{default_fields, default_memory, default_params, lower};
use crate::mir::{
    Arg, Borrow, Callee, Expr, ExprKind, Function, Local, Note, Op, Place, Scalar, Stmt,
};
use crate::node;
use crate::types::{Ty, init, signature};

/// Returns a compiler-bug message if `instance`'s MIR is malformed.
#[salsa::tracked]
pub fn fault<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<String> {
    let lowered = lower(db, instance);
    if lowered.hid {
        return Some(HIDDEN_ERROR_MSG.into());
    }
    check(db, &lowered.function).err()
}

/// Only functions without user errors are verified, so a hidden error means no
/// definition reported it.
const HIDDEN_ERROR_MSG: &str = "an error in a constant or a default was not reported";

/// The same for the functions that the compiler writes for one that is exported,
/// and to make the classes it takes.
#[salsa::tracked]
pub fn export_fault<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<String> {
    let instance = Instance::plain(db, def);
    let all = || {
        check(db, default_params(db, instance))?;
        if node::takes_memory(db, def) {
            check(db, &default_memory(db, instance).function)?;
        }
        for param in &signature(db, instance).params {
            if let Ty::Struct(class) = param.ty
                && describe::constructor(db, class).is_some()
            {
                match init(db, class) {
                    Some(init) => check(db, default_params(db, init))?,
                    None => check(db, default_fields(db, class))?,
                }
            }
        }
        check(db, &record())?;
        // For each size of pointer.
        check(db, &invoke(db, instance, 4))?;
        check(db, &invoke(db, instance, 8))
    };
    all().err()
}

type CheckResult<T = ()> = Result<T, String>;

/// Checks one function's MIR invariants.
pub(crate) fn check<'db>(db: &'db dyn Database, function: &Function<'db>) -> CheckResult {
    if function.param_count > function.locals.len()
        || function.borrows.len() != function.param_count
    {
        return Err("parameter count does not match locals or borrows".into());
    }
    for local in &function.locals {
        if let Local::Memory { align, .. } = local
            && !align.is_power_of_two()
        {
            return Err(format!("non-power-of-two alignment: {align}"));
        }
    }
    let mut set = vec![false; function.locals.len()];
    set[..function.param_count].fill(true);
    let mut checker = Checker {
        db,
        function,
        init: InitState::Reachable(set),
        implied: Vec::new(),
        loops: Vec::new(),
    };
    checker.block(&function.body)?;
    if matches!(checker.init, InitState::Reachable(_)) && function.result.is_some() {
        return Err("a path returns nothing".into());
    }
    Ok(())
}

/// Initialization state of locals at a program point.
#[derive(Clone)]
enum InitState {
    Unreachable,
    Reachable(Vec<bool>),
}

impl InitState {
    fn take(&mut self) -> Self {
        std::mem::replace(self, InitState::Unreachable)
    }

    fn join(self, other: Self) -> Self {
        match (self, other) {
            (InitState::Reachable(mut a), InitState::Reachable(b)) => {
                a.iter_mut().zip(b).for_each(|(a, b)| *a &= b);
                InitState::Reachable(a)
            }
            (InitState::Unreachable, other) | (other, InitState::Unreachable) => other,
        }
    }
}

struct Checker<'a, 'db> {
    db: &'db dyn Database,
    function: &'a Function<'db>,
    init: InitState,
    /// Locals implied initialized whenever a boolean guard flag is true.
    implied: Vec<(u32, Vec<bool>)>,
    /// Per enclosing loop, initialization state at loop exit (`break`).
    loops: Vec<InitState>,
}

impl<'db> Checker<'_, 'db> {
    fn local(&self, local: u32) -> CheckResult<Local> {
        self.function
            .locals
            .get(local as usize)
            .copied()
            .ok_or_else(|| format!("no local {local}"))
    }

    /// Verifies that a scalar or pointer local is initialized at this point.
    fn check_initialized(&self, local: u32) -> CheckResult {
        match &self.init {
            InitState::Reachable(set) if !set[local as usize] => {
                Err(format!("local {local} is read before it is set"))
            }
            _ => Ok(()),
        }
    }

    fn assign(&mut self, local: u32) {
        self.implied.retain(|(flag, _)| *flag != local);
        if let InitState::Reachable(set) = &mut self.init {
            set[local as usize] = true;
        }
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) -> CheckResult {
        stmts.iter().try_for_each(|stmt| self.stmt(stmt))
    }

    fn stmt(&mut self, stmt: &Stmt<'db>) -> CheckResult {
        match stmt {
            Stmt::Assign(place, value) => {
                self.expr(value)?;
                self.write(place, value.ty)
            }
            Stmt::Copy { to, from, size } => {
                self.place(to, (*size).into())?;
                self.place(from, (*size).into())?;
                let apart = to.offset.abs_diff(from.offset);
                let same = to.local == from.local && to.indices == from.indices;
                if same && apart > 0 && apart < *size {
                    return Err("a copy overlaps itself".into());
                }
                Ok(())
            }
            Stmt::Zero { at, size } => self.place(at, (*size).into()),
            Stmt::Move { to, from, size } => {
                self.place(to, 0)?;
                self.place(from, 0)?;
                self.check_int(size)
            }
            Stmt::Point { to, address } => {
                self.expect_type(address, Scalar::Address)?;
                let kind = self.local(*to)?;
                if kind != Local::Pointer {
                    return Err(format!("expected pointer local {to}, found {kind:?}"));
                }
                self.assign(*to);
                Ok(())
            }
            Stmt::Assert(test) => self.expect_type(test, Scalar::Bool),
            Stmt::Call { to, callee, args } => self.call(to.as_ref(), *callee, args),
            Stmt::If { test, then, orelse } => {
                self.expect_type(test, Scalar::Bool)?;
                let flag = match &*test.kind {
                    ExprKind::Load(place) => Some(place.local),
                    _ => None,
                };
                let (before, implied) = (self.init.clone(), self.implied.clone());
                let more = implied.iter().find(|(local, _)| Some(*local) == flag);
                if let (InitState::Reachable(set), Some((_, more))) = (&mut self.init, more) {
                    set.iter_mut()
                        .zip(more)
                        .for_each(|(set, more)| *set |= more);
                }
                self.block(then)?;
                let after_then = std::mem::replace(&mut self.init, before);
                let implied_then = std::mem::replace(&mut self.implied, implied);
                self.block(orelse)?;
                let after_else = self.init.take();
                // What was implied still is, if neither side set the flag.
                self.implied
                    .retain(|(flag, _)| implied_then.iter().any(|(other, _)| other == flag));
                // If the flag is true now, it was then too, so `then` ran.
                if orelse.is_empty()
                    && let (Some(flag), InitState::Reachable(set)) = (flag, &after_then)
                    && let Local::Scalar(_) = self.local(flag)?
                {
                    self.implied.retain(|(other, _)| *other != flag);
                    self.implied.push((flag, set.clone()));
                }
                self.init = after_then.join(after_else);
                Ok(())
            }
            Stmt::Loop(body) => {
                // Going around again only sets more, so once through is enough.
                // But it can also change a flag.
                self.implied.clear();
                self.loops.push(InitState::Unreachable);
                self.block(body)?;
                self.implied.clear();
                self.init = self.loops.pop().ok_or("a loop ends twice")?;
                Ok(())
            }
            Stmt::Break => {
                let init = self.init.take();
                let end = self.loops.last_mut().ok_or("a `break` is in no loop")?;
                *end = end.take().join(init);
                Ok(())
            }
            Stmt::Continue => {
                self.init = InitState::Unreachable;
                self.loops.last().ok_or("a `continue` is in no loop")?;
                Ok(())
            }
            Stmt::Return(value) => {
                match (value, self.function.result) {
                    (Some(value), Some(result)) => self.expect_type(value, result)?,
                    (None, None) => {}
                    (value, result) => {
                        let found = value.as_ref().map(|value| value.ty);
                        return Err(format!("it returns {found:?}, not {result:?}"));
                    }
                }
                self.init = InitState::Unreachable;
                Ok(())
            }
            Stmt::Note(note) => match note {
                Note::View { view, .. } => {
                    if self.local(*view)? != Local::Pointer {
                        return Err(format!("local {view} is no view"));
                    }
                    self.local(view + 1)?;
                    self.check_initialized(*view)?;
                    self.check_initialized(view + 1)
                }
                Note::Exclusive { to, .. } => {
                    if self.local(*to)? != Local::Pointer {
                        return Err(format!("local {to} is no pointer"));
                    }
                    self.check_initialized(*to)
                }
                Note::Changed { at, size } | Note::Moved { at, size } => {
                    self.place(at, (*size).into())
                }
            },
        }
    }

    /// Verifies that a `ty` can be written to `place` and marks it initialized.
    fn write(&mut self, place: &Place, ty: Scalar) -> CheckResult {
        let Local::Scalar(own) = self.local(place.local)? else {
            return self.place(place, ty.bytes().into());
        };
        self.check_whole_scalar(place)?;
        if own != ty {
            return Err(format!("local {} is {own:?}, not {ty:?}", place.local));
        }
        self.assign(place.local);
        Ok(())
    }

    /// Verifies that `place` refers to an entire scalar local without offset/indices.
    fn check_whole_scalar(&self, place: &Place) -> CheckResult {
        if !place.is_direct_local() {
            return Err(format!("part of scalar local {}", place.local));
        }
        Ok(())
    }

    /// Verifies a memory access of `size` bytes at `place`.
    fn place(&self, place: &Place, size: u64) -> CheckResult {
        let local = place.local;
        let room = match self.local(local)? {
            Local::Scalar(_) => return Err(format!("scalar local {local} is not in memory")),
            Local::Memory { size, .. } => Some(size),
            Local::Pointer => {
                self.check_initialized(local)?;
                match self.function.borrows.get(local as usize) {
                    Some(
                        Borrow::Shared(size)
                        | Borrow::Exclusive(size)
                        | Borrow::Out(size)
                        | Borrow::Owned(size),
                    ) => Some(*size),
                    _ => None,
                }
            }
        };
        // The furthest that the first byte can be, unless only running says.
        let mut furthest = Some(u64::from(place.offset));
        for index in &place.indices {
            self.check_int(&index.index)?;
            let mut most = const_u64(&index.index);
            if let Some(len) = &index.len {
                self.check_int(len)?;
                if len.ty != index.index.ty {
                    let (index_ty, len_ty) = (index.index.ty, len.ty);
                    return Err(format!(
                        "an index is {index_ty:?}, and its limit {len_ty:?}"
                    ));
                }
                // One that is out of range traps.
                most = match (most, const_u64(len)) {
                    (Some(index), Some(len)) if index >= len => return Ok(()),
                    (Some(index), _) => Some(index),
                    (None, Some(0)) => return Ok(()),
                    (None, len) => len.map(|len| len - 1),
                };
            }
            furthest = furthest
                .zip(most)
                .and_then(|(at, most)| most.checked_mul(index.stride.into())?.checked_add(at));
        }
        if let (Some(at), Some(room)) = (furthest, room)
            && at.saturating_add(size) > room.into()
        {
            return Err(format!(
                "{size} bytes at {at} of local {local}, which has {room}"
            ));
        }
        Ok(())
    }

    fn check_int(&self, e: &Expr) -> CheckResult {
        self.expr(e)?;
        match e.ty {
            Scalar::Int(_) => Ok(()),
            ty => Err(format!("expected integer scalar, found {ty:?}")),
        }
    }

    fn expect_type(&self, e: &Expr, ty: Scalar) -> CheckResult {
        self.expr(e)?;
        if e.ty != ty {
            return Err(format!("expected {ty:?}, found {:?}", e.ty));
        }
        Ok(())
    }

    fn expr(&self, e: &Expr) -> CheckResult {
        let ensure = |valid: bool| {
            valid
                .then_some(())
                .ok_or_else(|| format!("{:?} cannot be {:?}", e.kind, e.ty))
        };
        let (int, float) = (
            matches!(e.ty, Scalar::Int(_)),
            matches!(e.ty, Scalar::Float(_)),
        );
        match &*e.kind {
            ExprKind::Int(value) => match e.ty {
                Scalar::Int(ty) => ensure(ty.contains(*value)),
                ty => ensure(ty == Scalar::Address && *value == 0),
            },
            ExprKind::Float(_) => ensure(float),
            ExprKind::Bool(_) => ensure(e.ty == Scalar::Bool),
            ExprKind::Load(place) => match self.local(place.local)? {
                Local::Scalar(ty) => {
                    self.check_whole_scalar(place)?;
                    self.check_initialized(place.local)?;
                    ensure(e.ty == ty)
                }
                _ => self.place(place, e.ty.bytes().into()),
            },
            ExprKind::Address(place) => {
                self.place(place, 0)?;
                ensure(e.ty == Scalar::Address)
            }
            ExprKind::Data(bytes) => ensure(e.ty == Scalar::Address && !bytes.is_empty()),
            ExprKind::NotNull(local) => {
                if self.local(*local)? != Local::Pointer {
                    return Err(format!("local {local} is no pointer"));
                }
                self.check_initialized(*local)?;
                ensure(e.ty == Scalar::Bool)
            }
            ExprKind::Neg(a) => {
                self.expect_type(a, e.ty)?;
                ensure(int || float)
            }
            ExprKind::Not(a) => {
                self.expect_type(a, Scalar::Bool)?;
                ensure(e.ty == Scalar::Bool)
            }
            ExprKind::Binary(op, a, b) => {
                self.expect_type(a, e.ty)?;
                self.expect_type(b, e.ty)?;
                ensure(match op {
                    Op::Add | Op::Sub | Op::Mul => int || float,
                    Op::Div | Op::Min | Op::Max => float,
                    Op::FloorDiv | Op::Mod | Op::Shl | Op::Shr => int,
                    Op::And | Op::Or | Op::Xor => int || e.ty == Scalar::Bool,
                })
            }
            ExprKind::Compare(_, a, b) => {
                self.expr(a)?;
                self.expect_type(b, a.ty)?;
                ensure(e.ty == Scalar::Bool)
            }
            ExprKind::And(a, b) | ExprKind::Or(a, b) => {
                self.expect_type(a, Scalar::Bool)?;
                self.expect_type(b, Scalar::Bool)?;
                ensure(e.ty == Scalar::Bool)
            }
            ExprKind::If(test, a, b) => {
                self.expect_type(test, Scalar::Bool)?;
                self.expect_type(a, e.ty)?;
                self.expect_type(b, e.ty)
            }
            ExprKind::Convert(a) => {
                self.expr(a)?;
                ensure((int || float) && a.ty != Scalar::Address)
            }
            ExprKind::Sqrt(a) => {
                self.expect_type(a, e.ty)?;
                ensure(float)
            }
        }
    }

    fn call(&mut self, to: Option<&Place>, callee: Callee<'db>, args: &[Arg]) -> CheckResult {
        let mut actual_args = Vec::with_capacity(args.len());
        for arg in args {
            actual_args.push(match arg {
                Arg::Value(value) => {
                    self.expr(value)?;
                    value.ty
                }
                Arg::Address(place) => {
                    self.place(place, 0)?;
                    Scalar::Address
                }
                Arg::Optional { place, tag } => {
                    self.place(place, u64::from(*tag) + 1)?;
                    Scalar::Address
                }
                Arg::Pointer(local) => {
                    match self.local(*local)? {
                        Local::Pointer => self.check_initialized(*local)?,
                        other => return Err(format!("it passes on local {local}, {other:?}")),
                    }
                    Scalar::Address
                }
                Arg::Null => Scalar::Address,
                Arg::Site(_) => Scalar::U32,
            });
        }
        // A linked library's functions are checked where they are declared.
        let Callee::Def(instance) = callee else {
            return self.receive(to, None);
        };
        let target_fn = &lower(self.db, instance).function;
        let expected_all: Vec<_> = target_fn.locals[..target_fn.param_count]
            .iter()
            .map(|local| match local {
                Local::Scalar(ty) => *ty,
                _ => Scalar::Address,
            })
            .collect();
        // Where to write the result comes first.
        let expected_args = if target_fn.result.is_none() && to.is_some() {
            expected_all.get(1..).unwrap_or(&[])
        } else {
            &expected_all
        };
        if expected_args != actual_args {
            let name = instance.display(self.db);
            return Err(format!(
                "`{name}` takes {expected_args:?}, not {actual_args:?}"
            ));
        }
        self.receive(to, target_fn.result)
    }

    /// Checks where a call leaves its result, whose type is known if it is a
    /// scalar that dialect code returns.
    fn receive(&mut self, to: Option<&Place>, result: Option<Scalar>) -> CheckResult {
        match (to, result) {
            (None, _) => Ok(()),
            (Some(to), Some(result)) => self.write(to, result),
            (Some(to), None) => match self.local(to.local)? {
                Local::Scalar(ty) => self.write(to, ty),
                _ => self.place(to, 0),
            },
        }
    }
}

/// Returns `e`'s constant unsigned value if it is a non-negative integer literal.
fn const_u64(e: &Expr) -> Option<u64> {
    match &*e.kind {
        ExprKind::Int(value) => u64::try_from(*value).ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Compiler;
    use crate::mir::Index;
    use crate::types::{Float, Int};

    const I32: Scalar = Scalar::Int(Int::I32);

    fn int(value: i128) -> Expr {
        Expr::int(I32, value)
    }

    fn load(ty: Scalar, place: Place) -> Expr {
        Expr::load(ty, place)
    }

    fn set(local: u32, value: Expr) -> Stmt<'static> {
        Stmt::Assign(Place::local(local), value)
    }

    fn when(test: Expr, then: Vec<Stmt<'static>>) -> Stmt<'static> {
        let orelse = Vec::new();
        Stmt::If { test, then, orelse }
    }

    fn give(value: Expr) -> Stmt<'static> {
        Stmt::Return(Some(value))
    }

    // Locals of `run`. The first two are parameters.
    const LENT: u32 = 0;
    const TEST: u32 = 1;
    const N: u32 = 2;
    const BYTES: u32 = 3;
    const FLAG: u32 = 4;
    const POINTER: u32 = 5;
    const LEN: u32 = 6;
    const LAST: u32 = 7;

    fn run(body: Vec<Stmt<'_>>) -> CheckResult {
        let compiler = Compiler::default();
        let locals = vec![
            Local::Pointer,
            Local::Scalar(Scalar::Bool),
            Local::Scalar(I32),
            Local::Memory { size: 16, align: 8 },
            Local::Scalar(Scalar::Bool),
            Local::Pointer,
            Local::Scalar(I32),
            Local::Pointer,
        ];
        let function = Function {
            locals,
            param_count: 2,
            borrows: vec![Borrow::Shared(8), Borrow::None],
            result: Some(I32),
            body,
        };
        check(&compiler.db, &function)
    }

    fn test() -> Expr {
        load(Scalar::Bool, Place::local(TEST))
    }

    fn flag() -> Expr {
        load(Scalar::Bool, Place::local(FLAG))
    }

    fn n() -> Expr {
        load(I32, Place::local(N))
    }

    fn at(local: u32, index: Expr, len: Option<Expr>) -> Place {
        let mut place = Place::local(local);
        let stride = 4;
        place.indices.push(Index { index, stride, len });
        place
    }

    fn point(to: u32) -> Stmt<'static> {
        let address = Expr::address(Place::local(BYTES));
        Stmt::Point { to, address }
    }

    fn view(view: u32) -> Stmt<'static> {
        Stmt::Note(Note::View { view, stride: 4 })
    }

    fn copy(from: u32) -> Stmt<'static> {
        Stmt::Copy {
            to: Place::local(BYTES),
            from: Place::local(BYTES).offset_by(from),
            size: 8,
        }
    }

    fn call(to: Option<u32>, args: Vec<Arg>) -> Stmt<'static> {
        Stmt::Call {
            to: to.map(Place::local),
            callee: Callee::Record,
            args,
        }
    }

    fn optional(tag: u32) -> Arg {
        let place = Place::local(BYTES);
        Arg::Optional { place, tag }
    }

    fn both(ty: Scalar, a: Expr, b: Expr) -> Expr {
        Expr::new(ty, ExprKind::Binary(Op::And, a, b))
    }

    #[test]
    fn parameters_are_locals_with_a_borrow_each() {
        let compiler = Compiler::default();
        let mut function = Function {
            locals: vec![Local::Scalar(I32)],
            param_count: 1,
            borrows: vec![Borrow::None],
            result: None,
            body: Vec::new(),
        };
        assert_eq!(check(&compiler.db, &function), Ok(()));
        function.borrows.push(Borrow::None);
        assert!(check(&compiler.db, &function).is_err());
        function.param_count = 2;
        assert!(check(&compiler.db, &function).is_err());
    }

    #[test]
    fn sound_bodies_pass() {
        let bodies = [
            vec![set(N, int(1)), give(n())],
            // Set on both paths, or one of them does not get here.
            vec![when(test(), vec![give(int(0))]), set(N, int(1)), give(n())],
            // A loop that only ends once it is set.
            vec![
                Stmt::Loop(vec![set(N, int(1)), when(test(), vec![Stmt::Break])]),
                give(n()),
            ],
            // A `case` with a guard.
            vec![
                set(FLAG, test()),
                when(flag(), vec![set(N, int(1)), set(FLAG, test())]),
                when(flag(), vec![give(n())]),
                give(int(0)),
            ],
            vec![give(load(I32, at(LENT, int(1), Some(int(2)))))],
            // What a flag implies outlives an `if` that is not about it.
            vec![
                set(FLAG, test()),
                when(flag(), vec![set(N, int(1))]),
                when(test(), Vec::new()),
                when(flag(), vec![give(n())]),
                give(int(0)),
            ],
            // Side by side, and onto itself.
            vec![copy(8), copy(0), give(int(0))],
            vec![
                point(POINTER),
                set(LEN, int(1)),
                view(POINTER),
                give(int(0)),
            ],
            vec![call(Some(N), vec![optional(15)]), give(n())],
            vec![set(FLAG, both(Scalar::Bool, test(), test())), give(int(0))],
            // Nothing goes on after this traps.
            vec![give(load(I32, at(LENT, int(9), Some(int(2)))))],
        ];
        for body in bodies {
            assert_eq!(run(body.clone()), Ok(()), "{body:?}");
        }
    }

    #[test]
    fn broken_bodies_do_not() {
        let mut far = Place::local(LENT);
        far.offset = 5;
        let bodies = [
            // Not set, or not on every path.
            (vec![give(n())], "read before"),
            (
                vec![when(test(), vec![set(N, int(1))]), give(n())],
                "read before",
            ),
            (
                vec![
                    Stmt::Loop(vec![when(test(), vec![Stmt::Break]), set(N, int(1))]),
                    give(n()),
                ],
                "read before",
            ),
            // A flag that something else also sets implies nothing.
            (
                vec![
                    set(FLAG, test()),
                    when(flag(), vec![set(N, int(1))]),
                    set(FLAG, test()),
                    when(flag(), vec![give(n())]),
                    give(int(0)),
                ],
                "read before",
            ),
            (vec![give(load(I32, Place::local(POINTER)))], "read before"),
            // Types.
            (vec![set(N, test()), give(int(0))], "not Bool"),
            (vec![give(test())], "expected Int"),
            (vec![give(int(1 << 40))], "cannot be"),
            (
                vec![when(int(1), Vec::new()), give(int(0))],
                "expected Bool",
            ),
            (
                vec![Stmt::Point {
                    to: POINTER,
                    address: Expr::int(Scalar::Address, 5),
                }],
                "cannot be",
            ),
            (vec![set(FLAG, Expr::int(Scalar::Bool, 0))], "cannot be"),
            (
                vec![set(FLAG, Expr::convert(Scalar::Bool, int(1)))],
                "cannot be",
            ),
            (
                vec![{
                    let ty = Scalar::Float(Float::F64);
                    let one = Expr::float(ty, 1.0);
                    set(N, both(ty, one.clone(), one))
                }],
                "cannot be",
            ),
            // Places.
            (vec![give(load(I32, far.clone()))], "4 bytes at 5"),
            (
                vec![give(load(I32, at(LENT, int(2), None)))],
                "4 bytes at 8",
            ),
            (
                vec![set(N, int(1)), give(load(I32, at(LENT, n(), Some(int(3)))))],
                "4 bytes at 8",
            ),
            (
                vec![give(load(I32, at(LENT, int(5), Some(int(9)))))],
                "4 bytes at 20",
            ),
            (
                vec![
                    set(N, int(1)),
                    give(load(I32, Place::local(N).offset_by(4))),
                ],
                "part of scalar",
            ),
            (vec![copy(4), give(int(0))], "overlaps"),
            (
                vec![call(None, vec![optional(16)]), give(int(0))],
                "17 bytes",
            ),
            (
                vec![point(POINTER), view(POINTER), give(int(0))],
                "read before",
            ),
            (vec![point(LAST), view(LAST), give(int(0))], "no local"),
            (vec![give(load(I32, Place::local(99)))], "no local"),
            // Control.
            (vec![Stmt::Break], "in no loop"),
            (vec![Stmt::Continue], "in no loop"),
            (vec![when(test(), vec![give(int(0))])], "returns nothing"),
            (vec![Stmt::Return(None)], "it returns None"),
        ];
        for (body, want) in bodies {
            let found = run(body.clone()).expect_err("a fault");
            assert!(found.contains(want), "{found}, for {body:?}");
        }
    }
}
