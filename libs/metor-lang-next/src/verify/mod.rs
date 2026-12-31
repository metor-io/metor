//! Runs MIR directly, to find mistakes in a backend by comparing the two.
//!
//! It is written to be obviously right rather than fast. Integers are worked
//! out exactly and then wrapped. Its memory panics if a program uses a value
//! that is not there, or in a way that the borrow checker should refuse. It runs
//! each call with and without [`inline`](crate::inline), which has to be the same.

mod memory;

use std::cmp::Ordering;

use salsa::Database;

use self::memory::{Access, Memory, Pointer};
use crate::Compiler;
use crate::check::floor_div;
use crate::compiler::deep;
use crate::host::{Role, Runs, defaults_type};
use crate::inline::{inline, inlined};
use crate::lower::{lower, lower_defaults, scalar_of};
use crate::mir::{
    Borrow, CompareOp, Expr, ExprKind, Function, Home, LocalId, Op, Place, Scalar, Stmt,
};
use crate::types::{ADDRESS, Float, Instance, Int, Mode, Ty, signature, size};

/// How many calls can be inside one another.
const MAX_CALLS: u32 = 200;

/// Why a call did not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It divided by zero, or used an index past the end.
    Trap,
    /// It took more steps, or more calls inside one another, than allowed.
    Limit,
}

/// What a host passes for a parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    /// The bits of a scalar.
    Scalar(u64),
    /// Null.
    None,
    /// The address of a value with these bytes.
    Value(Vec<u8>),
    /// The address of a slice, which views this many elements with these bytes.
    Slice(Vec<u8>, u32),
}

/// Calls the extern of this name as a host would, and returns the bits of its result
/// if that is a scalar. An [`Arg::Value`] is a copy, which it can change. The first is
/// where any other result goes.
pub type Provide<'a> = &'a dyn Fn(&str, &mut [Arg]) -> Option<u64>;

/// What a call leaves.
#[derive(Clone, Debug, PartialEq)]
pub struct Returned {
    /// The bits of a result that is a scalar.
    pub scalar: Option<u64>,
    /// The bytes of any other, or nothing where they are not set.
    pub value: Vec<Option<u8>>,
    /// The bytes of each [`Arg::Value`], in order.
    pub args: Vec<Vec<Option<u8>>>,
}

/// Calls the export `name`, with the bits of each argument, for up to `steps`
/// statements. Returns the bits of its result.
///
/// # Errors
///
/// Says why it stopped.
///
/// # Panics
///
/// If `compiler` finds an error, there is no such export, it takes another number
/// of arguments, or putting functions in place changes what it does.
pub fn call(
    compiler: &Compiler,
    name: &str,
    args: &[u64],
    steps: u32,
) -> Result<Option<u64>, Stop> {
    let args: Vec<_> = args.iter().map(|bits| Arg::Scalar(*bits)).collect();
    Ok(call_with(compiler, name, &args, steps)?.scalar)
}

/// Calls the export `name` as [`call`] does, but with any arguments.
///
/// # Errors
///
/// Says why it stopped.
///
/// # Panics
///
/// As [`call`] does, or if an argument is not what the function takes, or if it calls
/// an extern.
pub fn call_with(
    compiler: &Compiler,
    name: &str,
    args: &[Arg],
    steps: u32,
) -> Result<Returned, Stop> {
    let provide: Provide<'_> = &|name, _| panic!("nothing provides `{name}`");
    call_provided(compiler, name, args, steps, provide)
}

/// Calls the export `name` as [`call_with`] does, with a host that provides externs.
/// Each has to do the same whenever it is called.
///
/// # Errors
///
/// Says why it stopped.
///
/// # Panics
///
/// As [`call_with`] does, but for the externs.
pub fn call_provided(
    compiler: &Compiler,
    name: &str,
    args: &[Arg],
    steps: u32,
    provide: Provide<'_>,
) -> Result<Returned, Stop> {
    let result = call_once(compiler, name, args, steps, provide, false);
    let again = call_once(compiler, name, args, steps, provide, true);
    // Each takes another number of steps.
    if result != Err(Stop::Limit) && again != Err(Stop::Limit) {
        assert_eq!(
            result, again,
            "`{name}` differs once functions are put in place"
        );
    }
    result
}

