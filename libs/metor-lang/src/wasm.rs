//! Emits one function's WASM.
//!
//! Scalars live in WASM locals. Everything else lives in linear memory, in a
//! stack frame that grows down from the stack's top.
//!
//! Calls are left as gaps for the linker, so a function's code does not depend
//! on where any other function ends up.

use salsa::{Database, SalsaValue};
use wasm_encoder::{BlockType, Encode, Instruction as I, MemArg, ValType};

use crate::db::Instance;
use crate::entry::record;
use crate::lower::{default_fields, default_memory, default_params, lower};
use crate::mir::{Arg, Callee, Expr, ExprKind, Function, Local, Op, Place, Scalar, Site, Stmt};
use crate::syntax::CompareOp;
use crate::types::{Float, Int};

/// The global that holds the stack pointer.
pub(crate) const STACK_POINTER: u32 = 0;
/// Bytes of linear-memory stack.
pub(crate) const STACK_SIZE: u32 = 64 * 1024;
/// Guard region at the bottom of linear memory (address 0 represents `None`).
pub(crate) const STACK_GUARD: u32 = 16;
/// Where the log is, right above the stack.
pub(crate) const LOG: u32 = STACK_SIZE;
/// Every stack frame is aligned to 16 bytes; individual locals within a frame
/// are placed at their own natural alignment.
const FRAME_ALIGN: u32 = 16;
/// Copies up to this many bytes are written out as loads and stores.
const MAX_INLINE_COPY: u32 = 128;

/// One function's code, before it is placed in a module.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Code<'db> {
    pub params: Vec<Type>,
    pub result: Option<Type>,
    /// Locals after the parameters.
    pub locals: Vec<Type>,
    /// Bytes of stack that it needs, without what it calls.
    pub frame: u32,
    /// Instructions, with [`CALL_GAP`] bytes left after each `call` opcode.
    pub bytes: Vec<u8>,
    /// Where each gap is, and which function goes there.
    pub calls: Vec<(usize, Callee<'db>)>,
    /// Where the gap for each log site's index is.
    pub sites: Vec<(usize, Site)>,
    /// Where the gap for each constant's address is.
    pub data: Vec<(usize, Vec<u8>)>,
}

/// The longest a function's or a log site's index, or an address, can be.
pub(crate) const CALL_GAP: usize = 5;

/// A WASM value type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Type {
    I32,
    I64,
    F32,
    F64,
    /// Only libraries use it.
    V128,
}

impl From<Type> for ValType {
    fn from(ty: Type) -> ValType {
        match ty {
            Type::I32 => ValType::I32,
            Type::I64 => ValType::I64,
            Type::F32 => ValType::F32,
            Type::F64 => ValType::F64,
            Type::V128 => ValType::V128,
        }
    }
}

impl From<Scalar> for Type {
    fn from(scalar: Scalar) -> Type {
        match scalar {
            Scalar::Int(int) if int.bits() == 64 => Type::I64,
            Scalar::Int(_) | Scalar::Bool | Scalar::Address => Type::I32,
            Scalar::Float(Float::F32) => Type::F32,
            Scalar::Float(Float::F64) => Type::F64,
        }
    }
}

#[salsa::tracked]
pub(crate) fn code<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Code<'db> {
    emit(&lower(db, instance).function)
}

#[salsa::tracked]
pub(crate) fn default_fields_code<'db>(db: &'db dyn Database, class: Instance<'db>) -> Code<'db> {
    emit(default_fields(db, class))
}

#[salsa::tracked]
pub(crate) fn default_params_code<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
) -> Code<'db> {
    emit(default_params(db, instance))
}

#[salsa::tracked]
pub(crate) fn default_memory_code<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
) -> Code<'db> {
    emit(&default_memory(db, instance).function)
}

pub(crate) fn record_code<'db>() -> Code<'db> {
    emit(&record())
}

/// Where a MIR local lives.
#[derive(Clone, Copy)]
enum Home {
    /// A WASM local holding a scalar or an address.
    Local(u32),
    /// An offset into the frame.
    Frame(u32),
}

/// Active stack frame allocation for the function being emitted.
#[derive(Clone, Copy)]
struct Frame {
    /// WASM local holding the frame base pointer.
    local: u32,
    /// Frame size in bytes.
    size: u32,
}

/// Dynamic base address cached in a scratch local for repeated field/byte accesses.
#[derive(Clone, Copy)]
struct SavedAddress {
    local: u32,
    offset: u32,
}

