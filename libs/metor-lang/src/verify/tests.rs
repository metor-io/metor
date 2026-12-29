//! Tests what MIR means, and both backends, on MIR that no source makes.

use wasmi::{Engine, Linker, MemoryType, Module, Store, Val};

use super::interpret::{Bodies, Interpreter, LOG_BYTES, Stop, Value};
use super::memory::Memory;
use super::semantics::{self, width};
use crate::Compiler;
use crate::compiler::Db;
use crate::db::{Def, Instance, Project, resolve};
use crate::llvm;
use crate::mir::{
    Arg, Borrow, Callee, Expr, ExprKind, Function, Index, Local, Op, Place, Scalar, Stmt,
};
use crate::native;
use crate::syntax::{CompareOp, Real};
use crate::types::{Float, Int};

/// What raw bodies can call.
const SOURCE: &str = "
from dataclasses import dataclass
from typing import Literal

@dataclass
class Pair:
    x: i32
    y: i32

def mix(a: i32, b: f64) -> i32:
    return a * 3 + i32(b)

def narrow(a: u8, b: i16, c: bool) -> i8:
    return i8(b) - i8(a) if c else i8(a)

def pair(a: i32) -> Pair:
    xs: FixedList[i32, Literal[4]] = FixedList()
    return Pair(a, xs[0] if a == 7 else a ^ 5)

def change(p: mut[Pair], q: i32) -> bool:
    p.x += q
    return p.x > p.y

def look(p: Pair | None) -> i32:
    if p is None:
        return -1
    return p.x - p.y
";

const INTS: [Int; 9] = [
    Int::I8,
    Int::I16,
    Int::I32,
    Int::I64,
    Int::U8,
    Int::U16,
    Int::U32,
    Int::U64,
    Int::Usize,
];
const FLOATS: [Float; 2] = [Float::F32, Float::F64];

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Random {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..50 {
            random.next();
        }
        random
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u32) -> u32 {
        ((self.next() >> 33) % u64::from(n)) as u32
    }

    fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u32) as usize].clone()
    }

    /// Bits that are often near a limit.
    fn bits(&mut self, bits: u32) -> u64 {
        let near = self.below(5) as u64;
        let value = match self.below(6) {
            0 => near,
            1 => near.wrapping_neg(),
            2 => (1 << (bits - 1)) + near,
            3 => (1_u64 << (bits - 1)).wrapping_sub(near),
            _ => self.next(),
        };
        value & (u64::MAX >> (64 - bits))
    }

    fn float(&mut self) -> f64 {
        let edges = [
            0.0,
            -0.0,
            1.0,
            -1.5,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1e300,
            -2_147_483_649.0,
            4_294_967_296.0,
            9.3e18,
        ];
        match self.below(3) {
            0 => self.of(&edges),
            1 => f64::from(self.below(2000)) / 8.0 - 100.0,
            _ => f64::from_bits(self.next()),
        }
    }

    fn scalar(&mut self, ty: Scalar) -> u64 {
        match ty {
            Scalar::Float(Float::F64) => self.float().to_bits(),
            Scalar::Float(Float::F32) => (self.float() as f32).to_bits().into(),
            ty => self.bits(width(ty)),
        }
    }
}

fn compiler() -> Compiler {
    let mut compiler = Compiler::default();
    compiler.set_file("test", SOURCE);
    assert_eq!(compiler.check(), []);
    compiler
}

fn def<'db>(db: &'db Db, name: &str) -> Def<'db> {
    let file = Project::get(db).files(db)[0];
    resolve(db, file, name.into()).expect("it is defined")
}

fn expr(ty: Scalar, kind: ExprKind) -> Expr {
    Expr {
        ty,
        kind: Box::new(kind),
    }
}

fn load(ty: Scalar, local: u32) -> Expr {
    expr(ty, ExprKind::Load(Place::local(local)))
}

/// A function of scalars that returns an expression of them.
fn rule<'db>(params: &[Scalar], result: Expr) -> Function<'db> {
    Function {
        locals: params.iter().map(|ty| Local::Scalar(*ty)).collect(),
        params: params.len(),
        borrows: vec![Borrow::None; params.len()],
        result: Some(result.ty),
        body: vec![Stmt::Return(Some(result))],
    }
}

/// Runs a body that needs no memory from outside.
fn run<'db>(db: &'db Db, body: &Function<'db>, args: &[u64]) -> Result<Option<u64>, Stop> {
    let mut memory = Memory::default();
    let manifest = crate::manifest::Manifest::default();
    let bodies = Bodies::new();
    let log = super::memory::Address::NULL;
    let mut interpreter = Interpreter::new(db, &mut memory, log, &manifest, &bodies);
    let args = body
        .locals
        .iter()
        .zip(args)
        .map(|(local, arg)| match local {
            Local::Scalar(ty) => Value::new(width(*ty), *arg),
            _ => unreachable!("a rule takes scalars"),
        });
    let args: Vec<_> = args.collect();
    let result = interpreter.run(body, def(db, "mix"), &args)?;
    Ok(result.map(|value| value.raw.at))
}

/// Every operation, with the types it takes.
fn rules() -> Vec<(Vec<Scalar>, Expr)> {
    rules_from(0)
}

