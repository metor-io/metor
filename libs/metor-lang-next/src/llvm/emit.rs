//! Emits one function's statements, places, and expressions.

use inkwell::IntPredicate;
use inkwell::attributes::AttributeLoc;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::intrinsics::Intrinsic;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValueEnum, FunctionValue, IntValue, PointerValue,
};

use super::{Backend, Result};
use crate::mir::{Expr, ExprKind, Function, Home, Local, LocalId, Place, Scalar, Stmt, calls};
use crate::types::{Instance, size};
use metor_lang_std::Trap;

pub(super) struct Emitter<'a, 'ctx, 'db> {
    pub(super) backend: &'a mut Backend<'ctx, 'db>,
    pub(super) builder: Builder<'ctx>,
    value: FunctionValue<'ctx>,
    locals: &'a [Local],
    /// Where each local is, or the address that it has.
    slots: Vec<PointerValue<'ctx>>,
    /// Where `continue` and `break` go in each loop around this.
    loops: Vec<[BasicBlock<'ctx>; 2]>,
}

impl<'ctx, 'db> Backend<'ctx, 'db> {
    /// Gives a function its body.
    pub(super) fn emit(
        &mut self,
        value: FunctionValue<'ctx>,
        function: &Function<'db>,
    ) -> Result<()> {
        let builder = self.context.create_builder();
        builder.position_at_end(self.context.append_basic_block(value, ""));
        let mut emitter = Emitter {
            backend: self,
            builder,
            value,
            locals: &function.locals,
            slots: Vec::with_capacity(function.locals.len()),
            loops: Vec::new(),
        };
        for local in &function.locals {
            let slot = emitter.slot(local.home)?;
            emitter.slots.push(slot);
        }
        emitter.check_stack(function)?;
        let first = 1 + usize::from(function.result.is_some());
        let params = value.get_param_iter().skip(first);
        for (local, param) in params.enumerate() {
            let scalar = function.locals[local].home.scalar();
            let scalar = scalar.unwrap_or(Scalar::Address);
            emitter.store(scalar, emitter.slots[local], param)?;
        }
        emitter.block(&function.body)?;
        match function.result {
            // Every path returned already.
            Some(_) => emitter.builder.build_unreachable()?,
            None => emitter.stop(0)?,
        };
        Ok(())
    }
}