fn call_once(
    compiler: &Compiler,
    name: &str,
    args: &[Arg],
    steps: u32,
    provide: Provide<'_>,
    inlines: bool,
) -> Result<Returned, Stop> {
    let db = compiler.db();
    let exported = compiler.exported().expect("nothing is wrong");
    let entry = exported.into_iter().find(|entry| entry.name == name);
    let entry = entry.expect("it is exported");
    // How large a result in memory is, and which arguments are only read.
    let (function, out, only_read) = match entry.runs {
        Runs::Defaults(def) => {
            let ty = defaults_type(db, def).expect("it is exported");
            (lower_defaults(db, def), Some(size(db, ty)), Vec::new())
        }
        Runs::Body(instance) => {
            let sig = signature(db, instance.def(db));
            let first = sig
                .params
                .first()
                .filter(|_| entry.role == Role::Constructor);
            let returns = first.map_or(sig.returns, |first| first.ty);
            let out = (returns != Ty::None && !returns.is_scalar()).then(|| size(db, returns));
            let params = sig.params.iter().skip(usize::from(first.is_some()));
            let only_read = params.map(|param| param.mode != Mode::Change).collect();
            (lower(db, instance), out, only_read)
        }
    };
    let mut function = function.as_ref().expect("nothing is wrong");
    let in_place = inline(db, function);
    if inlines {
        function = &in_place;
    }
    let mut machine = Machine {
        db,
        provide,
        inlines,
        steps,
        calls: 0,
        memory: Memory::default(),
        addresses: Vec::new(),
    };
    let out = out.map(|size| (machine.memory.add(size.size), size.size));
    let mut passed: Vec<_> = out
        .iter()
        .map(|(at, _)| Value::Address(Some(*at)))
        .collect();
    let mut kept = Vec::new();
    for (arg, only_read) in args.iter().zip(only_read) {
        let value = match arg {
            Arg::Scalar(bits) => match function.locals[passed.len()].home {
                Home::Register(ty) => Value::from_bits(ty, *bits),
                _ => panic!("this is no scalar"),
            },
            Arg::None => Value::Address(None),
            Arg::Value(bytes) => {
                let at = machine.pass(bytes, Access::Change);
                kept.push((at, bytes.len() as u32));
                let access = if only_read {
                    Access::Read
                } else {
                    Access::Change
                };
                let lent = machine.memory.borrow(at, bytes.len() as u32, access);
                Value::Address(Some(lent))
            }
            Arg::Slice(bytes, len) => {
                let elements = machine.pass(bytes, Access::Read);
                machine.addresses.push(elements);
                let mut view = (machine.addresses.len() as u64 - 1).to_le_bytes().to_vec();
                view.extend(u64::from(*len).to_le_bytes());
                Value::Address(Some(machine.pass(&view, Access::Read)))
            }
        };
        passed.push(value);
    }
    let scalar = deep(|| machine.run(function, passed))?.map(Value::bits);
    let mut read = |(at, size)| machine.memory.read(at, size);
    Ok(Returned {
        scalar,
        value: out.map(&mut read).unwrap_or_default(),
        args: kept.into_iter().map(read).collect(),
    })
}

/// Each integer is one that its type has, and each float is one that its type
/// has.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    Int(i128),
    F32(f32),
    F64(f64),
    Bool(bool),
    /// It points to nothing if it is `None`.
    Address(Option<Pointer>),
}

impl Value {
    fn from_bits(ty: Scalar, bits: u64) -> Value {
        match ty {
            Scalar::Int(_) => wrap(ty, bits.into()),
            Scalar::Float(Float::F32) => Value::F32(f32::from_bits(bits as u32)),
            Scalar::Float(Float::F64) => Value::F64(f64::from_bits(bits)),
            Scalar::Bool => Value::Bool(bits != 0),
            Scalar::Address => panic!("a host cannot pass this"),
        }
    }