/// The same, of the locals from `first` on.
fn rules_from(first: u32) -> Vec<(Vec<Scalar>, Expr)> {
    let load = |ty, local| load(ty, first + local);
    use CompareOp::{Eq, Ge, Gt, Le, Lt, Ne};
    let ints = [
        Op::Add,
        Op::Sub,
        Op::Mul,
        Op::FloorDiv,
        Op::Mod,
        Op::And,
        Op::Or,
        Op::Xor,
        Op::Shl,
        Op::Shr,
    ];
    let floats = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Min, Op::Max];
    let mut scalars: Vec<_> = INTS.map(Scalar::Int).to_vec();
    scalars.extend(FLOATS.map(Scalar::Float));
    let mut rules = Vec::new();
    for ty in scalars.iter().copied() {
        let (a, b) = (load(ty, 0), load(ty, 1));
        let is_float = matches!(ty, Scalar::Float(_));
        for op in if is_float { &floats[..] } else { &ints[..] } {
            let kind = ExprKind::Binary(*op, a.clone(), b.clone());
            rules.push((vec![ty, ty], expr(ty, kind)));
        }
        for op in [Eq, Ne, Lt, Le, Gt, Ge] {
            let kind = ExprKind::Compare(op, a.clone(), b.clone());
            rules.push((vec![ty, ty], expr(Scalar::Bool, kind)));
        }
        rules.push((vec![ty], expr(ty, ExprKind::Neg(a.clone()))));
        if is_float {
            rules.push((vec![ty], expr(ty, ExprKind::Sqrt(a.clone()))));
        }
        for to in scalars.iter().copied() {
            rules.push((vec![ty], expr(to, ExprKind::Convert(a.clone()))));
        }
        let from_bool = ExprKind::Convert(load(Scalar::Bool, 0));
        if !is_float {
            rules.push((vec![Scalar::Bool], expr(ty, from_bool)));
        }
        let pick = ExprKind::If(load(Scalar::Bool, 2), a, b);
        rules.push((vec![ty, ty, Scalar::Bool], expr(ty, pick)));
    }
    let (a, b) = (load(Scalar::Bool, 0), load(Scalar::Bool, 1));
    let bools = [
        ExprKind::And(a.clone(), b.clone()),
        ExprKind::Or(a.clone(), b.clone()),
        ExprKind::Not(a.clone()),
        ExprKind::Compare(Eq, a.clone(), b.clone()),
        ExprKind::Compare(Ne, a, b),
    ];
    let bools = bools.map(|kind| (vec![Scalar::Bool; 2], expr(Scalar::Bool, kind)));
    rules.extend(bools);
    rules
}

/// An integer's value, exactly.
fn exact(int: Int, bits: u64) -> i128 {
    let up = 128 - int.bits();
    let value = u128::from(bits) << up;
    if int.signed() {
        value.cast_signed() >> up
    } else {
        (value >> up).cast_signed()
    }
}

fn keep(int: Int, value: i128) -> u64 {
    value as u64 & (u64::MAX >> (64 - int.bits()))
}

/// What a rule does by arithmetic that cannot overflow, for the operations
/// that have any.
fn expected(result: &Expr, args: &[u64]) -> Option<Result<u64, i32>> {
    let value = |e: &Expr| match (&*e.kind, e.ty) {
        (ExprKind::Load(place), Scalar::Int(int)) => Some(exact(int, args[place.local as usize])),
        (ExprKind::Load(place), Scalar::Bool) => Some(args[place.local as usize].into()),
        _ => None,
    };
    let float = |e: &Expr| match (&*e.kind, e.ty) {
        (ExprKind::Load(place), Scalar::Float(Float::F64)) => {
            Some(f64::from_bits(args[place.local as usize]))
        }
        (ExprKind::Load(place), Scalar::Float(Float::F32)) => {
            Some(f32::from_bits(args[place.local as usize] as u32).into())
        }
        _ => None,
    };
    let truth = |x: bool| Some(Ok(u64::from(x)));
    match (&*result.kind, result.ty) {
        (ExprKind::Binary(op, a, b), Scalar::Int(int)) => {
            let (a, b) = (value(a)?, value(b)?);
            if matches!(op, Op::FloorDiv | Op::Mod) && b == 0 {
                return Some(Err(native::DIVIDED_BY_ZERO));
            }
            // Euclid's remainder is the floored one if the divisor is positive.
            let floor = |a: i128, b: i128| {
                let (a, b) = if b < 0 { (-a, -b) } else { (a, b) };
                a.div_euclid(b)
            };
            let value = match op {
                Op::Add => a + b,
                Op::Sub => a - b,
                Op::Mul => a.wrapping_mul(b),
                Op::FloorDiv => floor(a, b),
                Op::Mod => a - b * floor(a, b),
                Op::And => a & b,
                Op::Or => a | b,
                Op::Xor => a ^ b,
                Op::Shl => a << b.rem_euclid(int.bits().into()),
                Op::Shr => a >> b.rem_euclid(int.bits().into()),
                _ => return None,
            };
            Some(Ok(keep(int, value)))
        }
        (ExprKind::Neg(a), Scalar::Int(int)) => Some(Ok(keep(int, -value(a)?))),
        (ExprKind::Compare(op, a, b), _) => {
            let order = match (value(a), value(b)) {
                (Some(a), Some(b)) => Some(a.cmp(&b)),
                _ => float(a)?.partial_cmp(&float(b)?),
            };
            truth(match op {
                CompareOp::Eq => order.is_some_and(|o| o.is_eq()),
                CompareOp::Ne => order.is_none_or(|o| o.is_ne()),
                CompareOp::Lt => order.is_some_and(|o| o.is_lt()),
                CompareOp::Le => order.is_some_and(|o| o.is_le()),
                CompareOp::Gt => order.is_some_and(|o| o.is_gt()),
                CompareOp::Ge => order.is_some_and(|o| o.is_ge()),
            })
        }
        (ExprKind::Convert(a), Scalar::Int(int)) => {
            if let Some(a) = value(a) {
                return Some(Ok(keep(int, a)));
            }
            // Clamped by hand, where `i128` holds every limit.
            let a = float(a)? as i128;
            let (least, most) = if int.signed() {
                (-(1 << (int.bits() - 1)), (1 << (int.bits() - 1)) - 1)
            } else {
                (0, (1 << int.bits()) - 1)
            };
            Some(Ok(keep(int, a.clamp(least, most))))
        }
        (ExprKind::Convert(a), Scalar::Float(to)) => {
            let bits = match (value(a), to) {
                (Some(a), Float::F64) => (a as f64).to_bits(),
                (Some(a), Float::F32) => (a as f32).to_bits().into(),
                _ => return None,
            };
            Some(Ok(bits))
        }
        (ExprKind::If(..), _) => Some(Ok(args[if args[2] == 1 { 0 } else { 1 }])),
        (ExprKind::And(..), _) => truth(args[0] & args[1] == 1),
        (ExprKind::Or(..), _) => truth(args[0] | args[1] == 1),
        (ExprKind::Not(_), _) => truth(args[0] == 0),
        _ => None,
    }
}

