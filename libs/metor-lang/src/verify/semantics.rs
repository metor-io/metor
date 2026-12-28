//! What MIR means.
//!
//! This is the only definition of it, and both users share it: the interpreter
//! gives it real values, and the prover gives it symbols. A [`Machine`] says
//! what values and memory are. The order of its calls is the order in which
//! things happen.

use crate::manifest::RAN;
use crate::mir::{Arg, Callee, Expr, ExprKind, Local, Note, Op, Place, Scalar, Site, Stmt};
use crate::native::{DIVIDED_BY_ZERO, OUT_OF_RANGE};
use crate::syntax::CompareOp;
use crate::types::Float;

/// An operation on bits that always has a result. A `bool` is one bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Prim {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    /// Shifting by the width or more leaves nothing but copies of the sign, or
    /// zeros.
    Shl,
    LShr,
    AShr,
    /// Only for a divisor that is not zero.
    UDiv,
    URem,
    /// Rounds toward zero. Only for a divisor that is not 0 or -1.
    SDiv,
    SRem,
    Eq,
    ULt,
    SLt,
    /// Picks its second or third argument.
    Select,
    /// To this many bits.
    Trunc(u32),
    ZExt(u32),
    SExt(u32),
    FNeg(Float),
    FAdd(Float),
    FSub(Float),
    FMul(Float),
    FDiv(Float),
    FMin(Float),
    FMax(Float),
    FSqrt(Float),
    FEq(Float),
    FLt(Float),
    FLe(Float),
    /// Rounds toward zero, clamps, and turns NaN into 0.
    FToS(Float, u32),
    FToU(Float, u32),
    SToF(u32, Float),
    UToF(u32, Float),
    /// From the first to the second.
    FToF(Float, Float),
}

/// How control leaves a block early.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Leave<V> {
    Break,
    Continue,
    Return(Option<V>),
}

/// Where a call leaves its result.
pub(super) enum To<V> {
    Nowhere,
    /// The callee returns a scalar, which goes in this local.
    Local(u32),
    /// The callee writes it here.
    Address(V),
}

pub(super) type Done<'db, M> = Result<(), <M as Machine<'db>>::Halt>;
pub(super) type Eval<'db, M> = Result<<M as Machine<'db>>::Value, <M as Machine<'db>>::Halt>;

/// The width of an address.
pub(super) const ADDRESS: u32 = 64;