    /// The bits of it. Those of an integer are extended to 64.
    fn bits(self) -> u64 {
        match self {
            Value::Int(value) => value as u64,
            Value::F32(value) => value.to_bits().into(),
            Value::F64(value) => value.to_bits(),
            Value::Bool(value) => value.into(),
            Value::Address(_) => panic!("only memory knows where this is"),
        }
    }

    fn is_a(self, ty: Scalar) -> bool {
        match (self, ty) {
            (Value::Int(value), Scalar::Int(int)) => int.contains(value),
            (Value::F32(_), Scalar::Float(Float::F32))
            | (Value::F64(_), Scalar::Float(Float::F64))
            | (Value::Bool(_), Scalar::Bool)
            | (Value::Address(_), Scalar::Address) => true,
            _ => false,
        }
    }
}

/// Keeps the bits of `value` that the integer type `ty` has room for.
fn wrap(ty: Scalar, value: i128) -> Value {
    let Scalar::Int(int) = ty else {
        panic!("a `{ty:?}` is no integer");
    };
    Value::Int((value - int.min()).rem_euclid(1 << int.bits()) + int.min())
}

/// What to do after a statement.
enum Next {
    Go,
    Break(u32),
    Continue(u32),
    Return(Option<Value>),
}

struct Machine<'a, 'db> {
    db: &'db dyn Database,
    provide: Provide<'a>,
    /// Whether it runs what the backends compile.
    inlines: bool,
    /// How many are left.
    steps: u32,
    calls: u32,
    memory: Memory,
    /// The addresses that were put in memory, where each is its place in this.
    addresses: Vec<Pointer>,
}

/// A function that is running.
struct Frame<'a, 'db> {
    function: &'a Function<'db>,
    /// What each register holds, and the address of each local that is in
    /// memory. Reading one that holds nothing panics.
    locals: Vec<Option<Value>>,
    /// The values in memory that end with the call.
    own: Vec<Pointer>,
}