/// The definition of MIR agrees with exact arithmetic: for every pair of 8-bit
/// values, and near the limits of all others.
#[test]
fn rules_are_right() {
    let compiler = compiler();
    let mut random = Random::new(1);
    let mut checked = 0;
    for (params, result) in rules() {
        let body = rule(&params, result.clone());
        let mut check = |args: &[u64]| {
            let Some(expected) = expected(&result, args) else {
                return;
            };
            checked += 1;
            let found = match run(&compiler.db, &body, args) {
                Ok(value) => Ok(value.expect("a rule returns something")),
                Err(Stop::Trap(status)) => Err(status),
                Err(other) => panic!("{other:?}"),
            };
            assert_eq!(found, expected, "{result:?} of {args:x?}");
        };
        if params.iter().all(|ty| width(*ty) <= 8) && params.len() == 2 {
            for (a, b) in (0..=255).flat_map(|a| (0..=255).map(move |b| (a, b))) {
                if a >> width(params[0]) == 0 && b >> width(params[1]) == 0 {
                    check(&[a, b]);
                }
            }
        }
        for _ in 0..200 {
            let args: Vec<_> = params.iter().map(|ty| random.scalar(*ty)).collect();
            check(&args);
        }
    }
    assert!(checked > 1_000_000, "only {checked}");
}

/// Each operation does the same everywhere, near the limits of its types.
#[test]
fn rules_agree() {
    let first = PARAMS.len() as u32;
    let rules = rules_from(first);
    assert!(rules.len() > 250, "only {}", rules.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let check = |db: &Db, seed: u64, (params, result): &(Vec<Scalar>, Expr)| {
        let bytes_at = |offset| Place::local(first - 1).at(offset);
        let mut locals = PARAMS.to_vec();
        locals.extend(params.iter().map(|ty| Local::Scalar(*ty)));
        let mut body = Vec::new();
        for (i, ty) in (0..).zip(params) {
            let value = expr(*ty, ExprKind::Load(bytes_at(8 * i)));
            body.push(Stmt::Assign(Place::local(first + i), value));
        }
        body.push(Stmt::Assign(bytes_at(RESULT), result.clone()));
        let done = expr(Scalar::Int(Int::I64), ExprKind::Int(0));
        body.push(Stmt::Return(Some(done)));
        let mut borrows = vec![Borrow::None; PARAMS.len() - 1];
        borrows.push(Borrow::Exclusive(SIZE));
        let body = Function {
            locals,
            params: PARAMS.len(),
            borrows,
            result: Some(Scalar::Int(Int::I64)),
            body,
        };
        let mut everywhere = Everywhere::new(db, &body);
        let mut random = Random::new(seed + 1);
        for _ in 0..100 {
            let mut bytes = [0; SIZE as usize];
            for (at, ty) in bytes.as_chunks_mut().0.iter_mut().zip(params) {
                *at = random.scalar(*ty).to_le_bytes();
            }
            let ours = interpreted(db, &body, def(db, "mix"), [0; 4], bytes);
            let mut ours = ours.unwrap_or_else(|why| panic!("{result:?}: {why}"));
            one_nan(result.ty, &mut ours);
            for (place, mut theirs) in everywhere.run([0; 4], bytes) {
                one_nan(result.ty, &mut theirs);
                let what = format!("{result:?} of {bytes:x?}: {place}");
                assert_eq!(theirs, seen_in(place, &ours), "{what}");
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let compiler = compiler();
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(rule) = rules.get(i) else { break };
                    check(&compiler.db, i as u64, rule);
                }
            });
        }
    });
}