pub(super) trait Machine<'db>: Sized {
    /// Bits, or an address.
    type Value: Clone;
    /// Why nothing more can run here.
    type Halt;

    fn kind(&self, local: u32) -> Local;
    fn constant(&mut self, bits: u32, value: u64) -> Self::Value;
    fn prim(&mut self, prim: Prim, args: &[Self::Value]) -> Self::Value;

    /// Reads a scalar or pointer local.
    fn get(&mut self, local: u32) -> Eval<'db, Self>;
    fn set(&mut self, local: u32, value: Self::Value);
    /// The address of a local in memory.
    fn slot(&mut self, local: u32) -> Self::Value;
    /// Moves an address by a number of bytes, which wraps.
    fn offset(&mut self, address: Self::Value, by: Self::Value) -> Self::Value;

    /// Reads as many bytes as a scalar takes. A `bool` takes one.
    fn read(&mut self, at: &Self::Value, ty: Scalar) -> Eval<'db, Self>;
    fn write(&mut self, at: &Self::Value, ty: Scalar, value: Self::Value) -> Done<'db, Self>;
    /// Copies bytes that are the same or do not overlap.
    fn copy(&mut self, to: &Self::Value, from: &Self::Value, size: u32) -> Done<'db, Self>;
    /// Copies bytes that may overlap.
    fn shift(
        &mut self,
        to: &Self::Value,
        from: &Self::Value,
        size: &Self::Value,
    ) -> Done<'db, Self>;
    fn zero(&mut self, at: &Self::Value, size: u32) -> Done<'db, Self>;

    /// Stops the call and all its callers with `status` unless `test` is true.
    fn require(&mut self, test: &Self::Value, status: i32) -> Done<'db, Self>;
    /// Evaluates one of two expressions.
    fn choose(
        &mut self,
        test: Self::Value,
        then: impl FnOnce(&mut Self) -> Eval<'db, Self>,
        orelse: impl FnOnce(&mut Self) -> Eval<'db, Self>,
    ) -> Eval<'db, Self>;

    fn site(&mut self, site: &Site) -> Self::Value;
    /// The address of bytes that nothing changes.
    fn data(&mut self, bytes: &[u8]) -> Self::Value;
    /// The log's address.
    fn log(&mut self) -> Self::Value;
    fn call(
        &mut self,
        to: To<Self::Value>,
        callee: Callee<'db>,
        args: Vec<(Self::Value, Scalar)>,
    ) -> Done<'db, Self>;

    fn block(&mut self, stmts: &[Stmt<'db>]) -> Done<'db, Self>;
    fn branch(
        &mut self,
        test: Self::Value,
        then: &[Stmt<'db>],
        orelse: &[Stmt<'db>],
    ) -> Done<'db, Self>;
    fn repeat(&mut self, body: &[Stmt<'db>]) -> Done<'db, Self>;
    fn leave(&mut self, how: Leave<Self::Value>) -> Done<'db, Self>;
    fn note(&mut self, note: &Note) -> Done<'db, Self>;
}

/// How many bits a scalar has.
pub(super) fn width(ty: Scalar) -> u32 {
    match ty {
        Scalar::Int(int) => int.bits(),
        Scalar::Float(float) => float_width(float),
        Scalar::Bool => 1,
        Scalar::Address => ADDRESS,
    }
}

pub(super) fn float_width(float: Float) -> u32 {
    match float {
        Float::F32 => 32,
        Float::F64 => 64,
    }
}

fn is_signed(ty: Scalar) -> bool {
    matches!(ty, Scalar::Int(int) if int.signed())
}

pub(super) fn stmt<'db, M: Machine<'db>>(m: &mut M, stmt: &Stmt<'db>) -> Done<'db, M> {
    match stmt {
        Stmt::Assign(place, value) => {
            if let Local::Scalar(_) = m.kind(place.local) {
                let value = expr(m, value)?;
                m.set(place.local, value);
                return Ok(());
            }
            let at = address(m, place)?;
            let ty = value.ty;
            let value = expr(m, value)?;
            store(m, &at, ty, value)
        }
        Stmt::Copy { to, from, size } => {
            let (to, from) = (address(m, to)?, address(m, from)?);
            m.copy(&to, &from, *size)
        }
        Stmt::Zero { at, size } => {
            let at = address(m, at)?;
            m.zero(&at, *size)
        }
        Stmt::Move { to, from, size } => {
            let (to, from) = (address(m, to)?, address(m, from)?);
            let size = expr(m, size)?;
            let size = m.prim(Prim::ZExt(ADDRESS), &[size]);
            m.shift(&to, &from, &size)
        }
        Stmt::Point { to, address } => {
            let address = expr(m, address)?;
            m.set(*to, address);
            Ok(())
        }
        Stmt::Assert(test) => {
            let test = expr(m, test)?;
            m.require(&test, OUT_OF_RANGE)
        }
        Stmt::Call { to, callee, args } => {
            let to = match to {
                None => To::Nowhere,
                Some(to) => match m.kind(to.local) {
                    Local::Scalar(_) => To::Local(to.local),
                    _ => To::Address(address(m, to)?),
                },
            };
            let mut values = Vec::with_capacity(args.len() + 1);
            if *callee == Callee::Record {
                values.push((m.log(), Scalar::Address));
            }
            for arg in args {
                values.push(self::arg(m, arg)?);
            }
            m.call(to, *callee, values)
        }
        Stmt::If { test, then, orelse } => {
            let test = expr(m, test)?;
            m.branch(test, then, orelse)
        }
        Stmt::Loop(body) => m.repeat(body),
        Stmt::Break => m.leave(Leave::Break),
        Stmt::Continue => m.leave(Leave::Continue),
        Stmt::Return(value) => {
            let value = value.as_ref().map(|value| expr(m, value)).transpose()?;
            m.leave(Leave::Return(value))
        }
        Stmt::Note(note) => m.note(note),
    }
}

fn arg<'db, M: Machine<'db>>(m: &mut M, arg: &Arg) -> Result<(M::Value, Scalar), M::Halt> {
    let address_ = match arg {
        Arg::Value(value) => return Ok((expr(m, value)?, value.ty)),
        Arg::Site(site) => return Ok((m.site(site), Scalar::U32)),
        Arg::Address(place) => address(m, place)?,
        Arg::Optional { place, tag } => {
            let payload = address(m, place)?;
            let tag_offset = m.constant(ADDRESS, (*tag).into());
            let tag = m.offset(payload.clone(), tag_offset);
            let present = load(m, &tag, Scalar::Bool)?;
            let null = m.constant(ADDRESS, 0);
            m.prim(Prim::Select, &[present, payload, null])
        }
        Arg::Pointer(local) => base(m, *local)?,
        Arg::Null => m.constant(ADDRESS, 0),
    };
    Ok((address_, Scalar::Address))
}

fn base<'db, M: Machine<'db>>(m: &mut M, local: u32) -> Eval<'db, M> {
    match m.kind(local) {
        Local::Memory { .. } => Ok(m.slot(local)),
        _ => m.get(local),
    }
}

pub(super) fn address<'db, M: Machine<'db>>(m: &mut M, place: &Place) -> Eval<'db, M> {
    let mut at = base(m, place.local)?;
    if place.offset != 0 {
        let offset = m.constant(ADDRESS, place.offset.into());
        at = m.offset(at, offset);
    }
    for index in &place.indices {
        let i = expr(m, &index.index)?;
        if let Some(len) = &index.len {
            let len = expr(m, len)?;
            let inside = m.prim(Prim::ULt, &[i.clone(), len]);
            m.require(&inside, OUT_OF_RANGE)?;
        }
        let i = m.prim(Prim::ZExt(ADDRESS), &[i]);
        let stride = m.constant(ADDRESS, index.stride.into());
        let by = m.prim(Prim::Mul, &[i, stride]);
        at = m.offset(at, by);
    }
    Ok(at)
}

fn load<'db, M: Machine<'db>>(m: &mut M, at: &M::Value, ty: Scalar) -> Eval<'db, M> {
    let value = m.read(at, ty)?;
    if ty != Scalar::Bool {
        return Ok(value);
    }
    let zero = m.constant(8, 0);
    let is_zero = m.prim(Prim::Eq, &[value, zero]);
    Ok(not(m, is_zero))
}

fn store<'db, M: Machine<'db>>(
    m: &mut M,
    at: &M::Value,
    ty: Scalar,
    mut value: M::Value,
) -> Done<'db, M> {
    if ty == Scalar::Bool {
        value = m.prim(Prim::ZExt(8), &[value]);
    }
    m.write(at, ty, value)
}

fn not<'db, M: Machine<'db>>(m: &mut M, value: M::Value) -> M::Value {
    let one = m.constant(1, 1);
    m.prim(Prim::Xor, &[value, one])
}

pub(super) fn expr<'db, M: Machine<'db>>(m: &mut M, e: &Expr) -> Eval<'db, M> {
    Ok(match &*e.kind {
        ExprKind::Int(value) => m.constant(width(e.ty), *value as u64),
        // Which NaN it is means nothing.
        ExprKind::Float(value) if value.0.is_nan() => match e.ty {
            Scalar::Float(Float::F32) => m.constant(32, f32::NAN.to_bits().into()),
            _ => m.constant(64, f64::NAN.to_bits()),
        },
        ExprKind::Float(value) => match e.ty {
            Scalar::Float(Float::F32) => m.constant(32, (value.0 as f32).to_bits().into()),
            _ => m.constant(64, value.0.to_bits()),
        },
        ExprKind::Bool(value) => m.constant(1, (*value).into()),
        ExprKind::Load(place) => {
            if let Local::Scalar(_) = m.kind(place.local) {
                m.get(place.local)?
            } else {
                let at = address(m, place)?;
                load(m, &at, e.ty)?
            }
        }
        ExprKind::Address(place) => address(m, place)?,
        ExprKind::Data(bytes) => m.data(bytes),
        ExprKind::NotNull(local) => {
            let (at, null) = (base(m, *local)?, m.constant(ADDRESS, 0));
            let is_null = m.prim(Prim::Eq, &[at, null]);
            not(m, is_null)
        }
        ExprKind::Neg(value) => {
            let value = expr(m, value)?;
            if let Scalar::Float(float) = e.ty {
                m.prim(Prim::FNeg(float), &[value])
            } else {
                let zero = m.constant(width(e.ty), 0);
                m.prim(Prim::Sub, &[zero, value])
            }
        }
        ExprKind::Not(value) => {
            let value = expr(m, value)?;
            not(m, value)
        }
        ExprKind::Binary(op, a, b) => {
            let (a, b) = (expr(m, a)?, expr(m, b)?);
            binary(m, *op, e.ty, a, b)?
        }
        ExprKind::Compare(op, a, b) => {
            let ty = a.ty;
            let (a, b) = (expr(m, a)?, expr(m, b)?);
            compare(m, *op, ty, a, b)
        }
        ExprKind::And(a, b) => {
            let a = expr(m, a)?;
            m.choose(a, |m| expr(m, b), |m| Ok(m.constant(1, 0)))?
        }
        ExprKind::Or(a, b) => {
            let a = expr(m, a)?;
            m.choose(a, |m| Ok(m.constant(1, 1)), |m| expr(m, b))?
        }
        ExprKind::If(test, a, b) => {
            let test = expr(m, test)?;
            m.choose(test, |m| expr(m, a), |m| expr(m, b))?
        }
        ExprKind::Convert(value) => {
            let from = value.ty;
            let value = expr(m, value)?;
            convert(m, from, e.ty, value)
        }
        ExprKind::Sqrt(value) => {
            let value = expr(m, value)?;
            match e.ty {
                Scalar::Float(float) => m.prim(Prim::FSqrt(float), &[value]),
                _ => unreachable!("lowering takes roots of floats only"),
            }
        }
    })
}

fn binary<'db, M: Machine<'db>>(
    m: &mut M,
    op: Op,
    ty: Scalar,
    a: M::Value,
    b: M::Value,
) -> Eval<'db, M> {
    if let Scalar::Float(float) = ty {
        let prim = match op {
            Op::Add => Prim::FAdd(float),
            Op::Sub => Prim::FSub(float),
            Op::Mul => Prim::FMul(float),
            Op::Div => Prim::FDiv(float),
            Op::Min => Prim::FMin(float),
            Op::Max => Prim::FMax(float),
            _ => unreachable!("lowering gives floats no integer operators"),
        };
        return Ok(m.prim(prim, &[a, b]));
    }
    let prim = match op {
        Op::Add => Prim::Add,
        Op::Sub => Prim::Sub,
        Op::Mul => Prim::Mul,
        Op::And => Prim::And,
        Op::Or => Prim::Or,
        Op::Xor => Prim::Xor,
        Op::FloorDiv | Op::Mod => return divide(m, op, ty, a, b),
        Op::Shl | Op::Shr => {
            let bits = width(ty);
            let most = m.constant(bits, u64::from(bits) - 1);
            let by = m.prim(Prim::And, &[b, most]);
            let prim = match op {
                Op::Shl => Prim::Shl,
                _ if is_signed(ty) => Prim::AShr,
                _ => Prim::LShr,
            };
            return Ok(m.prim(prim, &[a, by]));
        }
        _ => unreachable!("lowering gives integers no float operators"),
    };
    Ok(m.prim(prim, &[a, b]))
}