impl<'db> Machine<'_, 'db> {
    /// Puts what the host has in memory.
    fn pass(&mut self, bytes: &[u8], access: Access) -> Pointer {
        let size = bytes.len() as u32;
        let at = self.memory.add(size);
        let bytes: Vec<_> = bytes.iter().copied().map(Some).collect();
        self.memory.write(at, &bytes);
        self.memory.borrow(at, size, access)
    }

    fn call(&mut self, callee: Instance<'db>, args: Vec<Value>) -> Result<Option<Value>, Stop> {
        if let Some(name) = callee.external(self.db) {
            return Ok(self.call_extern(&name, callee, &args));
        }
        let function = match self.inlines {
            true => inlined(self.db, callee),
            false => lower(self.db, callee),
        };
        let function = function.as_ref().expect("nothing is wrong");
        self.run(function, args)
    }

    /// Calls what the host provides, with copies of all that it can read.
    fn call_extern(&mut self, name: &str, callee: Instance<'db>, args: &[Value]) -> Option<Value> {
        let (db, types) = (self.db, callee.types(self.db));
        let sig = signature(db, callee.def(db));
        let returns = sig.returns.replace(db, types);
        let has_out = returns != Ty::None && !returns.is_scalar();
        let params = sig.params.iter().map(|param| {
            let ty = param.ty.replace(db, types);
            (ty, param.mode == Mode::Change)
        });
        let constants = callee
            .constants(db)
            .map(|constant| (constant.ty(db), false));
        let out = has_out.then_some((returns, true));
        let all: Vec<_> = out.into_iter().chain(params).chain(constants).collect();
        assert_eq!(all.len(), args.len());
        let passed = args.iter().zip(&all).enumerate();
        let mut passed: Vec<_> = passed
            .map(|(i, (value, (ty, _)))| match (*value, *ty) {
                (Value::Address(None), _) => Arg::None,
                (Value::Address(Some(at)), Ty::Slice(of)) => {
                    let view = self.memory.read(at, ADDRESS.size + 4);
                    let (address, len) = view.split_at(ADDRESS.size as usize);
                    let address = from_bytes(Scalar::Int(Int::U64), address).bits();
                    let len = from_bytes(Scalar::Int(Int::U32), len).bits() as u32;
                    let elements = self.addresses[address as usize];
                    let size = size(db, of.of(db)).size * len;
                    Arg::Slice(self.known(elements, size), len)
                }
                // Nothing is there yet.
                (Value::Address(Some(_)), ty) if has_out && i == 0 => {
                    Arg::Value(vec![0; size(db, ty).size as usize])
                }
                (Value::Address(Some(at)), ty) => {
                    // A `ref[T] | None` points to the `T`.
                    let is_nullable = sig.params.get(i - usize::from(has_out));
                    let is_nullable = is_nullable.is_some_and(|param| param.mode == Mode::Read);
                    let ty = if is_nullable { ty.payload(db) } else { ty };
                    Arg::Value(self.known(at, size(db, ty).size))
                }
                (value, _) => Arg::Scalar(value.bits()),
            })
            .collect();
        let bits = (self.provide)(name, &mut passed);
        for ((value, (_, can_change)), passed) in args.iter().zip(&all).zip(passed) {
            if let (Value::Address(Some(at)), true, Arg::Value(bytes)) = (value, can_change, passed)
            {
                let bytes: Vec<_> = bytes.into_iter().map(Some).collect();
                self.memory.write(*at, &bytes);
            }
        }
        returns.is_scalar().then(|| {
            let bits = bits.expect("it returns a scalar");
            Value::from_bits(scalar_of(db, returns), bits)
        })
    }

    /// The bytes that are at `at`, with 0 for each that is not set.
    fn known(&mut self, at: Pointer, size: u32) -> Vec<u8> {
        let bytes = self.memory.read(at, size).into_iter();
        bytes.map(|byte| byte.unwrap_or(0)).collect()
    }

    fn run(&mut self, function: &Function<'db>, args: Vec<Value>) -> Result<Option<Value>, Stop> {
        if self.calls == MAX_CALLS {
            return Err(Stop::Limit);
        }
        assert_eq!(args.len(), function.params);
        let mut frame = Frame {
            function,
            locals: vec![None; function.locals.len()],
            own: Vec::new(),
        };
        for (i, arg) in args.into_iter().enumerate() {
            frame.set(i, arg);
        }
        for (i, local) in function.locals.iter().enumerate() {
            if let Home::Memory(size) = local.home {
                let at = self.memory.add(size.size);
                frame.own.push(at);
                frame.locals[i] = Some(Value::Address(Some(at)));
            }
        }
        self.calls += 1;
        let next = self.block(&mut frame, &function.body)?;
        self.calls -= 1;
        for at in frame.own {
            self.memory.remove(at);
        }
        let result = match next {
            Next::Go => None,
            Next::Return(result) => result,
            Next::Break(_) | Next::Continue(_) => panic!("this is not in a loop"),
        };
        match (result, function.result) {
            (None, None) => {}
            (Some(value), Some(ty)) if value.is_a(ty) => {}
            (value, ty) => panic!("expected {ty:?}, but this returned {value:?}"),
        }
        Ok(result)
    }

    fn block(&mut self, frame: &mut Frame<'_, 'db>, stmts: &[Stmt<'db>]) -> Result<Next, Stop> {
        for stmt in stmts {
            self.steps = self.steps.checked_sub(1).ok_or(Stop::Limit)?;
            let next = match stmt {
                Stmt::Set(to, value, _) => {
                    let ty = value.ty;
                    let mut value = self.eval(frame, value)?;
                    if let Value::Address(Some(at)) = value {
                        value = Value::Int(self.addresses.len() as i128);
                        self.addresses.push(at);
                    }
                    match frame.function.locals[to.local].home {
                        Home::Register(_) => frame.set(to.local, value),
                        _ => self.memory.write(frame.place(to), &to_bytes(ty, value)),
                    }
                    Next::Go
                }
                Stmt::New(place, size, _) => {
                    self.memory.forget(frame.place(place), *size);
                    Next::Go
                }
                Stmt::Copy {
                    to,
                    from,
                    size,
                    count,
                    takes,
                    ..
                } => {
                    let from = frame.place(from);
                    let size = size * count.map_or(1, |count| frame.index(count));
                    let bytes = self.memory.read(from, size);
                    if *takes {
                        self.memory.forget(from, size);
                    }
                    self.memory.write(frame.place(to), &bytes);
                    Next::Go
                }
                Stmt::Borrow {
                    to,
                    place,
                    size,
                    how,
                    ..
                } => {
                    let from = frame.place(place);
                    let at = match how {
                        Borrow::Read => self.memory.borrow(from, *size, Access::Read),
                        Borrow::Change => self.memory.borrow(from, *size, Access::Change),
                        // It is no longer where it was, though it is in WASM.
                        Borrow::Take(_) => {
                            let value = self.memory.read(from, *size);
                            self.memory.forget(from, *size);
                            let at = self.memory.add(*size);
                            self.memory.write(at, &value);
                            frame.own.push(at);
                            at
                        }
                    };
                    frame.set(*to, Value::Address(Some(at)));
                    Next::Go
                }
                Stmt::Open(to, from, _) => {
                    let bytes = self.memory.read(frame.place(from), ADDRESS.size);
                    let Value::Int(at) = from_bytes(Scalar::Int(Int::U64), &bytes) else {
                        unreachable!("it is read as an integer");
                    };
                    let at = self.addresses[at as usize];
                    frame.set(*to, Value::Address(Some(at)));
                    Next::Go
                }
                Stmt::Check(test) => match self.test(frame, test)? {
                    true => Next::Go,
                    false => return Err(Stop::Trap),
                },
                Stmt::Null(to) => {
                    frame.set(*to, Value::Address(None));
                    Next::Go
                }
                Stmt::Call {
                    to, callee, args, ..
                } => {
                    let args = args.iter().map(|arg| self.eval(frame, arg));
                    let args = args.collect::<Result<_, _>>()?;
                    match (to, self.call(*callee, args)?) {
                        (None, None) => {}
                        (Some(to), Some(value)) => frame.set(*to, value),
                        (to, value) => panic!("{value:?} does not go in {to:?}"),
                    }
                    Next::Go
                }
                Stmt::If {
                    test,
                    then,
                    or_else,
                } => {
                    let taken = match self.test(frame, test)? {
                        true => then,
                        false => or_else,
                    };
                    self.block(frame, taken)?
                }
                Stmt::Loop(body) => loop {
                    // An empty one also has to end.
                    self.steps = self.steps.checked_sub(1).ok_or(Stop::Limit)?;
                    match self.block(frame, body)? {
                        Next::Go | Next::Continue(0) => {}
                        Next::Break(0) => break Next::Go,
                        Next::Break(out) => break Next::Break(out - 1),
                        Next::Continue(out) => break Next::Continue(out - 1),
                        Next::Return(value) => break Next::Return(value),
                    }
                },
                Stmt::Break(out) => Next::Break(*out),
                Stmt::Continue(out) => Next::Continue(*out),
                Stmt::Return(None, _) => Next::Return(None),
                Stmt::Return(Some(value), _) => Next::Return(Some(self.eval(frame, value)?)),
            };
            if !matches!(next, Next::Go) {
                return Ok(next);
            }
        }
        Ok(Next::Go)
    }

    fn test(&mut self, frame: &Frame<'_, 'db>, test: &Expr<'db>) -> Result<bool, Stop> {
        match self.eval(frame, test)? {
            Value::Bool(value) => Ok(value),
            other => panic!("{other:?} is not a test"),
        }
    }

    fn eval(&mut self, frame: &Frame<'_, 'db>, e: &Expr<'db>) -> Result<Value, Stop> {
        let value = match &e.kind {
            ExprKind::Int(value) => Value::Int(*value),
            ExprKind::Float(value) => match e.ty {
                Scalar::Float(Float::F32) => Value::F32(value.0 as f32),
                _ => Value::F64(value.0),
            },
            ExprKind::Bool(value) => Value::Bool(*value),
            ExprKind::Bytes(bytes) => {
                let at = self.memory.add(bytes.len() as u32);
                let values: Vec<_> = bytes.iter().copied().map(Some).collect();
                self.memory.write(at, &values);
                let lent = self.memory.borrow(at, bytes.len() as u32, Access::Read);
                Value::Address(Some(lent))
            }
            ExprKind::Load(place, _) => match frame.function.locals[place.local].home {
                Home::Register(_) => frame.get(place.local),
                _ => {
                    let bytes = self.memory.read(frame.place(place), size_of(e.ty));
                    from_bytes(e.ty, &bytes)
                }
            },
            ExprKind::Pointer(place, _) => match frame.get(place.local) {
                Value::Address(None) => Value::Address(None),
                _ => Value::Address(Some(frame.place(place))),
            },
            ExprKind::NotNull(local) => Value::Bool(frame.get(*local) != Value::Address(None)),
            ExprKind::Neg(a) => match self.eval(frame, a)? {
                Value::F32(a) => Value::F32(-a),
                Value::F64(a) => Value::F64(-a),
                other => panic!("{other:?} has no `Neg`"),
            },
            ExprKind::Sqrt(a) => match self.eval(frame, a)? {
                Value::F32(a) => Value::F32(a.sqrt()),
                Value::F64(a) => Value::F64(a.sqrt()),
                other => panic!("{other:?} has no root"),
            },
            ExprKind::Not(a) => Value::Bool(!self.test(frame, a)?),
            ExprKind::Binary(op, sides) => {
                match (self.eval(frame, &sides[0])?, self.eval(frame, &sides[1])?) {
                    (Value::Int(a), Value::Int(b)) => wrap(e.ty, int_op(*op, a, b, e.ty)?),
                    (Value::F32(a), Value::F32(b)) => Value::F32(match op {
                        Op::Add => a + b,
                        Op::Sub => a - b,
                        Op::Mul => a * b,
                        Op::Div => a / b,
                        _ => panic!("floats have no {op:?}"),
                    }),
                    (Value::F64(a), Value::F64(b)) => Value::F64(match op {
                        Op::Add => a + b,
                        Op::Sub => a - b,
                        Op::Mul => a * b,
                        Op::Div => a / b,
                        _ => panic!("floats have no {op:?}"),
                    }),
                    (a, b) => panic!("{op:?} does not work on {a:?} and {b:?}"),
                }
            }
            ExprKind::Compare(op, sides) => {
                let [a, b] = &**sides;
                let order = match (self.eval(frame, a)?, self.eval(frame, b)?) {
                    (Value::Int(a), Value::Int(b)) => Some(a.cmp(&b)),
                    (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(&b)),
                    (Value::F32(a), Value::F32(b)) => a.partial_cmp(&b),
                    (Value::F64(a), Value::F64(b)) => a.partial_cmp(&b),
                    (a, b) => panic!("{a:?} does not compare with {b:?}"),
                };
                // Without an order, which is with a NaN, only `!=` holds.
                Value::Bool(match op {
                    CompareOp::Eq => order == Some(Ordering::Equal),
                    CompareOp::Ne => order != Some(Ordering::Equal),
                    CompareOp::Lt => order.is_some_and(Ordering::is_lt),
                    CompareOp::Le => order.is_some_and(Ordering::is_le),
                    CompareOp::Gt => order.is_some_and(Ordering::is_gt),
                    CompareOp::Ge => order.is_some_and(Ordering::is_ge),
                })
            }
            ExprKind::If(parts) => {
                let [test, a, b] = &**parts;
                let taken = if self.test(frame, test)? { a } else { b };
                self.eval(frame, taken)?
            }
            ExprKind::Convert(a) => convert(self.eval(frame, a)?, e.ty),
        };
        assert!(value.is_a(e.ty), "{value:?} is not a {:?}", e.ty);
        Ok(value)
    }
}