/// Where [`rules_agree`] puts what an operation gives.
const RESULT: u32 = 32;

/// Which NaN a result is may differ, so this makes them one.
fn one_nan(ty: Scalar, (_, bytes): &mut Outcome) {
    let at = RESULT as usize;
    match ty {
        Scalar::Float(Float::F64) => {
            let bytes = bytes[at..].first_chunk_mut().expect("it is inside");
            if f64::from_le_bytes(*bytes).is_nan() {
                *bytes = f64::NAN.to_le_bytes();
            }
        }
        Scalar::Float(Float::F32) => {
            let bytes = bytes[at..].first_chunk_mut().expect("it is inside");
            if f32::from_le_bytes(*bytes).is_nan() {
                *bytes = f32::NAN.to_le_bytes();
            }
        }
        _ => {}
    }
}

/// Makes random MIR that breaks no rule.
struct Generator<'db> {
    random: Random,
    locals: Vec<Local>,
    /// The functions of [`SOURCE`].
    callees: Vec<Instance<'db>>,
    /// How many loops this is in.
    loops: u32,
    /// How many counters are taken.
    counted: u32,
}

/// The parameters of a raw body.
const PARAMS: [Local; 5] = [
    Local::Scalar(Scalar::Int(Int::I32)),
    Local::Scalar(Scalar::Int(Int::I64)),
    Local::Scalar(Scalar::Float(Float::F64)),
    Local::Scalar(Scalar::Bool),
    Local::Pointer,
];
/// The locals after those count how often loops run. Nothing else uses them.
const COUNTERS: u32 = 6;
/// How many bytes the last one points to, and how many each value has.
const SIZE: u32 = 64;
/// Values start with numbers, and after these come `bool`s, in a byte each.
const NUMBERS: u32 = 48;
/// A pointer has at least this many bytes ahead of it.
const AHEAD: u32 = 16;

impl<'db> Generator<'db> {
    fn new(db: &'db Db, seed: u64) -> Self {
        let mut locals = PARAMS.to_vec();
        locals.extend([Local::Scalar(Scalar::U32); COUNTERS as usize]);
        for ty in INTS
            .map(Scalar::Int)
            .into_iter()
            .chain(FLOATS.map(Scalar::Float))
        {
            locals.push(Local::Scalar(ty));
        }
        locals.extend([Local::Scalar(Scalar::Bool); 2]);
        let (size, align) = (SIZE, 8);
        locals.extend([Local::Memory { size, align }; 3]);
        locals.extend([Local::Pointer; 2]);
        let names = ["mix", "narrow", "pair", "change", "look"];
        Generator {
            random: Random::new(seed),
            locals,
            callees: names
                .map(|name| Instance::plain(db, def(db, name)))
                .to_vec(),
            loops: 0,
            counted: 0,
        }
    }

    fn local(&mut self, suits: impl Fn(&Local) -> bool) -> u32 {
        let first = PARAMS.len() as u32;
        let free = |i: &u32| *i < first || *i >= first + COUNTERS;
        let all = (0..self.locals.len() as u32).filter(free);
        let all: Vec<_> = all.filter(|i| suits(&self.locals[*i as usize])).collect();
        self.random.of(&all)
    }

    fn scalar_type(&mut self) -> Scalar {
        match self.random.below(5) {
            0 => Scalar::Bool,
            1 => Scalar::Float(self.random.of(&FLOATS)),
            _ => Scalar::Int(self.random.of(&INTS)),
        }
    }

    /// The start of a value, or what the last parameter points to.
    fn value(&mut self) -> u32 {
        if self.random.below(4) == 0 {
            return PARAMS.len() as u32 - 1;
        }
        self.local(|local| matches!(local, Local::Memory { .. }))
    }

    /// Where `size` bytes of numbers are, or one `bool`.
    fn place(&mut self, ty: Scalar, size: u32, depth: u32) -> Place {
        let mut place = Place::local(self.value());
        if ty == Scalar::Bool {
            place.offset = NUMBERS + self.random.below(SIZE - NUMBERS);
            return place;
        }
        if size <= AHEAD && self.random.below(4) == 0 {
            // The pointer locals, which start out at the parameter.
            let last = self.locals.len() as u32;
            place = Place::local(last - 1 - self.random.below(2));
            place.offset = self.random.below(AHEAD - size + 1);
            return place;
        }
        let spare = NUMBERS - size;
        if depth > 0 && self.random.below(2) == 0 {
            let stride = 1 + self.random.below(8);
            let len = 1 + self.random.below(spare / stride + 1).min(spare / stride);
            place.offset = self.random.below(spare - stride * (len - 1) + 1);
            let ty = Scalar::Int(Int::Usize);
            let len = expr(ty, ExprKind::Int(len.into()));
            let mut index = self.expr(ty, depth - 1);
            // Most are inside, or little else would run.
            if self.random.below(16) != 0 {
                index = expr(ty, ExprKind::Binary(Op::Mod, index, len.clone()));
            }
            let len = Some(len);
            place.indices.push(Index { index, stride, len });
            return place;
        }
        place.offset = self.random.below(spare + 1);
        place
    }

