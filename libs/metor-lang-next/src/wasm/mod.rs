//! Emits one function's WASM.
//!
//! A local that is in a register is a WASM local. An integer of 8 or 16 bits,
//! and a `bool`, is an `i32` that always holds one of its values, extended.
//!
//! All other locals are in the function's frame, which is on a stack in memory
//! that grows down.
//!
//! Which index a function gets is up to [`crate::link`], so its code does not
//! depend on any other function.

mod number;

use salsa::{Database, SalsaValue};
use wasm_encoder::{BlockType, Encode, Instruction as I, MemArg, ValType};

use self::number::{compare, float_op};
use crate::db::Def;
use crate::inline::{inline, inlined};
use crate::link::STACK_SIZE;
use crate::lower::{lower, lower_defaults};
use crate::mir::{Expr, ExprKind, Function, Home, LocalId, Op, Place, Scalar, Stmt};
use crate::types::{Float, Instance, Int};

/// One function's code, before it is in a module.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Code<'db> {
    pub params: Vec<Type>,
    pub result: Option<Type>,
    /// Those after the parameters.
    pub locals: Vec<Type>,
    /// Instructions, with [`GAP`] bytes left for what the linker knows.
    pub bytes: Vec<u8>,
    /// Where each gap is, and which function goes there.
    pub calls: Vec<(usize, Instance<'db>)>,
    /// The same for each `i32.const` that is an address of some bytes.
    pub data: Vec<(usize, Vec<u8>)>,
}

/// The longest that a function's index or an address can be.
pub(crate) const GAP: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Type {
    I32,
    I64,
    F32,
    F64,
}

impl From<Type> for ValType {
    fn from(ty: Type) -> ValType {
        match ty {
            Type::I32 => ValType::I32,
            Type::I64 => ValType::I64,
            Type::F32 => ValType::F32,
            Type::F64 => ValType::F64,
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

/// The global that holds the end of the stack that is free.
const STACK_POINTER: u32 = 0;

/// How much of the stack is never used, so that a pointer into it is not 0.
const GUARD: u32 = 16;

/// The size of the largest frame that fits a stack of this size.
pub(crate) fn largest_frame(stack: u32) -> u32 {
    stack - GUARD
}

/// Where a local is.
#[derive(Clone, Copy)]
enum At {
    Register(u32),
    /// What it points to is wherever this register says.
    Pointer(u32),
    /// How far into the frame it is.
    Frame(u32),
}

/// Finds where each local is, and how large the frame is.
fn place_locals(function: &Function<'_>) -> (Vec<At>, u32) {
    let (mut registers, mut frame) = (0, 0u32);
    let mut all = Vec::with_capacity(function.locals.len());
    for local in &function.locals {
        all.push(match local.home {
            Home::Memory(size) => {
                let at = frame.next_multiple_of(size.align);
                // Many large ones could be more than all of memory.
                frame = at.saturating_add(size.size).min(1 << 31);
                At::Frame(at)
            }
            Home::Pointer => At::Pointer(registers),
            Home::Register(_) => At::Register(registers),
        });
        registers += u32::from(!matches!(local.home, Home::Memory(_)));
    }
    // Every frame starts at an address that any type can have.
    (all, frame.next_multiple_of(16))
}

/// How much of the stack a function needs, without what it calls.
pub(crate) fn frame_size(function: &Function<'_>) -> u32 {
    place_locals(function).1
}

/// Compiles a function, unless something is wrong with it.
#[salsa::tracked]
pub fn code<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<Code<'db>> {
    body(db, instance).map(emit)
}

/// What to compile for a function, unless something is wrong with it.
pub(crate) fn body<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
) -> Option<&'db Function<'db>> {
    let function = lower(db, instance).as_ref()?;
    Some(within_stack(function, inlined(db, instance).as_ref()?))
}

/// Compiles the function that returns the defaults of another, or of a class.
#[salsa::tracked]
pub fn defaults_code<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Code<'db>> {
    let function = lower_defaults(db, def).as_ref()?;
    Some(emit(within_stack(function, &inline(db, function))))
}

/// Picks `inlined`, unless only `function` has a frame that fits the stack.
fn within_stack<'a, 'db>(
    function: &'a Function<'db>,
    inlined: &'a Function<'db>,
) -> &'a Function<'db> {
    match frame_size(inlined) > largest_frame(STACK_SIZE) {
        true => function,
        false => inlined,
    }
}