impl<'db> Frame<'_, 'db> {
    fn set(&mut self, to: LocalId, value: Value) {
        let ty = match self.function.locals[to].home {
            Home::Register(ty) => ty,
            Home::Pointer => Scalar::Address,
            Home::Memory(_) => panic!("this is in memory"),
        };
        assert!(value.is_a(ty), "{value:?} is not a {ty:?}");
        self.locals[to] = Some(value);
    }

    fn get(&self, local: LocalId) -> Value {
        self.locals[local].expect("it is set before it is read")
    }

    fn index(&self, local: LocalId) -> u32 {
        match self.get(local) {
            Value::Int(index) => index as u32,
            other => panic!("{other:?} is no index"),
        }
    }

    /// Where a place in memory is.
    fn place(&self, place: &Place<'db>) -> Pointer {
        match self.get(place.local) {
            Value::Address(Some(at)) => {
                let indices = place
                    .indices
                    .iter()
                    .map(|(index, size)| self.index(*index) * size);
                at.skip(place.offset + indices.sum::<u32>())
            }
            other => panic!("{other:?} points to nothing"),
        }
    }
}

fn size_of(ty: Scalar) -> u32 {
    match ty {
        Scalar::Int(int) => int.bits() / 8,
        Scalar::Float(Float::F32) => 4,
        Scalar::Float(Float::F64) => 8,
        Scalar::Bool => 1,
        Scalar::Address => ADDRESS.size,
    }
}