/// Division that rounds down, or its remainder, which has the divisor's sign.
fn divide<'db, M: Machine<'db>>(
    m: &mut M,
    op: Op,
    ty: Scalar,
    a: M::Value,
    b: M::Value,
) -> Eval<'db, M> {
    let bits = width(ty);
    let zero = m.constant(bits, 0);
    let is_zero = m.prim(Prim::Eq, &[b.clone(), zero.clone()]);
    let nonzero = not(m, is_zero);
    m.require(&nonzero, DIVIDED_BY_ZERO)?;
    let div = op == Op::FloorDiv;
    if !is_signed(ty) {
        return Ok(m.prim(if div { Prim::UDiv } else { Prim::URem }, &[a, b]));
    }
    // The lowest integer divided by -1 wraps, but `SDiv` cannot do it. So that
    // divides by 1, and negates below.
    let ones = m.constant(bits, u64::MAX);
    let one = m.constant(bits, 1);
    let negates = m.prim(Prim::Eq, &[b.clone(), ones]);
    let divisor = m.prim(Prim::Select, &[negates.clone(), one, b.clone()]);
    let args = [a.clone(), divisor];
    let rest = m.prim(Prim::SRem, &args);
    // Rounding toward zero was wrong if there is a remainder whose sign is not
    // the divisor's.
    let exact = m.prim(Prim::Eq, &[rest.clone(), zero.clone()]);
    let inexact = not(m, exact);
    let signs = m.prim(Prim::Xor, &[rest.clone(), b.clone()]);
    let differ = m.prim(Prim::SLt, &[signs, zero.clone()]);
    let wrong = m.prim(Prim::And, &[inexact, differ]);
    if !div {
        let more = m.prim(Prim::Select, &[wrong, b, zero]);
        return Ok(m.prim(Prim::Add, &[rest, more]));
    }
    let toward_zero = m.prim(Prim::SDiv, &args);
    let less = m.prim(Prim::ZExt(bits), &[wrong]);
    let floor = m.prim(Prim::Sub, &[toward_zero, less]);
    let negated = m.prim(Prim::Sub, &[zero, a]);
    Ok(m.prim(Prim::Select, &[negates, negated, floor]))
}