fn emit<'db>(function: &Function<'db>) -> Code<'db> {
    let (at, frame) = place_locals(function);
    let registers = function.locals.iter().map(|local| match local.home {
        Home::Register(scalar) => Some(Type::from(scalar)),
        Home::Pointer => Some(Type::I32),
        Home::Memory(_) => None,
    });
    // No parameter is in the frame.
    let mut types = registers.flatten();
    let mut emitter = Emitter {
        params: types.by_ref().take(function.params).collect(),
        locals: types.collect(),
        at,
        frame,
        base: 0,
        free: Vec::new(),
        bytes: Vec::new(),
        calls: Vec::new(),
        data: Vec::new(),
        depth: 0,
        loops: Vec::new(),
    };
    if frame > 0 {
        emitter.base = emitter.scratch(Type::I32);
        emitter.enter();
    }
    emitter.block(&function.body);
    if function.result.is_some() {
        // Every path returned already, but WASM cannot tell.
        emitter.op(I::Unreachable);
    } else {
        emitter.leave();
    }
    emitter.op(I::End);
    Code {
        params: emitter.params,
        result: function.result.map(Type::from),
        locals: emitter.locals,
        bytes: emitter.bytes,
        calls: emitter.calls,
        data: emitter.data,
    }
}

struct Emitter<'db> {
    params: Vec<Type>,
    locals: Vec<Type>,
    /// Where each of the function's locals is.
    at: Vec<At>,
    /// The size of the frame, and the WASM local that has its address.
    frame: u32,
    base: u32,
    /// Locals for [`Self::scratch`] that nothing uses now.
    free: Vec<(Type, u32)>,
    bytes: Vec<u8>,
    calls: Vec<(usize, Instance<'db>)>,
    data: Vec<(usize, Vec<u8>)>,
    /// How many blocks are open.
    depth: u32,
    /// The depth inside each loop around this.
    loops: Vec<u32>,
}

impl<'db> Emitter<'db> {
    /// Takes the frame from the stack, or traps if there is too little left.
    fn enter(&mut self) {
        self.op(I::GlobalGet(STACK_POINTER));
        self.op(I::I32Const((self.frame + GUARD) as i32));
        self.op(I::I32LtU);
        self.op(I::If(BlockType::Empty));
        self.op(I::Unreachable);
        self.op(I::End);
        self.op(I::GlobalGet(STACK_POINTER));
        self.op(I::I32Const(self.frame as i32));
        self.op(I::I32Sub);
        self.op(I::LocalTee(self.base));
        self.op(I::GlobalSet(STACK_POINTER));
    }

    /// Gives the frame back.
    fn leave(&mut self) {
        if self.frame > 0 {
            self.op(I::LocalGet(self.base));
            self.op(I::I32Const(self.frame as i32));
            self.op(I::I32Add);
            self.op(I::GlobalSet(STACK_POINTER));
        }
    }

    /// Pushes an address, and returns how far from it the place is.
    fn address(&mut self, place: &Place<'db>) -> u64 {
        let offset = match self.at[place.local] {
            At::Pointer(register) => {
                self.op(I::LocalGet(register));
                0
            }
            At::Register(_) => unreachable!("it has no address"),
            // Nothing in it takes any memory, so any address but that of nothing will do.
            At::Frame(offset) if self.frame == 0 => {
                self.op(I::I32Const(1));
                offset
            }
            At::Frame(offset) => {
                self.op(I::LocalGet(self.base));
                offset
            }
        };
        for (index, size) in &place.indices {
            self.get(*index);
            self.op(I::I32Const(*size as i32));
            self.op(I::I32Mul);
            self.op(I::I32Add);
        }
        u64::from(offset) + u64::from(place.offset)
    }

    /// Copies `size` bytes. The two places never overlap.
    fn copy(&mut self, to: &Place<'db>, from: &Place<'db>, size: u32) {
        /// Beyond this, a loop that the runtime has is faster.
        const INLINE: u32 = 128;
        if size > INLINE {
            self.whole_address(to);
            self.whole_address(from);
            self.op(I::I32Const(size as i32));
            self.op(I::MemoryCopy {
                src_mem: 0,
                dst_mem: 0,
            });
            return;
        }
        let mut at = 0;
        for (bytes, scalar) in [(8, Int::U64), (4, Int::U32), (2, Int::U16), (1, Int::U8)] {
            while size - at >= bytes {
                let offset = self.address(to);
                let from = self.address(from);
                self.load(Scalar::Int(scalar), from + u64::from(at));
                self.store(Scalar::Int(scalar), offset + u64::from(at));
                at += bytes;
            }
        }
    }

