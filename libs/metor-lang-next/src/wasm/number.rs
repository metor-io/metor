//! Emits what calculates with the numbers on WASM's stack.

use wasm_encoder::{BlockType, Instruction as I};

use super::{Emitter, Type};
use crate::mir::{CompareOp, Op, Scalar};
use crate::types::{Float, Int};

impl Emitter<'_> {
    /// Joins the two `int`s on the stack.
    pub(super) fn int_op(&mut self, op: Op, int: Int) {
        let (wide, signed) = (int.bits() == 64, int.is_signed());
        match op {
            Op::Add => self.pick(wide, I::I32Add, I::I64Add),
            Op::Sub => self.pick(wide, I::I32Sub, I::I64Sub),
            Op::Mul => self.pick(wide, I::I32Mul, I::I64Mul),
            Op::And => self.pick(wide, I::I32And, I::I64And),
            Op::Or => self.pick(wide, I::I32Or, I::I64Or),
            Op::Xor => self.pick(wide, I::I32Xor, I::I64Xor),
            Op::Shl | Op::Shr => {
                // WASM takes the amount modulo 32 or 64 by itself.
                if int.bits() < 32 {
                    self.op(I::I32Const(int.bits() as i32 - 1));
                    self.op(I::I32And);
                }
                match (op, signed) {
                    (Op::Shl, _) => self.pick(wide, I::I32Shl, I::I64Shl),
                    (_, true) => self.pick(wide, I::I32ShrS, I::I64ShrS),
                    (_, false) => self.pick(wide, I::I32ShrU, I::I64ShrU),
                }
            }
            Op::FloorDiv if signed => self.floor_div(wide),
            Op::Mod if signed => self.floor_mod(wide),
            Op::FloorDiv => self.pick(wide, I::I32DivU, I::I64DivU),
            Op::Mod => self.pick(wide, I::I32RemU, I::I64RemU),
            Op::Div => unreachable!("the checker allows it only on floats"),
        }
        self.wrap(int);
    }

    /// Divides signed integers, rounding down.
    fn floor_div(&mut self, wide: bool) {
        let ty = if wide { Type::I64 } else { Type::I32 };
        let [x, y] = [self.scratch(ty), self.scratch(ty)];
        self.op(I::LocalSet(y));
        self.op(I::LocalSet(x));
        // The lowest integer divided by -1 wraps, but WASM would trap.
        self.op(I::LocalGet(y));
        self.pick(wide, I::I32Const(-1), I::I64Const(-1));
        self.pick(wide, I::I32Eq, I::I64Eq);
        self.op(I::If(BlockType::Result(ty.into())));
        self.pick(wide, I::I32Const(0), I::I64Const(0));
        self.op(I::LocalGet(x));
        self.pick(wide, I::I32Sub, I::I64Sub);
        self.op(I::Else);
        self.op(I::LocalGet(x));
        self.op(I::LocalGet(y));
        self.pick(wide, I::I32DivS, I::I64DivS);
        // WASM rounds toward zero, which is 1 too high if anything is left and
        // the signs differ.
        self.op(I::LocalGet(x));
        self.op(I::LocalGet(y));
        self.pick(wide, I::I32RemS, I::I64RemS);
        self.pick(wide, I::I32Const(0), I::I64Const(0));
        self.pick(wide, I::I32Ne, I::I64Ne);
        self.op(I::LocalGet(x));
        self.op(I::LocalGet(y));
        self.pick(wide, I::I32Xor, I::I64Xor);
        self.pick(wide, I::I32Const(0), I::I64Const(0));
        self.pick(wide, I::I32LtS, I::I64LtS);
        self.op(I::I32And);
        if wide {
            self.op(I::I64ExtendI32U);
        }
        self.pick(wide, I::I32Sub, I::I64Sub);
        self.op(I::End);
        self.free.extend([(ty, x), (ty, y)]);
    }

    /// What is left after [`Self::floor_div`].
    fn floor_mod(&mut self, wide: bool) {
        let ty = if wide { Type::I64 } else { Type::I32 };
        let [y, rest] = [self.scratch(ty), self.scratch(ty)];
        self.op(I::LocalTee(y));
        self.pick(wide, I::I32RemS, I::I64RemS);
        self.op(I::LocalTee(rest));
        self.op(I::LocalGet(y));
        self.pick(wide, I::I32Const(0), I::I64Const(0));
        self.op(I::LocalGet(rest));
        self.pick(wide, I::I32Const(0), I::I64Const(0));
        self.pick(wide, I::I32Ne, I::I64Ne);
        self.op(I::LocalGet(rest));
        self.op(I::LocalGet(y));
        self.pick(wide, I::I32Xor, I::I64Xor);
        self.pick(wide, I::I32Const(0), I::I64Const(0));
        self.pick(wide, I::I32LtS, I::I64LtS);
        self.op(I::I32And);
        self.op(I::Select);
        self.pick(wide, I::I32Add, I::I64Add);
        self.free.extend([(ty, y), (ty, rest)]);
    }

    /// Drops the bits that an `int` of 8 or 16 bits has no room for.
    fn wrap(&mut self, int: Int) {
        match (int.bits(), int.is_signed()) {
            (8, true) => self.op(I::I32Extend8S),
            (16, true) => self.op(I::I32Extend16S),
            (8 | 16, false) => {
                self.op(I::I32Const(int.max() as i32));
                self.op(I::I32And);
            }
            _ => {}
        }
    }

    pub(super) fn convert(&mut self, from: Scalar, to: Scalar) {
        // A `bool` is 0 or 1, as a `u8` could be.
        let from = if from == Scalar::Bool {
            Scalar::Int(Int::U8)
        } else {
            from
        };
        match (from, to) {
            (Scalar::Int(from), Scalar::Int(to)) => {
                match (from.bits() == 64, to.bits() == 64) {
                    (true, false) => self.op(I::I32WrapI64),
                    (false, true) => {
                        self.pick(from.is_signed(), I::I64ExtendI32U, I::I64ExtendI32S)
                    }
                    _ => {}
                }
                self.wrap(to);
            }
            (Scalar::Int(from), Scalar::Float(to)) => {
                self.op(match (to, from.bits() == 64, from.is_signed()) {
                    (Float::F32, false, false) => I::F32ConvertI32U,
                    (Float::F32, false, true) => I::F32ConvertI32S,
                    (Float::F32, true, false) => I::F32ConvertI64U,
                    (Float::F32, true, true) => I::F32ConvertI64S,
                    (Float::F64, false, false) => I::F64ConvertI32U,
                    (Float::F64, false, true) => I::F64ConvertI32S,
                    (Float::F64, true, false) => I::F64ConvertI64U,
                    (Float::F64, true, true) => I::F64ConvertI64S,
                });
            }
            (Scalar::Float(from), Scalar::Int(to)) => {
                // These clamp to the limits of 32 or 64 bits, and make NaN 0.
                self.op(match (from, to.bits() == 64, to.is_signed()) {
                    (Float::F32, false, false) => I::I32TruncSatF32U,
                    (Float::F32, false, true) => I::I32TruncSatF32S,
                    (Float::F32, true, false) => I::I64TruncSatF32U,
                    (Float::F32, true, true) => I::I64TruncSatF32S,
                    (Float::F64, false, false) => I::I32TruncSatF64U,
                    (Float::F64, false, true) => I::I32TruncSatF64S,
                    (Float::F64, true, false) => I::I64TruncSatF64U,
                    (Float::F64, true, true) => I::I64TruncSatF64S,
                });
                if to.bits() < 32 {
                    self.clamp(to);
                }
            }
            (Scalar::Float(from), Scalar::Float(to)) => match (from, to) {
                (Float::F32, Float::F64) => self.op(I::F64PromoteF32),
                (Float::F64, Float::F32) => self.op(I::F32DemoteF64),
                _ => {}
            },
            _ => unreachable!("only numbers convert"),
        }
    }

    /// Clamps the `i32` on the stack to an `int` of 8 or 16 bits.
    fn clamp(&mut self, int: Int) {
        let signed = int.is_signed();
        let value = self.scratch(Type::I32);
        let limits = [
            (int.max(), if signed { I::I32LtS } else { I::I32LtU }),
            (int.min(), if signed { I::I32GtS } else { I::I32GtU }),
        ];
        for (limit, keep) in limits {
            self.op(I::LocalTee(value));
            self.op(I::I32Const(limit as i32));
            self.op(I::LocalGet(value));
            self.op(I::I32Const(limit as i32));
            self.op(keep);
            self.op(I::Select);
        }
        self.free.push((Type::I32, value));
    }
}