    fn expr(&mut self, ty: Scalar, depth: u32) -> Expr {
        let pick = self.random.below(if depth == 0 { 4 } else { 12 });
        let kind = match (pick, ty) {
            (0, Scalar::Int(int)) => {
                let bits = self.random.bits(int.bits());
                ExprKind::Int(exact(int, bits))
            }
            (0, Scalar::Float(Float::F64)) => ExprKind::Float(Real(self.random.float())),
            (0, Scalar::Float(Float::F32)) => {
                ExprKind::Float(Real((self.random.float() as f32).into()))
            }
            (0, Scalar::Bool) => ExprKind::Bool(self.random.below(2) == 0),
            (1..=2, _) => {
                let local = self.local(|local| *local == Local::Scalar(ty));
                return load(ty, local);
            }
            (3..=4, Scalar::Bool) => ExprKind::Load(self.place(ty, 1, 0)),
            (3..=4, _) => ExprKind::Load(self.place(ty, width(ty) / 8, depth.saturating_sub(1))),
            (5, _) => {
                let test = self.expr(Scalar::Bool, depth - 1);
                ExprKind::If(test, self.expr(ty, depth - 1), self.expr(ty, depth - 1))
            }
            (6, Scalar::Bool) => ExprKind::Not(self.expr(ty, depth - 1)),
            (6, _) => ExprKind::Neg(self.expr(ty, depth - 1)),
            (7..=8, Scalar::Int(_) | Scalar::Float(_)) => {
                let from = match ty {
                    // A `bool` converts to integers only.
                    Scalar::Float(_) => Scalar::Int(self.random.of(&INTS)),
                    _ => self.scalar_type(),
                };
                ExprKind::Convert(self.expr(from, depth - 1))
            }
            (_, Scalar::Bool) => match self.random.below(4) {
                0 => ExprKind::And(self.expr(ty, depth - 1), self.expr(ty, depth - 1)),
                1 => ExprKind::Or(self.expr(ty, depth - 1), self.expr(ty, depth - 1)),
                _ => {
                    use CompareOp::{Eq, Ge, Gt, Le, Lt, Ne};
                    let op = self.random.of(&[Eq, Ne, Lt, Le, Gt, Ge]);
                    let ty = match self.scalar_type() {
                        Scalar::Bool => Scalar::Int(Int::I32),
                        ty => ty,
                    };
                    let (a, b) = (self.expr(ty, depth - 1), self.expr(ty, depth - 1));
                    ExprKind::Compare(op, a, b)
                }
            },
            (9, Scalar::Float(_)) => ExprKind::Sqrt(self.expr(ty, depth - 1)),
            (_, ty) => {
                let op = if let Scalar::Float(_) = ty {
                    let ops = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Min, Op::Max];
                    self.random.of(&ops)
                } else {
                    let easy = [
                        Op::Add,
                        Op::Sub,
                        Op::Mul,
                        Op::And,
                        Op::Or,
                        Op::Xor,
                        Op::Shl,
                        Op::Shr,
                    ];
                    match self.random.below(4) {
                        0 => self.random.of(&[Op::FloorDiv, Op::Mod]),
                        _ => self.random.of(&easy),
                    }
                };
                let (a, mut b) = (self.expr(ty, depth - 1), self.expr(ty, depth - 1));
                if matches!(op, Op::FloorDiv | Op::Mod) && self.random.below(16) != 0 {
                    // Most do not divide by zero, or little else would run.
                    let one = expr(ty, ExprKind::Int(1));
                    b = expr(ty, ExprKind::Binary(Op::Or, b, one));
                }
                ExprKind::Binary(op, a, b)
            }
        };
        expr(ty, kind)
    }

    /// An expression whose bits are the same everywhere, which NaN's are not.
    fn stored(&mut self, ty: Scalar) -> Expr {
        let value = self.expr(ty, 2);
        let Scalar::Float(_) = ty else {
            return value;
        };
        let zero = expr(ty, ExprKind::Float(Real(0.0)));
        let test = ExprKind::Compare(CompareOp::Eq, value.clone(), value.clone());
        expr(ty, ExprKind::If(expr(Scalar::Bool, test), value, zero))
    }

    fn block(&mut self, depth: u32, most: u32) -> Vec<Stmt<'db>> {
        let count = 1 + self.random.below(most);
        let mut stmts = Vec::new();
        for _ in 0..count {
            self.stmt(depth, &mut stmts);
        }
        stmts
    }

    fn stmt(&mut self, depth: u32, stmts: &mut Vec<Stmt<'db>>) {
        let stmt = match self.random.below(if depth == 0 { 13 } else { 18 }) {
            0..=2 => {
                let local = self.local(|local| matches!(local, Local::Scalar(_)));
                let Local::Scalar(ty) = self.locals[local as usize] else {
                    unreachable!("it was chosen for being one");
                };
                Stmt::Assign(Place::local(local), self.expr(ty, 3))
            }
            3..=5 => {
                let ty = self.scalar_type();
                let place = self.place(ty, width(ty).max(8) / 8, 2);
                Stmt::Assign(place, self.stored(ty))
            }
            6 => {
                let size = 1 + self.random.below(AHEAD);
                let [to, from] = [(); 2].map(|()| self.place(Scalar::Address, size, 1));
                // Two different values cannot overlap, and pointers can point
                // into any of them.
                let whole = |l: &Self, p: &Place| {
                    matches!(l.locals[p.local as usize], Local::Memory { .. })
                };
                if to.local == from.local || !whole(self, &to) || !whole(self, &from) {
                    let ty = Scalar::Int(Int::Usize);
                    let size = expr(ty, ExprKind::Int(size.into()));
                    Stmt::Move { to, from, size }
                } else {
                    Stmt::Copy { to, from, size }
                }
            }
            7 => {
                let size = 1 + self.random.below(AHEAD);
                let at = self.place(Scalar::Address, size, 1);
                Stmt::Zero { at, size }
            }
            8 => {
                let to = self.locals.len() as u32 - 1 - self.random.below(2);
                let place = self.place(Scalar::Address, AHEAD, 1);
                let address = expr(Scalar::Address, ExprKind::Address(place));
                Stmt::Point { to, address }
            }
            9 => {
                let often = self.expr(Scalar::Bool, 2);
                let sure = load(Scalar::Bool, 3);
                let either = expr(Scalar::Bool, ExprKind::Or(sure, often));
                let test = match self.random.below(4) {
                    0 => ExprKind::And(either, self.expr(Scalar::Bool, 1)),
                    _ => ExprKind::Or(either, self.expr(Scalar::Bool, 1)),
                };
                Stmt::Assert(expr(Scalar::Bool, test))
            }
            10..=12 => self.call(),
            13..=14 => Stmt::If {
                test: self.expr(Scalar::Bool, 2),
                then: self.block(depth - 1, 3),
                orelse: self.block(depth - 1, 2),
            },
            15..=16 => return self.repeat(depth, stmts),
            _ => {
                let stmt = match self.random.below(3) {
                    0 if self.loops > 0 => Stmt::Break,
                    1 if self.loops > 0 => Stmt::Continue,
                    _ => Stmt::Return(Some(self.expr(Scalar::I64, 2))),
                };
                Stmt::If {
                    test: self.expr(Scalar::Bool, 2),
                    then: vec![stmt],
                    orelse: vec![],
                }
            }
        };
        stmts.push(stmt);
    }

    /// A loop that ends, because it counts.
    fn repeat(&mut self, depth: u32, stmts: &mut Vec<Stmt<'db>>) {
        let ty = Scalar::U32;
        if self.counted == COUNTERS {
            return;
        }
        let at = PARAMS.len() as u32 + self.counted;
        self.counted += 1;
        let number = |value: u32| expr(ty, ExprKind::Int(value.into()));
        let counter = || load(ty, at);
        stmts.push(Stmt::Assign(Place::local(at), number(0)));
        self.loops += 1;
        let most = number(1 + self.random.below(4));
        let past = ExprKind::Compare(CompareOp::Ge, counter(), most);
        let next = ExprKind::Binary(Op::Add, counter(), number(1));
        let mut body = vec![
            Stmt::If {
                test: expr(Scalar::Bool, past),
                then: vec![Stmt::Break],
                orelse: vec![],
            },
            Stmt::Assign(Place::local(at), expr(ty, next)),
        ];
        body.extend(self.block(depth - 1, 4));
        self.loops -= 1;
        stmts.push(Stmt::Loop(body));
    }

    fn call(&mut self) -> Stmt<'db> {
        let which = self.random.below(5) as usize;
        let i32_ = Scalar::Int(Int::I32);
        let value = |l: &mut Self, ty| Arg::Value(l.expr(ty, 2));
        let scalar =
            |l: &mut Self, ty| Some(Place::local(l.local(|local| *local == Local::Scalar(ty))));
        let (to, args) = match which {
            0 => {
                let args = vec![value(self, i32_), value(self, Scalar::Float(Float::F64))];
                (scalar(self, i32_), args)
            }
            1 => {
                let types = [Scalar::Int(Int::U8), Scalar::Int(Int::I16), Scalar::Bool];
                let args = types.map(|ty| value(self, ty)).to_vec();
                (scalar(self, Scalar::Int(Int::I8)), args)
            }
            2 => {
                let to = self.place(Scalar::Address, 8, 1);
                (Some(to), vec![value(self, i32_)])
            }
            3 => {
                let place = self.place(Scalar::Address, 8, 1);
                let args = vec![Arg::Address(place), value(self, i32_)];
                (scalar(self, Scalar::Bool), args)
            }
            _ => {
                let arg = match self.random.below(4) {
                    0 => Arg::Null,
                    1 => Arg::Pointer(self.locals.len() as u32 - 1),
                    2 => Arg::Address(self.place(Scalar::Address, 8, 1)),
                    _ => {
                        let place = Place::local(self.value());
                        let tag = NUMBERS + self.random.below(SIZE - NUMBERS);
                        Arg::Optional { place, tag }
                    }
                };
                (scalar(self, i32_), vec![arg])
            }
        };
        Stmt::Call {
            to,
            callee: Callee::Def(self.callees[which]),
            args,
        }
    }

    fn function(mut self) -> Function<'db> {
        let mut body = Vec::new();
        for _ in 0..10 {
            self.stmt(2, &mut body);
        }
        // Memory starts empty, and pointers at the parameter.
        let mut start = Vec::new();
        let last = PARAMS.len() as u32 - 1;
        for (i, local) in self.locals.iter().enumerate().skip(PARAMS.len()) {
            let place = Place::local(i as u32);
            match local {
                Local::Memory { size, .. } => start.push(Stmt::Zero {
                    at: place,
                    size: *size,
                }),
                Local::Pointer => start.push(Stmt::Point {
                    to: i as u32,
                    address: expr(Scalar::Address, ExprKind::Address(Place::local(last))),
                }),
                Local::Scalar(ty) => {
                    let zero = match ty {
                        Scalar::Bool => expr(*ty, ExprKind::Bool(false)),
                        Scalar::Float(_) => expr(*ty, ExprKind::Float(Real(0.0))),
                        Scalar::Int(_) | Scalar::Address => expr(*ty, ExprKind::Int(0)),
                    };
                    start.push(Stmt::Assign(place, zero));
                }
            }
        }
        start.append(&mut body);
        // The result has something of every local.
        let mut sum = load(Scalar::I64, 1);
        for (i, local) in self.locals.iter().enumerate() {
            if let Local::Scalar(ty @ (Scalar::Int(_) | Scalar::Float(_))) = local {
                let value = expr(Scalar::I64, ExprKind::Convert(load(*ty, i as u32)));
                let more = expr(Scalar::I64, ExprKind::Int(31));
                sum = expr(Scalar::I64, ExprKind::Binary(Op::Mul, sum, more));
                sum = expr(Scalar::I64, ExprKind::Binary(Op::Add, sum, value));
            }
        }
        start.push(Stmt::Return(Some(sum)));
        let mut borrows = vec![Borrow::None; PARAMS.len()];
        borrows[last as usize] = Borrow::Exclusive(SIZE);
        Function {
            locals: self.locals,
            params: PARAMS.len(),
            borrows,
            result: Some(Scalar::I64),
            body: start,
        }
    }
}