    fn whole_address(&mut self, place: &Place<'db>) {
        let offset = self.address(place);
        if offset > 0 {
            self.op(I::I32Const(offset as i32));
            self.op(I::I32Add);
        }
    }

    fn load(&mut self, ty: Scalar, offset: u64) {
        // Memory is aligned, but saying so would only be a hint.
        let at = MemArg {
            offset,
            align: 0,
            memory_index: 0,
        };
        self.op(match ty {
            Scalar::Float(Float::F32) => I::F32Load(at),
            Scalar::Float(Float::F64) => I::F64Load(at),
            Scalar::Bool => I::I32Load8U(at),
            Scalar::Address => I::I32Load(at),
            Scalar::Int(int) => match (int.bits(), int.is_signed()) {
                (8, true) => I::I32Load8S(at),
                (8, false) => I::I32Load8U(at),
                (16, true) => I::I32Load16S(at),
                (16, false) => I::I32Load16U(at),
                (32, _) => I::I32Load(at),
                _ => I::I64Load(at),
            },
        });
    }

    fn store(&mut self, ty: Scalar, offset: u64) {
        // Memory is aligned, but saying so would only be a hint.
        let at = MemArg {
            offset,
            align: 0,
            memory_index: 0,
        };
        self.op(match ty {
            Scalar::Float(Float::F32) => I::F32Store(at),
            Scalar::Float(Float::F64) => I::F64Store(at),
            Scalar::Bool => I::I32Store8(at),
            Scalar::Address => I::I32Store(at),
            Scalar::Int(int) => match int.bits() {
                8 => I::I32Store8(at),
                16 => I::I32Store16(at),
                32 => I::I32Store(at),
                _ => I::I64Store(at),
            },
        });
    }

    fn op(&mut self, instruction: I<'_>) {
        instruction.encode(&mut self.bytes);
    }

    /// Emits an instruction whose number the linker fills in, and returns where.
    fn gap(&mut self, instruction: I<'_>) -> usize {
        self.op(instruction);
        // The number is one byte so far.
        self.bytes.pop();
        let at = self.bytes.len();
        self.bytes.extend([0; GAP]);
        at
    }

    /// Emits one of two instructions.
    fn pick(&mut self, wide: bool, narrow: I<'_>, if_wide: I<'_>) {
        self.op(if wide { if_wide } else { narrow });
    }