struct Emitter<'a, 'db> {
    function: &'a Function<'db>,
    homes: Vec<Home>,
    locals: Vec<Type>,
    /// Scratch locals not in use.
    free: Vec<(Type, u32)>,
    frame: Option<Frame>,
    bytes: Vec<u8>,
    calls: Vec<(usize, Callee<'db>)>,
    sites: Vec<(usize, Site)>,
    data: Vec<(usize, Vec<u8>)>,
    /// How many blocks are open.
    depth: u32,
    /// The depth inside each enclosing loop.
    loops: Vec<u32>,
}

pub(crate) fn local_type(local: &Local) -> Type {
    match local {
        Local::Scalar(scalar) => Type::from(*scalar),
        _ => Type::I32,
    }
}

pub(crate) fn emit<'db>(function: &Function<'db>) -> Code<'db> {
    let ty = local_type;
    let params: Vec<Type> = function.locals[..function.param_count]
        .iter()
        .map(ty)
        .collect();
    let mut locals = Vec::new();
    let mut frame = 0_u32;
    let mut homes = Vec::with_capacity(function.locals.len());
    for (i, local) in function.locals.iter().enumerate() {
        homes.push(match local {
            _ if i < function.param_count => Home::Local(i as u32),
            Local::Memory { size, align } => {
                let at = frame
                    .checked_next_multiple_of(*align)
                    .expect("stack frame alignment overflow");
                frame = at.checked_add(*size).expect("stack frame size overflow");
                Home::Frame(at)
            }
            local => {
                locals.push(ty(local));
                Home::Local((params.len() + locals.len() - 1) as u32)
            }
        });
    }
    let mut emitter = Emitter {
        function,
        homes,
        locals,
        free: Vec::new(),
        frame: None,
        bytes: Vec::new(),
        calls: Vec::new(),
        sites: Vec::new(),
        data: Vec::new(),
        depth: 0,
        loops: Vec::new(),
    };
    if frame > 0 {
        emitter.enter(
            frame
                .checked_next_multiple_of(FRAME_ALIGN)
                .expect("stack frame alignment overflow"),
        );
    }
    emitter.block(&function.body);
    // A function whose every path returns still has to look like it ends.
    match function.result {
        Some(_) => emitter.op(I::Unreachable),
        None => emitter.leave(),
    }
    emitter.op(I::End);
    Code {
        params,
        result: function.result.map(Type::from),
        locals: emitter.locals,
        frame: emitter.frame.map_or(0, |frame| frame.size),
        bytes: emitter.bytes,
        calls: emitter.calls,
        sites: emitter.sites,
        data: emitter.data,
    }
}

fn mem_arg(offset: u32, size: u32) -> MemArg {
    MemArg {
        offset: offset.into(),
        align: size.trailing_zeros(),
        memory_index: 0,
    }
}