fn number(name: &str, default: u64) -> u64 {
    let value = std::env::var(name).ok();
    value.map_or(default, |value| value.parse().expect("a number"))
}

/// Runs `check` for each seed, on several threads. Each has a compiler.
fn each(count: u64, check: impl Fn(&Compiler, u64) + Sync) {
    let first = number("METOR_SEED", 1);
    let end = first + number("METOR_PROGRAMS", count);
    let next = std::sync::atomic::AtomicU64::new(first);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let compiler = compiler();
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= end {
                        break;
                    }
                    check(&compiler, seed);
                }
            });
        }
    });
}

/// What a call does: its result or status, and what it leaves in memory.
type Outcome = (Result<u64, i32>, Vec<u8>);

fn arguments(random: &mut Random) -> ([u64; 4], [u8; SIZE as usize]) {
    let args = [
        random.bits(32),
        random.bits(64),
        random.float().to_bits(),
        random.below(2).into(),
    ];
    let mut bytes = [0; SIZE as usize];
    for byte in &mut bytes[..NUMBERS as usize] {
        *byte = random.next() as u8;
    }
    for byte in &mut bytes[NUMBERS as usize..] {
        *byte = random.below(2) as u8;
    }
    (args, bytes)
}

/// Raw MIR does the same in the interpreter, WASM, and machine code, optimized
/// or not.
#[test]
fn raw_bodies_agree() {
    let finished = std::sync::atomic::AtomicU32::new(0);
    let total = std::sync::atomic::AtomicU32::new(0);
    each(200, |compiler, seed| {
        let db = &compiler.db;
        let raw = def(db, "mix");
        let body = Generator::new(db, seed).function();
        let mut everywhere = Everywhere::new(db, &body);
        let mut random = Random::new(seed ^ 0xABCD);
        for _ in 0..4 {
            let (args, bytes) = arguments(&mut random);
            let ours = interpreted(db, &body, raw, args, bytes);
            let ours = ours.unwrap_or_else(|why| panic!("seed {seed}: {why}"));
            for (place, theirs) in everywhere.run(args, bytes) {
                assert_eq!(theirs, seen_in(place, &ours), "seed {seed}: {place}");
            }
            let count = |of: &std::sync::atomic::AtomicU32| {
                of.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            };
            count(&total);
            if ours.0.is_ok() {
                count(&finished);
            }
        }
    });
    let (finished, total) = (finished.into_inner(), total.into_inner());
    eprintln!("{finished} of {total} calls finish");
    assert!(
        total < 100 || finished * 2 > total,
        "only {finished} of {total} finish"
    );
}