    fn scratch(&mut self, ty: Type) -> u32 {
        if let Some(i) = self.free.iter().position(|(free, _)| *free == ty) {
            return self.free.swap_remove(i).1;
        }
        self.locals.push(ty);
        (self.params.len() + self.locals.len() - 1) as u32
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) {
        for stmt in stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &Stmt<'db>) {
        match stmt {
            Stmt::Set(to, value, _) => {
                if let At::Register(register) = self.at[to.local] {
                    self.expr(value);
                    self.op(I::LocalSet(register));
                } else {
                    let offset = self.address(to);
                    self.expr(value);
                    self.store(value.ty, offset);
                }
            }
            // Whatever is there can stay until something is put over it.
            Stmt::New(..) => {}
            Stmt::Copy {
                to,
                from,
                size,
                count: Some(count),
                ..
            } => {
                self.whole_address(to);
                self.whole_address(from);
                self.get(*count);
                self.op(I::I32Const(*size as i32));
                self.op(I::I32Mul);
                self.op(I::MemoryCopy {
                    src_mem: 0,
                    dst_mem: 0,
                });
            }
            Stmt::Copy { to, from, size, .. } => self.copy(to, from, *size),
            Stmt::Borrow { to, place, .. } => {
                self.whole_address(place);
                self.set(*to);
            }
            Stmt::Open(to, from, _) => {
                let offset = self.address(from);
                self.load(Scalar::Address, offset);
                self.set(*to);
            }
            Stmt::Check(test) => {
                self.expr(test);
                self.op(I::I32Eqz);
                self.op(I::If(BlockType::Empty));
                self.op(I::Unreachable);
                self.op(I::End);
            }
            Stmt::Null(to) => {
                self.op(I::I32Const(0));
                self.set(*to);
            }
            Stmt::Call {
                to, callee, args, ..
            } => {
                for arg in args {
                    self.expr(arg);
                }
                let at = self.gap(I::Call(0));
                self.calls.push((at, *callee));
                if let Some(to) = to {
                    self.set(*to);
                }
            }
            Stmt::If {
                test,
                then,
                or_else,
            } => {
                self.expr(test);
                self.op(I::If(BlockType::Empty));
                self.depth += 1;
                self.block(then);
                if !or_else.is_empty() {
                    self.op(I::Else);
                    self.block(or_else);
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
            Stmt::Break(out) => self.branch(*out, 1),
            Stmt::Continue(out) => self.branch(*out, 0),
            Stmt::Return(value, _) => {
                if let Some(value) = value {
                    self.expr(value);
                }
                self.leave();
                self.op(I::Return);
            }
        }
    }

    /// Goes to the start of the loop that is `out` loops around this one, or 1 block
    /// further.
    fn branch(&mut self, out: u32, further: u32) {
        let inside = self
            .loops
            .iter()
            .nth_back(out as usize)
            .expect("the checker allows it only in a loop");
        self.op(I::Br(self.depth - inside + further));
    }

    fn register(&self, local: LocalId) -> u32 {
        match self.at[local] {
            At::Register(register) | At::Pointer(register) => register,
            At::Frame(_) => unreachable!("it is in memory"),
        }
    }

    fn set(&mut self, local: LocalId) {
        self.op(I::LocalSet(self.register(local)));
    }

    fn get(&mut self, local: LocalId) {
        self.op(I::LocalGet(self.register(local)));
    }

    /// Whether `e` is faster to work out than to skip, and cannot trap.
    fn is_quick(&self, e: &Expr<'db>) -> bool {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => true,
            ExprKind::Load(place, _) => matches!(self.at[place.local], At::Register(_)),
            ExprKind::Compare(_, sides) | ExprKind::Binary(Op::Add | Op::Sub, sides) => {
                sides.iter().all(|side| self.is_quick(side))
            }
            _ => false,
        }
    }

    fn expr(&mut self, e: &Expr<'db>) {
        match &e.kind {
            ExprKind::Int(value) => match Type::from(e.ty) {
                Type::I64 => self.op(I::I64Const(*value as i64)),
                _ => self.op(I::I32Const(*value as i32)),
            },
            ExprKind::Float(value) => match e.ty {
                Scalar::Float(Float::F32) => self.op(I::F32Const((value.0 as f32).into())),
                _ => self.op(I::F64Const(value.0.into())),
            },
            ExprKind::Bool(value) => self.op(I::I32Const((*value).into())),
            ExprKind::Bytes(bytes) => {
                let at = self.gap(I::I32Const(0));
                self.data.push((at, bytes.clone()));
            }
            ExprKind::Load(place, _) => {
                if let At::Register(register) = self.at[place.local] {
                    self.op(I::LocalGet(register));
                } else {
                    let offset = self.address(place);
                    self.load(e.ty, offset);
                }
            }
            ExprKind::Pointer(place, _) => self.whole_address(place),
            ExprKind::NotNull(local) => {
                self.get(*local);
                self.op(I::I32Const(0));
                self.op(I::I32Ne);
            }
            ExprKind::Neg(a) => {
                self.expr(a);
                self.pick(Type::from(e.ty) == Type::F64, I::F32Neg, I::F64Neg);
            }
            ExprKind::Sqrt(a) => {
                self.expr(a);
                self.pick(Type::from(e.ty) == Type::F64, I::F32Sqrt, I::F64Sqrt);
            }
            ExprKind::Not(a) => {
                self.expr(a);
                self.op(I::I32Eqz);
            }
            ExprKind::Binary(op, sides) => {
                let [a, b] = &**sides;
                self.expr(a);
                self.expr(b);
                match e.ty {
                    Scalar::Int(int) => self.int_op(*op, int),
                    Scalar::Float(float) => self.op(float_op(*op, float)),
                    _ => unreachable!("only numbers have arithmetic"),
                }
            }
            ExprKind::Compare(op, sides) => {
                let [a, b] = &**sides;
                self.expr(a);
                self.expr(b);
                self.op(compare(*op, a.ty));
            }
            ExprKind::If(parts) => {
                let [test, a, b] = &**parts;
                if self.is_quick(a) && self.is_quick(b) {
                    for part in [a, b, test] {
                        self.expr(part);
                    }
                    return self.op(I::Select);
                }
                self.expr(test);
                self.op(I::If(BlockType::Result(Type::from(e.ty).into())));
                self.expr(a);
                self.op(I::Else);
                self.expr(b);
                self.op(I::End);
            }
            ExprKind::Convert(a) => {
                self.expr(a);
                self.convert(a.ty, e.ty);
            }
        }
    }
}