fn compare<'db, M: Machine<'db>>(
    m: &mut M,
    op: CompareOp,
    ty: Scalar,
    a: M::Value,
    b: M::Value,
) -> M::Value {
    // Every comparison with NaN is false, but for `!=`.
    let (eq, lt, le) = match ty {
        Scalar::Float(float) => (Prim::FEq(float), Prim::FLt(float), Some(Prim::FLe(float))),
        ty if is_signed(ty) => (Prim::Eq, Prim::SLt, None),
        _ => (Prim::Eq, Prim::ULt, None),
    };
    let (a, b) = match op {
        CompareOp::Gt | CompareOp::Ge => (b, a),
        _ => (a, b),
    };
    match (op, le) {
        (CompareOp::Eq, _) => m.prim(eq, &[a, b]),
        (CompareOp::Ne, _) => {
            let equal = m.prim(eq, &[a, b]);
            not(m, equal)
        }
        (CompareOp::Lt | CompareOp::Gt, _) => m.prim(lt, &[a, b]),
        (_, Some(le)) => m.prim(le, &[a, b]),
        (_, None) => {
            let above = m.prim(lt, &[b, a]);
            not(m, above)
        }
    }
}

fn convert<'db, M: Machine<'db>>(m: &mut M, from: Scalar, to: Scalar, x: M::Value) -> M::Value {
    let (old, new) = (width(from), width(to));
    let prim = match (from, to) {
        (Scalar::Float(from), Scalar::Float(to)) => Prim::FToF(from, to),
        (Scalar::Float(from), Scalar::Int(int)) if int.signed() => Prim::FToS(from, new),
        (Scalar::Float(from), Scalar::Int(_)) => Prim::FToU(from, new),
        (Scalar::Int(int), Scalar::Float(to)) if int.signed() => Prim::SToF(old, to),
        (_, Scalar::Float(to)) => Prim::UToF(old, to),
        _ if new < old => Prim::Trunc(new),
        _ if is_signed(from) => Prim::SExt(new),
        _ => Prim::ZExt(new),
    };
    match prim {
        Prim::FToF(a, b) if a == b => x,
        Prim::SExt(_) | Prim::ZExt(_) if old == new => x,
        prim => m.prim(prim, &[x]),
    }
}

const _: () = assert!(RAN == 0, "a caller goes on only after 0");