impl<'ctx, 'db> Emitter<'_, 'ctx, 'db> {
    fn slot(&self, home: Home) -> Result<PointerValue<'ctx>> {
        let size = match home {
            Home::Register(scalar) => {
                let ty = self.backend.stored(scalar);
                return Ok(self.builder.build_alloca(ty, "")?);
            }
            Home::Pointer => return Ok(self.builder.build_alloca(self.backend.pointer, "")?),
            Home::Memory(size) => size,
        };
        let bytes = self.backend.int(8).array_type(size.size);
        let slot = self.builder.build_alloca(bytes, "")?;
        let instruction = slot.as_instruction().expect("it was just built");
        instruction.set_alignment(size.align).map_err(super::llvm)?;
        Ok(slot)
    }

    /// Stops unless there is room for the function's locals. One that has none in memory,
    /// and calls nothing, needs next to nothing.
    fn check_stack(&self, function: &Function<'_>) -> Result<()> {
        let sizes = function.locals.iter().map(|local| match local.home {
            Home::Memory(size) => u64::from(size.size),
            _ => 0,
        });
        let frame: u64 = sizes.sum();
        if frame == 0 && calls(&function.body).is_empty() {
            return Ok(());
        }
        let size = self.backend.size;
        let level = self.backend.int(32).const_zero();
        let pointer = self.backend.pointer.as_basic_type_enum();
        let here = self.intrinsic("llvm.frameaddress", &[pointer], &[level.into()])?;
        let here = here.into_pointer_value();
        let here = self.builder.build_ptr_to_int(here, size, "")?;
        let context = self.context();
        let limit = self.builder.build_load(size, context, "")?;
        // The stack can be past the limit already, and then this is less than 0.
        let room = self
            .builder
            .build_int_sub(here, limit.into_int_value(), "")?;
        let frame = size.const_int(frame, false);
        let fits = self
            .builder
            .build_int_compare(IntPredicate::SGE, room, frame, "")?;
        self.stop_unless(fits, Trap::StackOverflow)
    }

    /// The function's [`Context`](metor_lang_std::Context).
    fn context(&self) -> PointerValue<'ctx> {
        let param = self.value.get_nth_param(0);
        param.expect("every function has one").into_pointer_value()
    }

    fn new_block(&self) -> BasicBlock<'ctx> {
        self.backend.context.append_basic_block(self.value, "")
    }

    /// Goes to `block`, and then emits what comes `next`.
    fn jump(&self, block: BasicBlock<'ctx>, next: BasicBlock<'ctx>) -> Result<()> {
        self.builder.build_unconditional_branch(block)?;
        self.builder.position_at_end(next);
        Ok(())
    }

    /// Returns this status.
    fn stop(&self, status: i32) -> Result<inkwell::values::InstructionValue<'ctx>> {
        let status = self.backend.int(32).const_int(status as u64, false);
        Ok(self.builder.build_return(Some(&status))?)
    }

    pub(super) fn stop_unless(&self, test: IntValue<'ctx>, trap: Trap) -> Result<()> {
        let [go, stop] = [self.new_block(), self.new_block()];
        self.builder.build_conditional_branch(test, go, stop)?;
        self.builder.position_at_end(stop);
        self.stop(trap as i32)?;
        self.builder.position_at_end(go);
        Ok(())
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) -> Result<()> {
        for stmt in stmts {
            self.stmt(stmt)?;
        }
        Ok(())
    }

    fn stmt(&mut self, stmt: &Stmt<'db>) -> Result<()> {
        match stmt {
            Stmt::Set(to, value, _) => {
                let to = self.address(to)?;
                let of = self.expr(value)?;
                self.store(value.ty, to, of)?;
            }
            // Whatever is there can stay until something is put over it.
            Stmt::New(..) => {}
            Stmt::Copy {
                to,
                from,
                ty,
                size: bytes,
                count,
                ..
            } => {
                let align = size(self.backend.db, *ty).align;
                let (to, from) = (self.address(to)?, self.address(from)?);
                let bytes = self.backend.size.const_int((*bytes).into(), false);
                match count {
                    Some(count) => {
                        let count = self.index(*count)?;
                        let bytes = self.builder.build_int_mul(bytes, count, "")?;
                        self.builder.build_memmove(to, align, from, align, bytes)
                    }
                    None => self.builder.build_memcpy(to, align, from, align, bytes),
                }
                .map_err(super::llvm)?;
            }
            Stmt::Borrow { to, place, .. } => {
                let place = self.address(place)?;
                self.store(Scalar::Address, self.slots[*to], place.into())?;
            }
            Stmt::Open(to, from, _) => {
                let from = self.address(from)?;
                let address = self.load(Scalar::Address, from)?;
                self.store(Scalar::Address, self.slots[*to], address)?;
            }
            Stmt::Check(test) => {
                let test = self.expr(test)?.into_int_value();
                self.stop_unless(test, Trap::OutOfRange)?;
            }
            Stmt::Null(to) => {
                let null = self.backend.pointer.const_null();
                self.store(Scalar::Address, self.slots[*to], null.into())?;
            }
            Stmt::Call {
                to, callee, args, ..
            } => match callee.external(self.backend.db) {
                Some(name) => self.call_extern(&name, *to, args)?,
                None => self.call(*callee, *to, args)?,
            },
            Stmt::If {
                test,
                then,
                or_else,
            } => {
                let test = self.expr(test)?.into_int_value();
                let [yes, no, after] = [self.new_block(), self.new_block(), self.new_block()];
                self.builder.build_conditional_branch(test, yes, no)?;
                self.builder.position_at_end(yes);
                self.block(then)?;
                self.jump(after, no)?;
                self.block(or_else)?;
                self.jump(after, after)?;
            }
            Stmt::Loop(body) => {
                let [start, after] = [self.new_block(), self.new_block()];
                self.jump(start, start)?;
                self.loops.push([start, after]);
                self.block(body)?;
                self.loops.pop();
                self.jump(start, after)?;
            }
            // Nothing reaches what comes after these, but it has to be in some block.
            Stmt::Break(out) => self.jump(self.around(*out)[1], self.new_block())?,
            Stmt::Continue(out) => self.jump(self.around(*out)[0], self.new_block())?,
            Stmt::Return(value, _) => {
                if let Some(value) = value {
                    let out = self.value.get_nth_param(1).expect("it has a result");
                    let result = self.expr(value)?;
                    self.store(value.ty, out.into_pointer_value(), result)?;
                }
                self.stop(0)?;
                self.builder.position_at_end(self.new_block());
            }
        }
        Ok(())
    }

    /// The loop that is `out` loops around this one.
    fn around(&self, out: u32) -> [BasicBlock<'ctx>; 2] {
        let mut loops = self.loops.iter().rev();
        *loops
            .nth(out as usize)
            .expect("the checker allows it only in a loop")
    }

    fn call(
        &mut self,
        callee: Instance<'db>,
        to: Option<LocalId>,
        args: &[Expr<'db>],
    ) -> Result<()> {
        let function = self.backend.function(callee);
        let mut passed: Vec<BasicMetadataValueEnum<'ctx>> = vec![self.context().into()];
        passed.extend(to.map(|to| BasicMetadataValueEnum::from(self.slots[to])));
        let first = passed.len();
        for arg in args {
            passed.push(self.expr(arg)?.into());
        }
        let call = self.builder.build_call(function, &passed, "")?;
        for (i, arg) in args.iter().enumerate() {
            if let Some(attribute) = self.backend.extension(arg.ty) {
                call.add_attribute(AttributeLoc::Param((first + i) as u32), attribute);
            }
        }
        let status = call.try_as_basic_value().unwrap_basic().into_int_value();
        let ran = self.backend.int(32).const_zero();
        let ran = self
            .builder
            .build_int_compare(IntPredicate::EQ, status, ran, "")?;
        let [go, stop] = [self.new_block(), self.new_block()];
        self.builder.build_conditional_branch(ran, go, stop)?;
        self.builder.position_at_end(stop);
        self.builder.build_return(Some(&status))?;
        self.builder.position_at_end(go);
        Ok(())
    }

    /// Calls a C function, which has a result of its own and cannot stop this.
    fn call_extern(&mut self, name: &str, to: Option<LocalId>, args: &[Expr<'db>]) -> Result<()> {
        let scalars = args.iter().map(|arg| self.backend.scalar(arg.ty).into());
        let types: Vec<BasicMetadataTypeEnum<'ctx>> = scalars.collect();
        let result = to.map(|to| (to, self.locals[to].home.scalar().expect("no C one lends")));
        let ty = match result {
            Some((_, scalar)) => self.backend.scalar(scalar).fn_type(&types, false),
            None => self.backend.context.void_type().fn_type(&types, false),
        };
        let mut passed: Vec<BasicMetadataValueEnum<'ctx>> = Vec::with_capacity(args.len());
        for arg in args {
            passed.push(self.expr(arg)?.into());
        }
        // Each size of a matrix has an instance of its own, and all have one function.
        let module = &self.backend.module;
        let function = module.get_function(name);
        let function = function.unwrap_or_else(|| module.add_function(name, ty, None));
        let function = function.as_global_value().as_pointer_value();
        let call = self
            .builder
            .build_indirect_call(ty, function, &passed, "")?;
        call.add_attribute(AttributeLoc::Function, self.backend.attribute("nounwind"));
        for (i, arg) in args.iter().enumerate() {
            if let Some(attribute) = self.backend.extension(arg.ty) {
                call.add_attribute(AttributeLoc::Param(i as u32), attribute);
            }
        }
        if let Some((to, scalar)) = result {
            if let Some(attribute) = self.backend.extension(scalar) {
                call.add_attribute(AttributeLoc::Return, attribute);
            }
            let value = call.try_as_basic_value().unwrap_basic();
            self.store(scalar, self.slots[to], value)?;
        }
        Ok(())
    }

    fn address(&self, place: &Place<'db>) -> Result<PointerValue<'ctx>> {
        let mut at = self.slots[place.local];
        if self.locals[place.local].is_pointer() {
            at = self.load(Scalar::Address, at)?.into_pointer_value();
        }
        if place.offset > 0 {
            let offset = self.backend.size.const_int(place.offset.into(), false);
            at = self.offset(at, offset)?;
        }
        for (index, size) in &place.indices {
            let size = self.backend.size.const_int((*size).into(), false);
            let index = self.index(*index)?;
            let offset = self.builder.build_int_mul(index, size, "")?;
            at = self.offset(at, offset)?;
        }
        Ok(at)
    }

    fn offset(&self, at: PointerValue<'ctx>, by: IntValue<'ctx>) -> Result<PointerValue<'ctx>> {
        let byte = self.backend.int(8);
        // SAFETY: this only builds the instruction, which has a meaning for every `by`.
        Ok(unsafe { self.builder.build_gep(byte, at, &[by], "")? })
    }

    /// The integer in a register, as wide as an address. It is never less than 0.
    fn index(&self, local: LocalId) -> Result<IntValue<'ctx>> {
        let scalar = self.locals[local].home.scalar().expect("it is an integer");
        let index = self.load(scalar, self.slots[local])?.into_int_value();
        let size = self.backend.size;
        Ok(self
            .builder
            .build_int_z_extend_or_bit_cast(index, size, "")?)
    }

    fn load(&self, ty: Scalar, at: PointerValue<'ctx>) -> Result<BasicValueEnum<'ctx>> {
        load(self.backend, &self.builder, ty, at)
    }

    fn store(
        &self,
        ty: Scalar,
        at: PointerValue<'ctx>,
        mut value: BasicValueEnum<'ctx>,
    ) -> Result<()> {
        if ty == Scalar::Bool {
            let (byte, bit) = (self.backend.int(8), value.into_int_value());
            value = self.builder.build_int_z_extend(bit, byte, "")?.into();
        }
        self.builder.build_store(at, value)?;
        Ok(())
    }

    /// Calls a function that LLVM has.
    pub(super) fn intrinsic(
        &self,
        name: &str,
        types: &[BasicTypeEnum<'ctx>],
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>> {
        let intrinsic = Intrinsic::find(name).expect("LLVM has it");
        let function = intrinsic.get_declaration(&self.backend.module, types);
        let function = function.expect("the types suit it");
        let call = self.builder.build_call(function, args, "")?;
        Ok(call.try_as_basic_value().unwrap_basic())
    }

    pub(super) fn expr(&mut self, e: &Expr<'db>) -> Result<BasicValueEnum<'ctx>> {
        let ty = self.backend.scalar(e.ty);
        Ok(match &e.kind {
            ExprKind::Int(value) => {
                let ty = ty.into_int_type();
                let mask = u64::MAX >> (64 - ty.get_bit_width());
                ty.const_int(*value as u64 & mask, false).into()
            }
            ExprKind::Float(value) => ty.into_float_type().const_float(value.0).into(),
            ExprKind::Bool(value) => ty.into_int_type().const_int((*value).into(), false).into(),
            ExprKind::Bytes(bytes) => self.backend.text(bytes).into(),
            ExprKind::Load(place, _) => {
                let at = self.address(place)?;
                self.load(e.ty, at)?
            }
            ExprKind::Pointer(place, _) => self.address(place)?.into(),
            ExprKind::NotNull(local) => {
                let address = self.load(Scalar::Address, self.slots[*local])?;
                let address = address.into_pointer_value();
                self.builder.build_is_not_null(address, "")?.into()
            }
            ExprKind::Neg(a) => {
                let a = self.expr(a)?.into_float_value();
                self.builder.build_float_neg(a, "")?.into()
            }
            ExprKind::Sqrt(a) => {
                let a = self.expr(a)?;
                self.intrinsic("llvm.sqrt", &[ty], &[a.into()])?
            }
            ExprKind::Not(a) => {
                let a = self.expr(a)?.into_int_value();
                self.builder.build_not(a, "")?.into()
            }
            ExprKind::Binary(op, sides) => {
                let [a, b] = &**sides;
                let (a, b) = (self.expr(a)?, self.expr(b)?);
                match e.ty {
                    Scalar::Int(int) => self
                        .int_op(*op, int, a.into_int_value(), b.into_int_value())?
                        .into(),
                    _ => self
                        .float_op(*op, a.into_float_value(), b.into_float_value())?
                        .into(),
                }
            }
            ExprKind::Compare(op, sides) => {
                let [a, b] = &**sides;
                let (left, right) = (self.expr(a)?, self.expr(b)?);
                self.compare(*op, a.ty, left, right)?.into()
            }
            ExprKind::If(parts) => {
                let [test, a, b] = &**parts;
                let test = self.expr(test)?.into_int_value();
                let [yes, no, after] = [self.new_block(), self.new_block(), self.new_block()];
                self.builder.build_conditional_branch(test, yes, no)?;
                // Working either out can end in another block.
                let end = |l: &Self| l.builder.get_insert_block().expect("it is in one");
                self.builder.position_at_end(yes);
                let a = self.expr(a)?;
                let after_a = end(self);
                self.jump(after, no)?;
                let b = self.expr(b)?;
                let after_b = end(self);
                self.jump(after, after)?;
                let either = self.builder.build_phi(ty, "")?;
                either.add_incoming(&[(&a, after_a), (&b, after_b)]);
                either.as_basic_value()
            }
            ExprKind::Convert(a) => {
                let value = self.expr(a)?;
                self.convert(value, a.ty, e.ty)?
            }
        })
    }
}

/// Reads a scalar from memory.
pub(super) fn load<'ctx>(
    backend: &Backend<'ctx, '_>,
    builder: &Builder<'ctx>,
    ty: Scalar,
    at: PointerValue<'ctx>,
) -> Result<BasicValueEnum<'ctx>> {
    let value = builder.build_load(backend.stored(ty), at, "")?;
    if ty != Scalar::Bool {
        return Ok(value);
    }
    let bit = backend.context.bool_type();
    let value = builder.build_int_truncate(value.into_int_value(), bit, "")?;
    Ok(value.into())
}