fn interpreted<'db>(
    db: &'db Db,
    body: &Function<'db>,
    def: Def<'db>,
    args: [u64; 4],
    bytes: [u8; SIZE as usize],
) -> Result<Outcome, String> {
    let mut memory = Memory::default();
    let at = memory.make("the host's bytes", SIZE);
    memory.fill(at, &bytes).expect("it was just made");
    let log = memory.make("the log", LOG_BYTES);
    let manifest = crate::manifest::Manifest::default();
    let bodies = Bodies::new();
    let mut interpreter = Interpreter::new(db, &mut memory, log, &manifest, &bodies);
    let mut values = Vec::new();
    for (local, arg) in PARAMS.iter().zip(args) {
        if let Local::Scalar(ty) = local {
            values.push(Value::new(width(*ty), arg));
        }
    }
    values.push(Value::address(at));
    let result = match interpreter.run(body, def, &values) {
        Ok(value) => Ok(value.expect("it returns something").raw.at),
        Err(Stop::Trap(status)) => Err(status),
        Err(other) => return Err(format!("{other:?}")),
    };
    let bytes = memory.look(at, SIZE as usize);
    let bytes: Option<Vec<u8>> = bytes.into_iter().collect();
    Ok((result, bytes.ok_or("it leaves bytes without a value")?))
}