impl<'db> Emitter<'_, 'db> {
    fn op(&mut self, instruction: I<'_>) {
        instruction.encode(&mut self.bytes);
    }

    /// Emits an instruction whose operand, a 0 for now, the linker fills in.
    fn gap(&mut self, instruction: I<'_>) -> usize {
        self.op(instruction);
        self.bytes.pop();
        self.bytes.extend([0; CALL_GAP]);
        self.bytes.len() - CALL_GAP
    }

    fn scratch(&mut self, ty: Type) -> u32 {
        if let Some(i) = self.free.iter().position(|(free, _)| *free == ty) {
            return self.free.swap_remove(i).1;
        }
        self.locals.push(ty);
        (self.function.param_count + self.locals.len() - 1) as u32
    }

    fn release(&mut self, ty: Type, local: u32) {
        self.free.push((ty, local));
    }

    /// Traps if the `i32` on the stack is not zero.
    fn trap_if(&mut self) {
        self.op(I::If(BlockType::Empty));
        self.op(I::Unreachable);
        self.op(I::End);
    }

    /// Reserves a frame, trapping if the stack is full.
    fn enter(&mut self, size: u32) {
        let local = self.scratch(Type::I32);
        self.op(I::GlobalGet(STACK_POINTER));
        self.op(I::I32Const(size.saturating_add(STACK_GUARD).cast_signed()));
        self.op(I::I32LtU);
        self.trap_if();
        self.op(I::GlobalGet(STACK_POINTER));
        self.op(I::I32Const(size.cast_signed()));
        self.op(I::I32Sub);
        self.op(I::LocalTee(local));
        self.op(I::GlobalSet(STACK_POINTER));
        self.frame = Some(Frame { local, size });
    }

    fn leave(&mut self) {
        if let Some(frame) = self.frame {
            self.op(I::LocalGet(frame.local));
            self.op(I::I32Const(frame.size.cast_signed()));
            self.op(I::I32Add);
            self.op(I::GlobalSet(STACK_POINTER));
        }
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) {
        for stmt in stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &Stmt<'db>) {
        match stmt {
            Stmt::Assign(place, value) => match self.scalar_home(place) {
                Some(local) => {
                    self.expr(value);
                    self.op(I::LocalSet(local));
                }
                None => {
                    let offset = self.address(place);
                    self.expr(value);
                    self.store(value.ty, offset);
                }
            },
            Stmt::Copy { to, from, size } => self.copy(to, from, *size),
            Stmt::Zero { at: place, size } => {
                // Padding is under 8 bytes, or within a few of it.
                let start = self.save_address(place);
                for i in 0..*size {
                    let offset = self.push_saved_address(start, place);
                    self.op(I::I32Const(0));
                    self.op(I::I32Store8(mem_arg(offset + i, 1)));
                }
                self.release_address(start);
            }
            Stmt::Move { to, from, size } => {
                self.push_address(to);
                self.push_address(from);
                self.expr(size);
                self.op(I::MemoryCopy {
                    src_mem: 0,
                    dst_mem: 0,
                });
            }
            Stmt::Point { to, address } => {
                self.expr(address);
                let Home::Local(local) = self.homes[*to as usize] else {
                    unreachable!("`Stmt::Point` targets a pointer local");
                };
                self.op(I::LocalSet(local));
            }
            Stmt::Assert(test) => {
                self.expr(test);
                self.op(I::I32Eqz);
                self.trap_if();
            }
            Stmt::Call { to, callee, args } => {
                let result = to.as_ref().map(|to| (to, self.scalar_home(to)));
                if let Some((to, None)) = result {
                    self.push_address(to);
                }
                if *callee == Callee::Record {
                    self.op(I::I32Const(LOG.cast_signed()));
                }
                for arg in args {
                    self.arg(arg);
                }
                let gap = self.gap(I::Call(0));
                self.calls.push((gap, *callee));
                if let Some((_, Some(local))) = result {
                    self.op(I::LocalSet(local));
                }
            }
            Stmt::If { test, then, orelse } => {
                self.expr(test);
                if then.is_empty() {
                    if orelse.is_empty() {
                        // The test can still trap.
                        return self.op(I::Drop);
                    }
                    // A lone `else` reads better as an `if not`.
                    self.op(I::I32Eqz);
                }
                self.op(I::If(BlockType::Empty));
                self.depth += 1;
                if then.is_empty() {
                    self.block(orelse);
                } else {
                    self.block(then);
                    if !orelse.is_empty() {
                        self.op(I::Else);
                        self.block(orelse);
                    }
                }
                self.depth -= 1;
                self.op(I::End);
            }
            Stmt::Loop(body) => {
                self.op(I::Block(BlockType::Empty));
                self.op(I::Loop(BlockType::Empty));
                self.depth += 2;
                self.loops.push(self.depth);
                self.block(body);
                self.op(I::Br(0));
                self.loops.pop();
                self.depth -= 2;
                self.op(I::End);
                self.op(I::End);
            }
            Stmt::Note(_) => {}
            Stmt::Break => self.branch(1),
            Stmt::Continue => self.branch(0),
            Stmt::Return(value) => {
                if let Some(value) = value {
                    self.expr(value);
                }
                self.leave();
                self.op(I::Return);
            }
        }
    }

    /// Branches to the innermost loop, or the block `out` levels outside it.
    fn branch(&mut self, out: u32) {
        let inside = self
            .loops
            .last()
            .copied()
            .expect("lowering refuses `break`/`continue` outside loops");
        self.op(I::Br(self.depth - inside + out));
    }

    /// The WASM local that is `place`, if it is not in memory.
    fn scalar_home(&self, place: &Place) -> Option<u32> {
        let local = place.local as usize;
        match (self.function.locals[local], self.homes[local]) {
            (Local::Scalar(_), Home::Local(local)) => Some(local),
            _ => None,
        }
    }

    /// Pushes an address, returning the offset still to add to it.
    fn address(&mut self, place: &Place) -> u32 {
        let offset = match self.homes[place.local as usize] {
            Home::Local(local) => {
                self.op(I::LocalGet(local));
                place.offset
            }
            Home::Frame(offset) => {
                let frame = self.frame.expect("a local in memory needs a frame");
                self.op(I::LocalGet(frame.local));
                offset + place.offset
            }
        };
        for index in &place.indices {
            let local = self.scratch(Type::I32);
            self.expr(&index.index);
            if let Some(len) = &index.len {
                self.op(I::LocalTee(local));
                self.expr(len);
                self.op(I::I32GeU);
                self.trap_if();
                self.op(I::LocalGet(local));
            }
            if index.stride != 1 {
                self.op(I::I32Const(index.stride.cast_signed()));
                self.op(I::I32Mul);
            }
            self.op(I::I32Add);
            self.release(Type::I32, local);
        }
        offset
    }

    /// Saves the dynamic base address of `place` in a scratch local so repeated
    /// accesses compute indices only once. Call [`push_saved_address`](Self::push_saved_address)
    /// to push the address and [`release_address`](Self::release_address) when done.
    fn save_address(&mut self, place: &Place) -> Option<SavedAddress> {
        if place.indices.is_empty() {
            return None;
        }
        let offset = self.address(place);
        let local = self.scratch(Type::I32);
        self.op(I::LocalSet(local));
        Some(SavedAddress { local, offset })
    }

    fn push_saved_address(&mut self, start: Option<SavedAddress>, place: &Place) -> u32 {
        let Some(saved) = start else {
            return self.address(place);
        };
        self.op(I::LocalGet(saved.local));
        saved.offset
    }

    fn release_address(&mut self, start: Option<SavedAddress>) {
        if let Some(saved) = start {
            self.release(Type::I32, saved.local);
        }
    }

    fn push_address(&mut self, place: &Place) {
        let offset = self.address(place);
        if offset > 0 {
            self.op(I::I32Const(offset.cast_signed()));
            self.op(I::I32Add);
        }
    }

    fn arg(&mut self, arg: &Arg) {
        match arg {
            Arg::Value(value) => self.expr(value),
            Arg::Address(place) => self.push_address(place),
            Arg::Optional { place, tag } => {
                let payload = self.scratch(Type::I32);
                self.push_address(place);
                self.op(I::LocalTee(payload));
                self.op(I::I32Const(0));
                self.op(I::LocalGet(payload));
                self.op(I::I32Load8U(mem_arg(*tag, 1)));
                self.op(I::Select);
                self.release(Type::I32, payload);
            }
            Arg::Pointer(local) => self.pointer(*local),
            Arg::Null => self.op(I::I32Const(0)),
            Arg::Site(site) => {
                let gap = self.gap(I::I32Const(0));
                self.sites.push((gap, site.clone()));
            }
        }
    }

    fn pointer(&mut self, local: u32) {
        match self.homes[local as usize] {
            Home::Local(local) => self.op(I::LocalGet(local)),
            Home::Frame(_) => self.push_address(&Place::local(local)),
        }
    }

    fn copy(&mut self, to: &Place, from: &Place, size: u32) {
        if size > MAX_INLINE_COPY {
            self.push_address(to);
            self.push_address(from);
            self.op(I::I32Const(size.cast_signed()));
            self.op(I::MemoryCopy {
                src_mem: 0,
                dst_mem: 0,
            });
            return;
        }
        let starts = [self.save_address(to), self.save_address(from)];
        let mut done = 0;
        while done < size {
            let left = size - done;
            let step = [8, 4, 2, 1].into_iter().find(|step| *step <= left);
            let step = step.expect("something is left to copy");
            let to_offset = self.push_saved_address(starts[0], to) + done;
            let from_offset = self.push_saved_address(starts[1], from) + done;
            // Claim no alignment: only the whole value has a known one.
            let (to, from) = (mem_arg(to_offset, 1), mem_arg(from_offset, 1));
            let (load, store) = match step {
                8 => (I::I64Load(from), I::I64Store(to)),
                4 => (I::I32Load(from), I::I32Store(to)),
                2 => (I::I32Load16U(from), I::I32Store16(to)),
                _ => (I::I32Load8U(from), I::I32Store8(to)),
            };
            self.op(load);
            self.op(store);
            done += step;
        }
        for start in starts {
            self.release_address(start);
        }
    }

    fn load(&mut self, ty: Scalar, offset: u32) {
        match ty {
            Scalar::Bool => {
                self.op(I::I32Load8U(mem_arg(offset, 1)));
                self.op(I::I32Const(0));
                self.op(I::I32Ne);
            }
            Scalar::Int(Int::U8) => self.op(I::I32Load8U(mem_arg(offset, 1))),
            Scalar::Int(Int::I8) => self.op(I::I32Load8S(mem_arg(offset, 1))),
            Scalar::Int(Int::U16) => self.op(I::I32Load16U(mem_arg(offset, 2))),
            Scalar::Int(Int::I16) => self.op(I::I32Load16S(mem_arg(offset, 2))),
            Scalar::Int(Int::I32 | Int::U32 | Int::Usize) | Scalar::Address => {
                self.op(I::I32Load(mem_arg(offset, 4)));
            }
            Scalar::Int(Int::I64 | Int::U64) => self.op(I::I64Load(mem_arg(offset, 8))),
            Scalar::Float(Float::F32) => self.op(I::F32Load(mem_arg(offset, 4))),
            Scalar::Float(Float::F64) => self.op(I::F64Load(mem_arg(offset, 8))),
        }
    }

    fn store(&mut self, ty: Scalar, offset: u32) {
        self.op(match ty {
            Scalar::Bool | Scalar::Int(Int::U8 | Int::I8) => I::I32Store8(mem_arg(offset, 1)),
            Scalar::Int(Int::U16 | Int::I16) => I::I32Store16(mem_arg(offset, 2)),
            Scalar::Int(Int::I32 | Int::U32 | Int::Usize) | Scalar::Address => {
                I::I32Store(mem_arg(offset, 4))
            }
            Scalar::Int(Int::I64 | Int::U64) => I::I64Store(mem_arg(offset, 8)),
            Scalar::Float(Float::F32) => I::F32Store(mem_arg(offset, 4)),
            Scalar::Float(Float::F64) => I::F64Store(mem_arg(offset, 8)),
        });
    }

    /// Pushes a value. Narrow integers are always extended to 32 bits.
    fn expr(&mut self, e: &Expr) {
        match &*e.kind {
            ExprKind::Int(value) => match Type::from(e.ty) {
                Type::I64 => self.op(I::I64Const(*value as i64)),
                _ => self.op(I::I32Const(*value as i32)),
            },
            ExprKind::Float(value) => match Type::from(e.ty) {
                Type::F32 => self.op(I::F32Const((value.0 as f32).into())),
                _ => self.op(I::F64Const(value.0.into())),
            },
            ExprKind::Bool(value) => self.op(I::I32Const((*value).into())),
            ExprKind::Load(place) => match self.scalar_home(place) {
                Some(local) => self.op(I::LocalGet(local)),
                None => {
                    let offset = self.address(place);
                    self.load(e.ty, offset);
                }
            },
            ExprKind::Address(place) => self.push_address(place),
            ExprKind::Data(bytes) => {
                let gap = self.gap(I::I32Const(0));
                self.data.push((gap, bytes.clone()));
            }
            ExprKind::NotNull(local) => {
                self.pointer(*local);
                self.op(I::I32Const(0));
                self.op(I::I32Ne);
            }
            ExprKind::Neg(value) => match e.ty {
                Scalar::Float(Float::F32) => {
                    self.expr(value);
                    self.op(I::F32Neg);
                }
                Scalar::Float(Float::F64) => {
                    self.expr(value);
                    self.op(I::F64Neg);
                }
                ty => {
                    let zero = Expr {
                        ty,
                        kind: Box::new(ExprKind::Int(0)),
                    };
                    self.binary(Op::Sub, ty, &zero, value);
                }
            },
            ExprKind::Not(value) => {
                self.expr(value);
                self.op(I::I32Eqz);
            }
            ExprKind::Binary(op, a, b) => self.binary(*op, e.ty, a, b),
            ExprKind::Compare(op, a, b) => {
                self.expr(a);
                self.expr(b);
                self.op(compare(*op, a.ty));
            }
            ExprKind::And(a, b) => {
                self.expr(a);
                self.op(I::If(BlockType::Result(ValType::I32)));
                self.expr(b);
                self.op(I::Else);
                self.op(I::I32Const(0));
                self.op(I::End);
            }
            ExprKind::Or(a, b) => {
                self.expr(a);
                self.op(I::If(BlockType::Result(ValType::I32)));
                self.op(I::I32Const(1));
                self.op(I::Else);
                self.expr(b);
                self.op(I::End);
            }
            ExprKind::If(test, a, b) => {
                self.expr(test);
                self.op(I::If(BlockType::Result(Type::from(e.ty).into())));
                self.expr(a);
                self.op(I::Else);
                self.expr(b);
                self.op(I::End);
            }
            ExprKind::Convert(value) => self.convert(value, e.ty),
            ExprKind::Sqrt(value) => {
                self.expr(value);
                self.op(match e.ty {
                    Scalar::Float(Float::F32) => I::F32Sqrt,
                    _ => I::F64Sqrt,
                });
            }
        }
    }

    fn binary(&mut self, op: Op, ty: Scalar, a: &Expr, b: &Expr) {
        let int = match ty {
            Scalar::Int(int) => int,
            Scalar::Float(float) => {
                self.expr(a);
                self.expr(b);
                return self.op(float_op(op, float));
            }
            Scalar::Bool | Scalar::Address => unreachable!("lowering does no arithmetic on these"),
        };
        match (op, int.bits()) {
            (Op::And | Op::Or | Op::Xor, bits) => {
                self.expr(a);
                self.expr(b);
                self.op(match (op, bits) {
                    (Op::And, 64) => I::I64And,
                    (Op::Or, 64) => I::I64Or,
                    (_, 64) => I::I64Xor,
                    (Op::And, _) => I::I32And,
                    (Op::Or, _) => I::I32Or,
                    _ => I::I32Xor,
                });
            }
            (Op::FloorDiv | Op::Mod, _) => self.divide(op, int, a, b),
            (Op::Shl | Op::Shr, bits) => {
                self.expr(a);
                self.expr(b);
                // WASM takes the amount modulo 32 or 64 by itself.
                if bits < 32 {
                    self.op(I::I32Const((bits - 1).cast_signed()));
                    self.op(I::I32And);
                }
                self.op(match (op, bits, int.is_signed()) {
                    (Op::Shl, 64, _) => I::I64Shl,
                    (Op::Shl, ..) => I::I32Shl,
                    (_, 64, true) => I::I64ShrS,
                    (_, 64, false) => I::I64ShrU,
                    (_, _, true) => I::I32ShrS,
                    (_, _, false) => I::I32ShrU,
                });
                if op == Op::Shl {
                    self.wrap(int);
                }
            }
            (_, bits) => {
                self.expr(a);
                self.expr(b);
                self.op(match (op, bits) {
                    (Op::Add, 64) => I::I64Add,
                    (Op::Sub, 64) => I::I64Sub,
                    (_, 64) => I::I64Mul,
                    (Op::Add, _) => I::I32Add,
                    (Op::Sub, _) => I::I32Sub,
                    _ => I::I32Mul,
                });
                self.wrap(int);
            }
        }
    }

    /// Extends the 32-bit integer on the stack to 64 bits.
    fn widen(&mut self, int: Int) {
        self.op(if int.is_signed() {
            I::I64ExtendI32S
        } else {
            I::I64ExtendI32U
        });
    }

    /// Drops the bits of the result on the stack that an 8 or 16-bit `int` has
    /// no room for. Wider integers have none.
    fn wrap(&mut self, int: Int) {
        match (int.bits(), int.is_signed()) {
            (8, true) => self.op(I::I32Extend8S),
            (16, true) => self.op(I::I32Extend16S),
            (bits @ (8 | 16), false) => {
                self.op(I::I32Const((1 << bits) - 1));
                self.op(I::I32And);
            }
            _ => {}
        }
    }

    /// Floor division or its remainder. WASM traps on a zero divisor.
    fn divide(&mut self, op: Op, int: Int, a: &Expr, b: &Expr) {
        let wide = int.bits() == 64;
        let pick = |narrow, if_64| if wide { if_64 } else { narrow };
        if !int.is_signed() {
            self.expr(a);
            self.expr(b);
            return self.op(match op {
                Op::FloorDiv => pick(I::I32DivU, I::I64DivU),
                _ => pick(I::I32RemU, I::I64RemU),
            });
        }
        let ty = pick_type(wide);
        let x = self.scratch(ty);
        let y = self.scratch(ty);
        let rest = self.scratch(ty);
        self.expr(a);
        self.expr(b);
        self.op(I::LocalSet(y));
        self.op(I::LocalSet(x));
        self.op(I::LocalGet(x));
        self.op(I::LocalGet(y));
        self.op(pick(I::I32RemS, I::I64RemS));
        self.op(I::LocalSet(rest));
        // Rounding toward zero was wrong if there is a remainder whose sign is
        // not the divisor's.
        let wrong = |emitter: &mut Self| {
            emitter.op(I::LocalGet(rest));
            emitter.op(pick(I::I32Const(0), I::I64Const(0)));
            emitter.op(pick(I::I32Ne, I::I64Ne));
            emitter.op(I::LocalGet(rest));
            emitter.op(I::LocalGet(y));
            emitter.op(pick(I::I32Xor, I::I64Xor));
            emitter.op(pick(I::I32Const(0), I::I64Const(0)));
            emitter.op(pick(I::I32LtS, I::I64LtS));
            emitter.op(I::I32And);
        };
        if op == Op::FloorDiv {
            // The lowest integer divided by -1 wraps, but WASM would trap.
            self.op(I::LocalGet(y));
            self.op(pick(I::I32Const(-1), I::I64Const(-1)));
            self.op(pick(I::I32Eq, I::I64Eq));
            let result = if wide { ValType::I64 } else { ValType::I32 };
            self.op(I::If(BlockType::Result(result)));
            self.op(pick(I::I32Const(0), I::I64Const(0)));
            self.op(I::LocalGet(x));
            self.op(pick(I::I32Sub, I::I64Sub));
            self.op(I::Else);
            self.op(I::LocalGet(x));
            self.op(I::LocalGet(y));
            self.op(pick(I::I32DivS, I::I64DivS));
            self.op(I::End);
            wrong(self);
            if wide {
                self.op(I::I64ExtendI32U);
            }
            self.op(pick(I::I32Sub, I::I64Sub));
            self.wrap(int);
        } else {
            self.op(I::LocalGet(rest));
            self.op(I::LocalGet(y));
            self.op(pick(I::I32Const(0), I::I64Const(0)));
            wrong(self);
            self.op(I::Select);
            self.op(pick(I::I32Add, I::I64Add));
        }
        for local in [x, y, rest] {
            self.release(ty, local);
        }
    }

    fn convert(&mut self, value: &Expr, to: Scalar) {
        self.expr(value);
        match (value.ty, to) {
            (Scalar::Int(from), Scalar::Int(to)) => self.convert_int(from, to),
            (Scalar::Bool, Scalar::Int(to)) if to.bits() == 64 => self.op(I::I64ExtendI32U),
            (Scalar::Int(from), Scalar::Float(to)) => {
                if from.bits() < 64 {
                    self.widen(from);
                }
                self.op(match (to, from.bits() == 64 && !from.is_signed()) {
                    (Float::F32, false) => I::F32ConvertI64S,
                    (Float::F32, true) => I::F32ConvertI64U,
                    (Float::F64, false) => I::F64ConvertI64S,
                    (Float::F64, true) => I::F64ConvertI64U,
                });
            }
            (Scalar::Float(from), Scalar::Int(to)) => {
                // These clamp to the limits, and turn NaN into 0.
                self.op(match (from, to.bits() == 64, to.is_signed()) {
                    (Float::F32, false, true) => I::I32TruncSatF32S,
                    (Float::F32, false, false) => I::I32TruncSatF32U,
                    (Float::F32, true, true) => I::I64TruncSatF32S,
                    (Float::F32, true, false) => I::I64TruncSatF32U,
                    (Float::F64, false, true) => I::I32TruncSatF64S,
                    (Float::F64, false, false) => I::I32TruncSatF64U,
                    (Float::F64, true, true) => I::I64TruncSatF64S,
                    (Float::F64, true, false) => I::I64TruncSatF64U,
                });
                if to.bits() < 32 {
                    self.clamp(to);
                }
            }
            (Scalar::Float(Float::F32), Scalar::Float(Float::F64)) => self.op(I::F64PromoteF32),
            (Scalar::Float(Float::F64), Scalar::Float(Float::F32)) => self.op(I::F32DemoteF64),
            (Scalar::Bool, Scalar::Float(Float::F32)) => self.op(I::F32ConvertI32U),
            (Scalar::Bool, Scalar::Float(Float::F64)) => self.op(I::F64ConvertI32U),
            (Scalar::Bool, Scalar::Int(_) | Scalar::Bool)
            | (Scalar::Float(Float::F32), Scalar::Float(Float::F32))
            | (Scalar::Float(Float::F64), Scalar::Float(Float::F64))
            | (Scalar::Address, Scalar::Address) => {}
            (from, to) => unreachable!("unsupported conversion from {from:?} to {to:?}"),
        }
    }

    /// Keeps the low bits, extending first if `to` is wider.
    fn convert_int(&mut self, from: Int, to: Int) {
        match (from.bits(), to.bits()) {
            (64, 64) => {}
            (64, _) => self.op(I::I32WrapI64),
            (_, 64) => self.widen(from),
            _ => {}
        }
        self.wrap(to);
    }

    /// Clamps the `i32` on the stack to an 8 or 16-bit `int`. It has the same
    /// sign as `int`.
    fn clamp(&mut self, int: Int) {
        let value = self.scratch(Type::I32);
        let (low, high) = if int.is_signed() {
            let half = 1 << (int.bits() - 1);
            (Some(-half), half - 1)
        } else {
            (None, (1 << int.bits()) - 1)
        };
        let less = if int.is_signed() {
            I::I32LtS
        } else {
            I::I32LtU
        };
        let greater = low.map(|low| (low, I::I32GtS));
        for (limit, keep) in [(high, less)].into_iter().chain(greater) {
            self.op(I::LocalTee(value));
            self.op(I::I32Const(limit));
            self.op(I::LocalGet(value));
            self.op(I::I32Const(limit));
            self.op(keep);
            self.op(I::Select);
        }
        self.release(Type::I32, value);
    }
}