pub(super) fn float_op(op: Op, float: Float) -> I<'static> {
    match (op, float) {
        (Op::Add, Float::F32) => I::F32Add,
        (Op::Add, Float::F64) => I::F64Add,
        (Op::Sub, Float::F32) => I::F32Sub,
        (Op::Sub, Float::F64) => I::F64Sub,
        (Op::Mul, Float::F32) => I::F32Mul,
        (Op::Mul, Float::F64) => I::F64Mul,
        (Op::Div, Float::F32) => I::F32Div,
        (Op::Div, Float::F64) => I::F64Div,
        _ => unreachable!("the checker allows it only on integers"),
    }
}

/// Picks what works on a `ty`. Each pair is for 32 bits and 64 bits.
fn pick(
    ty: Scalar,
    signed: [I<'static>; 2],
    unsigned: [I<'static>; 2],
    float: [I<'static>; 2],
) -> I<'static> {
    let ([narrow, wide], is_wide) = match ty {
        Scalar::Int(int) if int.is_signed() => (signed, int.bits() == 64),
        Scalar::Int(int) => (unsigned, int.bits() == 64),
        Scalar::Bool | Scalar::Address => (unsigned, false),
        Scalar::Float(size) => (float, size == Float::F64),
    };
    if is_wide { wide } else { narrow }
}

/// Compares two values of type `ty`.
pub(super) fn compare(op: CompareOp, ty: Scalar) -> I<'static> {
    match op {
        CompareOp::Eq => pick(
            ty,
            [I::I32Eq, I::I64Eq],
            [I::I32Eq, I::I64Eq],
            [I::F32Eq, I::F64Eq],
        ),
        CompareOp::Ne => pick(
            ty,
            [I::I32Ne, I::I64Ne],
            [I::I32Ne, I::I64Ne],
            [I::F32Ne, I::F64Ne],
        ),
        CompareOp::Lt => pick(
            ty,
            [I::I32LtS, I::I64LtS],
            [I::I32LtU, I::I64LtU],
            [I::F32Lt, I::F64Lt],
        ),
        CompareOp::Le => pick(
            ty,
            [I::I32LeS, I::I64LeS],
            [I::I32LeU, I::I64LeU],
            [I::F32Le, I::F64Le],
        ),
        CompareOp::Gt => pick(
            ty,
            [I::I32GtS, I::I64GtS],
            [I::I32GtU, I::I64GtU],
            [I::F32Gt, I::F64Gt],
        ),
        CompareOp::Ge => pick(
            ty,
            [I::I32GeS, I::I64GeS],
            [I::I32GeU, I::I64GeU],
            [I::F32Ge, I::F64Ge],
        ),
    }
}