fn to_bytes(ty: Scalar, value: Value) -> Vec<Option<u8>> {
    let bytes = value.bits().to_le_bytes();
    let bytes = bytes[..size_of(ty) as usize].iter();
    bytes.copied().map(Some).collect()
}

fn from_bytes(ty: Scalar, bytes: &[Option<u8>]) -> Value {
    let mut all = [0; 8];
    for (to, byte) in all.iter_mut().zip(bytes) {
        *to = byte.expect("it is set before it is read");
    }
    let bits = u64::from_le_bytes(all);
    assert!(ty != Scalar::Bool || bits < 2, "{bits} is no `bool`");
    Value::from_bits(ty, bits)
}

/// The exact result, or the low 64 bits of it.
fn int_op(op: Op, a: i128, b: i128, ty: Scalar) -> Result<i128, Stop> {
    let bits = match ty {
        Scalar::Int(int) => i128::from(int.bits()),
        _ => panic!("a `{ty:?}` is no integer"),
    };
    Ok(match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a.wrapping_mul(b),
        Op::FloorDiv | Op::Mod if b == 0 => return Err(Stop::Trap),
        Op::FloorDiv => floor_div(a, b),
        Op::Mod => a - floor_div(a, b) * b,
        Op::And => a & b,
        Op::Or => a | b,
        Op::Xor => a ^ b,
        Op::Shl => a.wrapping_shl(b.rem_euclid(bits) as u32),
        Op::Shr => a >> b.rem_euclid(bits),
        Op::Div => panic!("integers have no `Div`"),
    })
}

fn convert(value: Value, to: Scalar) -> Value {
    let Scalar::Float(float) = to else {
        // Rust clamps a float to the limits, and makes NaN 0.
        let exact = match value {
            Value::Int(value) => return wrap(to, value),
            Value::Bool(value) => return wrap(to, value.into()),
            Value::F32(value) => value as i128,
            Value::F64(value) => value as i128,
            Value::Address(_) => panic!("a pointer does not convert"),
        };
        return match to {
            Scalar::Int(int) => Value::Int(exact.clamp(int.min(), int.max())),
            _ => panic!("nothing converts to a `{to:?}`"),
        };
    };
    match (value, float) {
        (Value::Int(value), Float::F32) => Value::F32(value as f32),
        (Value::Int(value), Float::F64) => Value::F64(value as f64),
        (Value::F64(value), Float::F32) => Value::F32(value as f32),
        (Value::F32(value), Float::F64) => Value::F64(value.into()),
        (Value::F32(_), Float::F32) | (Value::F64(_), Float::F64) => value,
        (Value::Bool(_) | Value::Address(_), _) => panic!("{value:?} does not convert to a float"),
    }
}