fn pick_type(wide: bool) -> Type {
    if wide { Type::I64 } else { Type::I32 }
}

fn float_op(op: Op, float: Float) -> I<'static> {
    let pick = |narrow, wide| if float == Float::F32 { narrow } else { wide };
    match op {
        Op::Add => pick(I::F32Add, I::F64Add),
        Op::Sub => pick(I::F32Sub, I::F64Sub),
        Op::Mul => pick(I::F32Mul, I::F64Mul),
        Op::Div => pick(I::F32Div, I::F64Div),
        Op::Min => pick(I::F32Min, I::F64Min),
        Op::Max => pick(I::F32Max, I::F64Max),
        _ => unreachable!("lowering gives floats no integer operators"),
    }
}

fn compare(op: CompareOp, ty: Scalar) -> I<'static> {
    let (wide, signed) = match ty {
        Scalar::Float(float) => {
            let pick = |narrow, wide| if float == Float::F32 { narrow } else { wide };
            return match op {
                CompareOp::Eq => pick(I::F32Eq, I::F64Eq),
                CompareOp::Ne => pick(I::F32Ne, I::F64Ne),
                CompareOp::Lt => pick(I::F32Lt, I::F64Lt),
                CompareOp::Le => pick(I::F32Le, I::F64Le),
                CompareOp::Gt => pick(I::F32Gt, I::F64Gt),
                CompareOp::Ge => pick(I::F32Ge, I::F64Ge),
            };
        }
        Scalar::Int(int) => (int.bits() == 64, int.is_signed()),
        Scalar::Bool | Scalar::Address => (false, false),
    };
    match (op, wide, signed) {
        (CompareOp::Eq, false, _) => I::I32Eq,
        (CompareOp::Eq, true, _) => I::I64Eq,
        (CompareOp::Ne, false, _) => I::I32Ne,
        (CompareOp::Ne, true, _) => I::I64Ne,
        (CompareOp::Lt, false, false) => I::I32LtU,
        (CompareOp::Lt, false, true) => I::I32LtS,
        (CompareOp::Lt, true, false) => I::I64LtU,
        (CompareOp::Lt, true, true) => I::I64LtS,
        (CompareOp::Le, false, false) => I::I32LeU,
        (CompareOp::Le, false, true) => I::I32LeS,
        (CompareOp::Le, true, false) => I::I64LeU,
        (CompareOp::Le, true, true) => I::I64LeS,
        (CompareOp::Gt, false, false) => I::I32GtU,
        (CompareOp::Gt, false, true) => I::I32GtS,
        (CompareOp::Gt, true, false) => I::I64GtU,
        (CompareOp::Gt, true, true) => I::I64GtS,
        (CompareOp::Ge, false, false) => I::I32GeU,
        (CompareOp::Ge, false, true) => I::I32GeS,
        (CompareOp::Ge, true, false) => I::I64GeU,
        (CompareOp::Ge, true, true) => I::I64GeS,
    }
}