const WASM: &str = "WASM";

/// A raw body from every backend.
struct Everywhere {
    wasm: Wasm,
    natives: [(&'static str, llvm::Jit); 2],
}

impl Everywhere {
    fn new<'db>(db: &'db Db, body: &Function<'db>) -> Self {
        let raw = def(db, "mix");
        let code = Box::leak(Box::new(crate::wasm::emit(body)));
        // SAFETY: the database outlives every use of this, which ends below.
        let code: &'static crate::wasm::Code<'static> = unsafe { std::mem::transmute(code) };
        let native =
            |optimize| llvm::jit_body(db, body.clone(), raw, optimize).expect("LLVM compiles it");
        let linked = crate::link::link_body(db, code, raw);
        Everywhere {
            wasm: Wasm::new(&linked.wasm),
            natives: [("machine code", native(false)), ("optimized", native(true))],
        }
    }

    /// What a call does in each, by its name.
    fn run(&mut self, args: [u64; 4], bytes: [u8; SIZE as usize]) -> Vec<(&'static str, Outcome)> {
        let mut all = vec![(WASM, in_wasm(&mut self.wasm, args, bytes))];
        for (name, jit) in &self.natives {
            all.push((name, in_native(jit, args, bytes)));
        }
        all
    }
}

/// What the interpreter found, as `place` would tell it: a trap in WASM does
/// not say why.
fn seen_in(place: &str, (result, bytes): &Outcome) -> Outcome {
    let result = match result {
        Err(_) if place == WASM => Err(-1),
        result => *result,
    };
    (result, bytes.clone())
}

/// A module, and a memory that its calls share: a new one takes a while.
struct Wasm {
    module: Module,
    linker: Linker<()>,
    store: Store<()>,
    memory: wasmi::Memory,
}

impl Wasm {
    fn new(wasm: &[u8]) -> Self {
        let engine = Engine::default();
        let module = Module::new(&engine, wasm).expect("the module is valid");
        let mut store = Store::new(&engine, ());
        let memory = wasmi::Memory::new(&mut store, MemoryType::new(32, None));
        let memory = memory.expect("a memory");
        let mut linker = Linker::new(&engine);
        linker.define("env", "memory", memory).expect("a new name");
        Wasm {
            module,
            linker,
            store,
            memory,
        }
    }
}

/// Each call has an instance of its own, since a trap leaves the stack full.
fn in_wasm(wasm: &mut Wasm, args: [u64; 4], bytes: [u8; SIZE as usize]) -> Outcome {
    let Wasm {
        module,
        linker,
        store,
        memory,
    } = wasm;
    let instance = linker.instantiate_and_start(&mut *store, module);
    let instance = instance.expect("the module instantiates");
    let heap = instance
        .get_global(&*store, "heap_base")
        .expect("a heap base");
    let at = heap.get(&*store).i32().expect("an address") + 16;
    memory
        .write(&mut *store, at as usize, &bytes)
        .expect("in bounds");
    let function = instance.get_func(&*store, "raw").expect("an export");
    let args = [
        Val::I32(args[0] as i32),
        Val::I64(args[1].cast_signed()),
        Val::F64(f64::from_bits(args[2]).into()),
        Val::I32(args[3] as i32),
        Val::I32(at),
    ];
    let mut results = [Val::I64(0)];
    let result = function.call(&mut *store, &args, &mut results);
    let result = match result {
        Ok(()) => Ok(results[0].i64().expect("its type").cast_unsigned()),
        Err(_) => Err(-1),
    };
    let mut bytes = bytes;
    memory
        .read(&*store, at as usize, &mut bytes)
        .expect("in bounds");
    (result, bytes.to_vec())
}

fn in_native(jit: &llvm::Jit, args: [u64; 4], bytes: [u8; SIZE as usize]) -> Outcome {
    let address = jit.address("raw").expect("an export");
    call_native(address, &jit.manifest, args, bytes)
}

/// Calls a raw body that has been compiled.
fn call_native(
    address: usize,
    manifest: &crate::manifest::Manifest,
    args: [u64; 4],
    mut bytes: [u8; SIZE as usize],
) -> Outcome {
    type Raw =
        unsafe extern "C" fn(*mut native::Context, *mut i64, i32, i64, f64, bool, *mut u8) -> i32;
    let context = native::Context::new(manifest, std::ptr::null_mut());
    let mut context = context.expect("nox has them");
    let mut out = 0;
    // SAFETY: this is the type that `PARAMS` gives it, and the interpreter has
    // found that it stays inside its bytes.
    let status = unsafe {
        let raw = std::mem::transmute::<usize, Raw>(address);
        raw(
            context.enter(),
            &raw mut out,
            args[0] as i32,
            args[1].cast_signed(),
            f64::from_bits(args[2]),
            args[3] == 1,
            bytes.as_mut_ptr(),
        )
    };
    let result = if status == 0 {
        Ok(out.cast_unsigned())
    } else {
        Err(status)
    };
    (result, bytes.to_vec())
}

const _: () = assert!(semantics::ADDRESS == 64);
