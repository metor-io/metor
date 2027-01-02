//! Emits what calculates with numbers.

use inkwell::values::{BasicValueEnum, FloatValue, IntValue};
use inkwell::{FloatPredicate, IntPredicate};

use super::Result;
use super::emit::Emitter;
use crate::mir::{CompareOp, Op, Scalar};
use crate::types::Int;
use metor_lang_std::Trap;

impl<'ctx> Emitter<'_, 'ctx, '_> {
    pub(super) fn float_op(
        &self,
        op: Op,
        a: FloatValue<'ctx>,
        b: FloatValue<'ctx>,
    ) -> Result<FloatValue<'ctx>> {
        let builder = &self.builder;
        Ok(match op {
            Op::Add => builder.build_float_add(a, b, "")?,
            Op::Sub => builder.build_float_sub(a, b, "")?,
            Op::Mul => builder.build_float_mul(a, b, "")?,
            Op::Div => builder.build_float_div(a, b, "")?,
            _ => unreachable!("the checker allows it only on integers"),
        })
    }

    pub(super) fn int_op(
        &self,
        op: Op,
        int: Int,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>> {
        let builder = &self.builder;
        let ty = a.get_type();
        if let Op::Div | Op::FloorDiv | Op::Mod = op {
            let zero = ty.const_zero();
            let test = builder.build_int_compare(IntPredicate::NE, b, zero, "")?;
            self.stop_unless(test, Trap::DividedByZero)?;
        }
        // LLVM gives a shift by more than this no meaning.
        let most = ty.const_int(u64::from(int.bits()) - 1, false);
        Ok(match op {
            Op::Add => builder.build_int_add(a, b, "")?,
            Op::Sub => builder.build_int_sub(a, b, "")?,
            Op::Mul => builder.build_int_mul(a, b, "")?,
            Op::Div => builder.build_int_signed_div(a, b, "")?,
            Op::FloorDiv => builder.build_int_unsigned_div(a, b, "")?,
            Op::Mod => builder.build_int_unsigned_rem(a, b, "")?,
            Op::And => builder.build_and(a, b, "")?,
            Op::Or => builder.build_or(a, b, "")?,
            Op::Xor => builder.build_xor(a, b, "")?,
            Op::Shl => builder.build_left_shift(a, builder.build_and(b, most, "")?, "")?,
            Op::Shr => {
                let by = builder.build_and(b, most, "")?;
                builder.build_right_shift(a, by, int.is_signed(), "")?
            }
        })
    }

    /// Compares two values of type `ty`.
    pub(super) fn compare(
        &self,
        op: CompareOp,
        ty: Scalar,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
    ) -> Result<IntValue<'ctx>> {
        if let Scalar::Float(_) = ty {
            let op = match op {
                CompareOp::Eq => FloatPredicate::OEQ,
                // Only this is true of NaN.
                CompareOp::Ne => FloatPredicate::UNE,
                CompareOp::Lt => FloatPredicate::OLT,
                CompareOp::Le => FloatPredicate::OLE,
                CompareOp::Gt => FloatPredicate::OGT,
                CompareOp::Ge => FloatPredicate::OGE,
            };
            let (a, b) = (a.into_float_value(), b.into_float_value());
            return Ok(self.builder.build_float_compare(op, a, b, "")?);
        }
        let is_signed = matches!(ty, Scalar::Int(int) if int.is_signed());
        let op = match (op, is_signed) {
            (CompareOp::Eq, _) => IntPredicate::EQ,
            (CompareOp::Ne, _) => IntPredicate::NE,
            (CompareOp::Lt, true) => IntPredicate::SLT,
            (CompareOp::Lt, false) => IntPredicate::ULT,
            (CompareOp::Le, true) => IntPredicate::SLE,
            (CompareOp::Le, false) => IntPredicate::ULE,
            (CompareOp::Gt, true) => IntPredicate::SGT,
            (CompareOp::Gt, false) => IntPredicate::UGT,
            (CompareOp::Ge, true) => IntPredicate::SGE,
            (CompareOp::Ge, false) => IntPredicate::UGE,
        };
        let (a, b) = (a.into_int_value(), b.into_int_value());
        Ok(self.builder.build_int_compare(op, a, b, "")?)
    }

    pub(super) fn convert(
        &self,
        value: BasicValueEnum<'ctx>,
        from: Scalar,
        to: Scalar,
    ) -> Result<BasicValueEnum<'ctx>> {
        let (builder, ty) = (&self.builder, self.backend.scalar(to));
        let is_signed = |scalar| matches!(scalar, Scalar::Int(int) if int.is_signed());
        Ok(match (from, to) {
            (Scalar::Float(_), Scalar::Float(_)) => builder
                .build_float_cast(value.into_float_value(), ty.into_float_type(), "")?
                .into(),
            (Scalar::Float(_), _) => {
                // These clamp to the limits, and make NaN 0.
                let name = match is_signed(to) {
                    true => "llvm.fptosi.sat",
                    false => "llvm.fptoui.sat",
                };
                self.intrinsic(name, &[ty, value.get_type()], &[value.into()])?
            }
            (_, Scalar::Float(_)) => {
                let (value, ty) = (value.into_int_value(), ty.into_float_type());
                match is_signed(from) {
                    true => builder.build_signed_int_to_float(value, ty, "")?,
                    false => builder.build_unsigned_int_to_float(value, ty, "")?,
                }
                .into()
            }
            _ => {
                let (value, ty) = (value.into_int_value(), ty.into_int_type());
                builder
                    .build_int_cast_sign_flag(value, ty, is_signed(from), "")?
                    .into()
            }
        })
    }
}
