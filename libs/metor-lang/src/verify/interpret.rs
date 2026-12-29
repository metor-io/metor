//! MIR interpreter that checks memory bounds, initialization, and borrow rules.
//!
//! Backends trust lowering and the borrow checker. This interpreter checks
//! every access directly: out-of-bounds accesses, reads of uninitialized bytes,
//! use-after-move/free, and conflicting borrows all halt with [`Stop::Fault`].

use salsa::Database;

use super::memory::{Access, Address, Fault, Memory};
use crate::db::{Def, Project};
use crate::describe::log_site;
use crate::entry::{LOG_HEADER, LOG_SIZE, record};
use crate::lower::lower;
use crate::manifest::Manifest;
use crate::mir::{
    Arg, Borrow, Callee, Expr, ExprKind, Function, Local, Note, Op, Place, Scalar, Site, Stmt,
};
use crate::native::{DIVIDED_BY_ZERO, OUT_OF_RANGE, RAN, STACK_OVERFLOW};
use crate::syntax::CompareOp;
use crate::types::Float;
use crate::{kernels, text};

/// Width of a simulated address in bits.
pub(super) const ADDRESS: u32 = 64;
/// Total size of the log buffer in memory.
pub(super) const LOG_BYTES: u32 = LOG_HEADER + LOG_SIZE;

/// Maximum call nesting depth.
const MAX_DEPTH: usize = 200;
/// Maximum total stack-frame bytes across active calls.
const MAX_STACK: u32 = 64 * 1024;
/// Active borrow count threshold before sweeping unreachable borrows.
const MAX_BORROWS: usize = 256;
/// Default statement/loop iteration budget per top-level call.
const DEFAULT_STEP_LIMIT: u64 = 2_000_000;

const _: () = assert!(RAN == 0, "native status 0 indicates success");

/// Why an interpreted call halted without returning normally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Halted with a runtime trap status code from [`native`](crate::native).
    Trap(i32),
    /// Violated memory safety or MIR invariants (indicates a compiler bug).
    Fault(String),
    /// Exceeded the interpreter's execution step budget.
    Steps,
    /// Called an external function that is only available when compiled.
    Extern(String),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Trap(status) => {
                if let Some(reason) = crate::native::describe(*status) {
                    write!(f, "trapped ({status}): {reason}")
                } else {
                    write!(f, "trapped with status {status}")
                }
            }
            Stop::Fault(message) => write!(f, "fault: {message}"),
            Stop::Steps => f.write_str("step limit exceeded"),
            Stop::Extern(name) => write!(f, "external function `{name}` cannot be interpreted"),
        }
    }
}

impl std::error::Error for Stop {}

impl From<Fault> for Stop {
    fn from(Fault(message): Fault) -> Self {
        Stop::Fault(message)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Value {
    pub bits: u32,
    /// Raw bits, plus optional allocation provenance for addresses.
    pub raw: Address,
}

impl Value {
    pub(super) fn new(bits: u32, value: u64) -> Value {
        let addr = value & mask(bits);
        Value {
            bits,
            raw: Address {
                addr,
                provenance: None,
            },
        }
    }

    pub(super) fn address(raw: Address) -> Value {
        Value { bits: ADDRESS, raw }
    }

    fn bool(value: bool) -> Value {
        Value::new(1, value.into())
    }

    fn from_f64(value: f64) -> Value {
        Value::new(64, value.to_bits())
    }

    fn from_f32(value: f32) -> Value {
        Value::new(32, value.to_bits().into())
    }

    fn signed(self) -> i64 {
        let shift = 64 - self.bits;
        (self.raw.addr << shift).cast_signed() >> shift
    }
}

/// How control leaves a block early.
#[derive(Clone, Copy, Debug)]
enum Leave {
    Break,
    Continue,
    Return(Option<Value>),
}

/// Where a call writes its result.
enum CallDest {
    Nowhere,
    Local(u32),
    Address(Value),
}

enum KernelResult {
    Handled(Option<Value>),
    NotFound,
}

struct Frame<'db> {
    locals: Vec<Local>,
    /// Scalar values, pointers, or base addresses of stack-allocated locals.
    values: Vec<Value>,
    /// Whether each local has been initialized (true for params and memory slots).
    initialized: Vec<bool>,
    def: Def<'db>,
    leave: Option<Leave>,
}

pub(super) struct Interpreter<'a, 'db> {
    db: &'db dyn Database,
    memory: &'a mut Memory,
    log: Address,
    manifest: &'a Manifest,
    steps: u64,
    frames: Vec<Frame<'db>>,
    stack: u32,
}

impl<'a, 'db> Interpreter<'a, 'db> {
    pub(super) fn new(
        db: &'db dyn Database,
        memory: &'a mut Memory,
        log: Address,
        manifest: &'a Manifest,
    ) -> Self {
        Interpreter {
            db,
            memory,
            log,
            manifest,
            steps: DEFAULT_STEP_LIMIT,
            frames: Vec::new(),
            stack: 0,
        }
    }

    /// Executes `function` with `args`, returning its scalar result (if any).
    pub(super) fn run(
        &mut self,
        function: &Function<'db>,
        def: Def<'db>,
        args: &[Value],
    ) -> Result<Option<Value>, Stop> {
        if args.len() != function.param_count {
            return Err(Stop::Fault(format!(
                "call passed {} arguments, expected {}",
                args.len(),
                function.param_count
            )));
        }
        let mut held = Vec::new();
        let mut allocated = Vec::new();
        let mut frame_size = 0_u32;
        let outcome = self.exec_frame(
            function,
            def,
            args,
            &mut held,
            &mut allocated,
            &mut frame_size,
        );
        for addr in allocated {
            self.memory.deallocate(addr);
        }
        let mut deinit_err = None;
        for (address, moved_size) in held {
            if outcome.is_ok()
                && moved_size > 0
                && deinit_err.is_none()
                && let Err(err) = self.memory.deinit(address, moved_size)
            {
                deinit_err = Some(Stop::from(err));
            }
            self.memory.release(address);
        }
        if let Some(err) = deinit_err {
            return Err(err);
        }
        outcome
    }

    fn exec_frame(
        &mut self,
        function: &Function<'db>,
        def: Def<'db>,
        args: &[Value],
        held: &mut Vec<(Address, u64)>,
        allocated: &mut Vec<Address>,
        frame_size: &mut u32,
    ) -> Result<Option<Value>, Stop> {
        let mut values = Vec::with_capacity(function.locals.len());
        let mut initialized = vec![true; function.param_count];
        initialized.reserve(function.locals.len().saturating_sub(function.param_count));
        for (i, borrow) in function.borrows.iter().enumerate() {
            let len = args.get(i + 1).map_or(0, |len| len.raw.addr);
            values.push(self.enter_borrow(*borrow, args[i], len, held)?);
        }
        for (i, local) in function
            .locals
            .iter()
            .enumerate()
            .skip(function.param_count)
        {
            let (val, init) = match local {
                Local::Scalar(scalar) => (Value::new(scalar.bits(), 0), false),
                Local::Pointer => (Value::new(ADDRESS, 0), false),
                Local::Memory { size, .. } => {
                    *frame_size = frame_size.saturating_add(*size);
                    if self.stack.saturating_add(*frame_size) > MAX_STACK {
                        return Err(Stop::Trap(STACK_OVERFLOW));
                    }
                    let name = format!("`{}`'s local {i}", def.name(self.db));
                    let addr = self.memory.allocate(name, *size);
                    allocated.push(addr);
                    (Value::address(addr), true)
                }
            };
            values.push(val);
            initialized.push(init);
        }
        if self.frames.len() == MAX_DEPTH {
            return Err(Stop::Trap(STACK_OVERFLOW));
        }
        self.stack += *frame_size;
        self.frames.push(Frame {
            locals: function.locals.clone(),
            values,
            initialized,
            def,
            leave: None,
        });
        let body_result = self.block(&function.body);
        let done = self.frames.pop().expect("pushed above");
        self.stack -= *frame_size;
        body_result?;
        let result = match done.leave {
            Some(Leave::Return(result)) => result,
            None if function.result.is_none() => None,
            _ => return Err(Stop::Fault("a path does not return".into())),
        };
        let actual_bits = result.map_or(0, |value| value.bits);
        let expected_bits = function.result.map_or(0, Scalar::bits);
        if actual_bits != expected_bits {
            return Err(Stop::Fault("the result has another type".into()));
        }
        Ok(result)
    }

    /// Borrows what an argument points to until the call returns.
    fn enter_borrow(
        &mut self,
        borrow: Borrow,
        arg: Value,
        len: u64,
        held: &mut Vec<(Address, u64)>,
    ) -> Result<Value, Stop> {
        let (size, access) = match borrow {
            Borrow::None => return Ok(arg),
            // Absent optional parameter (null pointer).
            _ if arg.raw.addr == 0 => return Ok(arg),
            Borrow::Shared(size) => (size.into(), Access::Shared),
            Borrow::View(stride) => (len * u64::from(stride), Access::Shared),
            Borrow::Exclusive(size) | Borrow::Out(size) | Borrow::Owned(size) => {
                (size.into(), Access::Exclusive)
            }
        };
        let address = self.memory.borrow(arg.raw, size, access, true)?;
        if let Borrow::Out(_) = borrow {
            self.memory.deinit(address, size)?;
        }
        let moved_size = if matches!(borrow, Borrow::Owned(_)) {
            size
        } else {
            0
        };
        held.push((address, moved_size));
        Ok(Value::address(address))
    }

    fn frame(&mut self) -> &mut Frame<'db> {
        self.frames.last_mut().expect("a call is running")
    }

    fn local_kind(&self, local: u32) -> Local {
        self.frames.last().expect("a call is running").locals[local as usize]
    }

    fn get_local(&mut self, local: u32) -> Result<Value, Stop> {
        let frame = self.frame();
        if !frame.initialized[local as usize] {
            return Err(Stop::Fault(format!("read of unset local {local}")));
        }
        Ok(frame.values[local as usize])
    }

    fn set_local(&mut self, local: u32, value: Value) {
        let frame = self.frame();
        let slot = &mut frame.values[local as usize];
        assert_eq!(slot.bits, value.bits, "a local holds one type");
        *slot = value;
        frame.initialized[local as usize] = true;
    }

    fn base_address(&mut self, local: u32) -> Result<Value, Stop> {
        match self.local_kind(local) {
            Local::Memory { .. } => Ok(self.frame().values[local as usize]),
            _ => self.get_local(local),
        }
    }

    fn sweep(&mut self) {
        if self.memory.borrow_count() > MAX_BORROWS {
            let live_addrs = self
                .frames
                .iter()
                .flat_map(|frame| frame.values.iter().map(|value| value.raw));
            self.memory.sweep(live_addrs);
        }
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) -> Result<(), Stop> {
        for stmt in stmts {
            self.steps = self.steps.checked_sub(1).ok_or(Stop::Steps)?;
            self.exec_stmt(stmt)?;
            if self.frame().leave.is_some() {
                break;
            }
        }
        Ok(())
    }

    fn exec_stmt(&mut self, stmt: &Stmt<'db>) -> Result<(), Stop> {
        match stmt {
            Stmt::Assign(place, value) => {
                if let Local::Scalar(_) = self.local_kind(place.local) {
                    let value = self.eval_expr(value)?;
                    self.set_local(place.local, value);
                    return Ok(());
                }
                let addr = self.eval_address(place)?;
                let ty = value.ty;
                let value = self.eval_expr(value)?;
                self.store_scalar(addr, ty, value)
            }
            Stmt::Copy { to, from, size } => {
                let (to, from) = (self.eval_address(to)?, self.eval_address(from)?);
                let apart = to.raw.addr.abs_diff(from.raw.addr);
                if apart != 0 && apart < u64::from(*size) {
                    return Err(Stop::Fault("a copy overlaps itself".into()));
                }
                Ok(self.memory.copy(to.raw, from.raw, (*size).into())?)
            }
            Stmt::Zero { at, size } => {
                let addr = self.eval_address(at)?;
                Ok(self.memory.zero(addr.raw, *size)?)
            }
            Stmt::Move { to, from, size } => {
                let (to, from) = (self.eval_address(to)?, self.eval_address(from)?);
                let size = self.eval_expr(size)?;
                Ok(self.memory.copy(to.raw, from.raw, size.raw.addr)?)
            }
            Stmt::Point { to, address } => {
                let address = self.eval_expr(address)?;
                self.set_local(*to, address);
                Ok(())
            }
            Stmt::Assert(test) => {
                let test = self.eval_expr(test)?;
                if test.raw.addr == 0 {
                    return Err(Stop::Trap(OUT_OF_RANGE));
                }
                Ok(())
            }
            Stmt::Call { to, callee, args } => {
                let dest = match to {
                    None => CallDest::Nowhere,
                    Some(place) => match self.local_kind(place.local) {
                        Local::Scalar(_) => CallDest::Local(place.local),
                        _ => CallDest::Address(self.eval_address(place)?),
                    },
                };
                let mut arg_values = Vec::with_capacity(args.len() + 1);
                if *callee == Callee::Record {
                    arg_values.push(Value::address(self.log));
                }
                for arg in args {
                    arg_values.push(self.eval_arg(arg)?);
                }
                self.exec_call(dest, *callee, arg_values)
            }
            Stmt::If { test, then, orelse } => {
                let test = self.eval_expr(test)?;
                self.block(if test.raw.addr != 0 { then } else { orelse })
            }
            Stmt::Loop(body) => loop {
                self.steps = self.steps.checked_sub(1).ok_or(Stop::Steps)?;
                self.sweep();
                self.block(body)?;
                match self.frame().leave {
                    None => {}
                    Some(Leave::Continue) => self.frame().leave = None,
                    Some(Leave::Break) => {
                        self.frame().leave = None;
                        return Ok(());
                    }
                    Some(Leave::Return(_)) => return Ok(()),
                }
            },
            Stmt::Break => {
                self.frame().leave = Some(Leave::Break);
                Ok(())
            }
            Stmt::Continue => {
                self.frame().leave = Some(Leave::Continue);
                Ok(())
            }
            Stmt::Return(value) => {
                let value = value.as_ref().map(|v| self.eval_expr(v)).transpose()?;
                self.frame().leave = Some(Leave::Return(value));
                Ok(())
            }
            Stmt::Note(note) => self.exec_note(note),
        }
    }

    fn exec_note(&mut self, note: &Note) -> Result<(), Stop> {
        match note {
            Note::View { view, stride } => {
                let len = self.get_local(view + 1)?.raw.addr;
                let ptr = self.get_local(*view)?.raw;
                let size = len * u64::from(*stride);
                let borrowed_view = self.memory.borrow(ptr, size, Access::Shared, false)?;
                self.set_local(*view, Value::address(borrowed_view));
            }
            Note::Exclusive { to, size } => {
                let ptr = self.get_local(*to)?.raw;
                let borrow = self
                    .memory
                    .borrow(ptr, (*size).into(), Access::Exclusive, false)?;
                self.set_local(*to, Value::address(borrow));
            }
            Note::Changed { at, size } => {
                let addr = self.eval_address(at)?;
                self.memory.mark_mutated(addr.raw, (*size).into())?;
            }
            Note::Moved { at, size } => {
                let addr = self.eval_address(at)?;
                self.memory.deinit(addr.raw, (*size).into())?;
            }
        }
        Ok(())
    }

    fn eval_arg(&mut self, arg: &Arg) -> Result<Value, Stop> {
        match arg {
            Arg::Value(value) => self.eval_expr(value),
            Arg::Site(site) => Ok(self.log_site_index(site)),
            Arg::Address(place) => self.eval_address(place),
            Arg::Optional { place, tag } => {
                let payload = self.eval_address(place)?;
                let tag_addr = Value::address(payload.raw.offset((*tag).into()));
                let present = self.load_scalar(tag_addr, Scalar::Bool)?;
                Ok(if present.raw.addr != 0 {
                    payload
                } else {
                    Value::new(ADDRESS, 0)
                })
            }
            Arg::Pointer(local) => self.base_address(*local),
            Arg::Null => Ok(Value::new(ADDRESS, 0)),
        }
    }

    fn eval_address(&mut self, place: &Place) -> Result<Value, Stop> {
        let mut addr = self.base_address(place.local)?;
        if place.offset != 0 {
            addr = Value::address(addr.raw.offset(place.offset.into()));
        }
        for index in &place.indices {
            let i = self.eval_expr(&index.index)?;
            if let Some(len) = &index.len {
                let len = self.eval_expr(len)?;
                if i.raw.addr >= len.raw.addr {
                    return Err(Stop::Trap(OUT_OF_RANGE));
                }
            }
            let by = i.raw.addr.wrapping_mul(u64::from(index.stride));
            addr = Value::address(addr.raw.offset(by));
        }
        Ok(addr)
    }

    fn load_scalar(&mut self, addr: Value, ty: Scalar) -> Result<Value, Stop> {
        let bits = ty.bits().max(8);
        let raw = self.memory.read(addr.raw, bits / 8)?;
        if ty == Scalar::Bool {
            if raw.addr > 1 {
                return Err(Stop::Fault(format!("a `bool` holds {}", raw.addr)));
            }
            return Ok(Value::bool(raw.addr != 0));
        }
        Ok(Value { bits, raw })
    }

    fn store_scalar(&mut self, addr: Value, ty: Scalar, mut value: Value) -> Result<(), Stop> {
        let bits = ty.bits().max(8);
        if ty == Scalar::Bool {
            value = Value::new(8, value.raw.addr);
        }
        assert_eq!(bits, value.bits, "a store writes its type");
        Ok(self.memory.write(addr.raw, bits / 8, value.raw)?)
    }

    fn eval_expr(&mut self, e: &Expr) -> Result<Value, Stop> {
        Ok(match &*e.kind {
            ExprKind::Int(value) => Value::new(e.ty.bits(), *value as u64),
            ExprKind::Float(value) if value.0.is_nan() => match e.ty {
                Scalar::Float(Float::F32) => Value::from_f32(f32::NAN),
                _ => Value::from_f64(f64::NAN),
            },
            ExprKind::Float(value) => match e.ty {
                Scalar::Float(Float::F32) => Value::from_f32(value.0 as f32),
                _ => Value::from_f64(value.0),
            },
            ExprKind::Bool(value) => Value::bool(*value),
            ExprKind::Load(place) => {
                if let Local::Scalar(_) = self.local_kind(place.local) {
                    self.get_local(place.local)?
                } else {
                    let addr = self.eval_address(place)?;
                    self.load_scalar(addr, e.ty)?
                }
            }
            ExprKind::Address(place) => self.eval_address(place)?,
            ExprKind::Data(bytes) => Value::address(self.memory.constant(bytes)),
            ExprKind::NotNull(local) => Value::bool(self.base_address(*local)?.raw.addr != 0),
            ExprKind::Neg(value) => {
                let value = self.eval_expr(value)?;
                match e.ty {
                    Scalar::Float(float) => {
                        Value::new(value.bits, value.raw.addr ^ (1 << (float.bits() - 1)))
                    }
                    _ => Value::new(value.bits, 0_u64.wrapping_sub(value.raw.addr)),
                }
            }
            ExprKind::Not(value) => Value::bool(self.eval_expr(value)?.raw.addr == 0),
            ExprKind::Binary(op, a, b) => {
                let (a, b) = (self.eval_expr(a)?, self.eval_expr(b)?);
                eval_binary(*op, e.ty, a, b)?
            }
            ExprKind::Compare(op, a, b) => {
                let ty = a.ty;
                let (a, b) = (self.eval_expr(a)?, self.eval_expr(b)?);
                eval_compare(*op, ty, a, b)
            }
            ExprKind::And(a, b) => {
                let a = self.eval_expr(a)?;
                if a.raw.addr != 0 {
                    self.eval_expr(b)?
                } else {
                    Value::bool(false)
                }
            }
            ExprKind::Or(a, b) => {
                let a = self.eval_expr(a)?;
                if a.raw.addr != 0 {
                    Value::bool(true)
                } else {
                    self.eval_expr(b)?
                }
            }
            ExprKind::If(test, a, b) => {
                let test = self.eval_expr(test)?;
                if test.raw.addr != 0 {
                    self.eval_expr(a)?
                } else {
                    self.eval_expr(b)?
                }
            }
            ExprKind::Convert(value) => {
                let from = value.ty;
                let value = self.eval_expr(value)?;
                eval_convert(from, e.ty, value)
            }
            ExprKind::Sqrt(value) => {
                let value = self.eval_expr(value)?;
                match e.ty {
                    Scalar::Float(Float::F64) => {
                        Value::from_f64(bits_to_f64(value.raw.addr).sqrt())
                    }
                    Scalar::Float(Float::F32) => {
                        Value::from_f32(bits_to_f32(value.raw.addr).sqrt())
                    }
                    _ => unreachable!("lowering takes roots of floats only"),
                }
            }
        })
    }

    fn log_site_index(&mut self, site: &Site) -> Value {
        let def = self.frame().def;
        let site = log_site(self.db, def, site);
        let index = self
            .manifest
            .log
            .iter()
            .flat_map(|log| &log.sites)
            .position(|other| *other == site);
        Value::new(32, index.expect("the manifest has every site") as u64)
    }

    fn exec_call(
        &mut self,
        dest: CallDest,
        callee: Callee<'db>,
        mut values: Vec<Value>,
    ) -> Result<(), Stop> {
        self.sweep();
        if let CallDest::Address(addr) = dest {
            values.insert(0, addr);
        }
        let result = match callee {
            Callee::Def(instance) => {
                let body = &lower(self.db, instance).function;
                self.run(body, instance.def(self.db), &values)?
            }
            Callee::Record => {
                let def = self.frame().def;
                self.run(&record(), def, &values)?
            }
            Callee::External { library, function } => {
                let library = &Project::get(self.db).libraries(self.db)[library as usize];
                let (name, _) = library
                    .exports
                    .iter()
                    .find(|(_, index)| **index == function)
                    .expect("`@extern` names an export");
                if library.name != "nox" {
                    return Err(Stop::Extern(format!("{}.{name}", library.name)));
                }
                self.call_kernel(name, &values)?
            }
        };
        match (dest, result) {
            (CallDest::Local(local), Some(result)) => self.set_local(local, result),
            (CallDest::Local(_), None) => {
                return Err(Stop::Fault("a call returns nothing".into()));
            }
            _ => {}
        }
        Ok(())
    }

    /// Calls a built-in text kernel on checked buffers, if `name` is one.
    fn call_text_kernel(&mut self, name: &str, args: &[Value]) -> Result<KernelResult, Stop> {
        let arg_u64 = |i: usize| args[i].raw.addr;
        let usize_value = |x: usize| KernelResult::Handled(Some(Value::new(32, x as u64)));
        if name == "text_len" {
            let bytes = self.memory.read_bytes(args[0].raw, arg_u64(1) as usize)?;
            // SAFETY: `bytes` is borrowed for the duration of the call.
            return Ok(usize_value(unsafe {
                text::text_len(bytes.as_ptr(), bytes.len())
            }));
        }
        if name.starts_with("parse_") {
            let s = self.memory.read_bytes(args[1].raw, arg_u64(2) as usize)?;
            let Some((value, found)) = text::call_parse(name, &s) else {
                return Ok(KernelResult::NotFound);
            };
            self.memory.fill(args[0].raw, &value)?;
            return Ok(KernelResult::Handled(Some(Value::bool(found))));
        }
        if !name.starts_with("write_") {
            return Ok(KernelResult::NotFound);
        }
        let size = arg_u64(args.len() - 1);
        let room = size.saturating_sub(1);
        let before = arg_u64(1).min(room);
        if name == "write_end" {
            let mut bytes = self.memory.read_bytes(args[0].raw, before as usize)?;
            bytes.resize(size as usize, 0xAA);
            // SAFETY: `bytes` is borrowed for the call and has `size` bytes.
            unsafe { text::write_end(bytes.as_mut_ptr(), arg_u64(1) as usize, bytes.len()) };
            self.memory.fill(args[0].raw, &bytes)?;
            return Ok(KernelResult::Handled(None));
        }
        let mut bytes = vec![0; size as usize];
        let (out, len) = (bytes.as_mut_ptr(), arg_u64(1) as usize);
        let style_idx = args.len() - 4;
        let fill = arg_u64(style_idx) as u32;
        let width = arg_u64(style_idx + 1) as usize;
        let style = arg_u64(style_idx + 2) as u32;
        let buf_len = bytes.len();
        // SAFETY: `bytes` (and `s` for `write_text`) are borrowed for the call.
        let after = unsafe {
            match name {
                "write_text" => {
                    let s = self.memory.read_bytes(args[2].raw, arg_u64(3) as usize)?;
                    text::write_text(out, len, s.as_ptr(), s.len(), fill, width, style, buf_len)
                }
                "write_number_f32" => {
                    let x = f32::from_bits(arg_u64(2) as u32);
                    text::write_number_f32(out, len, x, fill, width, style, buf_len)
                }
                "write_number_f64" => {
                    let x = f64::from_bits(arg_u64(2));
                    text::write_number_f64(out, len, x, fill, width, style, buf_len)
                }
                "write_number_i64" => {
                    let x = arg_u64(2).cast_signed();
                    text::write_number_i64(out, len, x, fill, width, style, buf_len)
                }
                "write_number_u64" => {
                    text::write_number_u64(out, len, arg_u64(2), fill, width, style, buf_len)
                }
                _ => return Ok(KernelResult::NotFound),
            }
        };
        let written_range = before..(after as u64).min(room);
        if written_range.start < written_range.end {
            let slice = &bytes[written_range.start as usize..written_range.end as usize];
            self.memory
                .fill(args[0].raw.offset(written_range.start), slice)?;
        }
        Ok(usize_value(after))
    }

    /// Calls a built-in `nox` math, text, or matrix kernel on checked buffers.
    fn call_kernel(&mut self, name: &str, args: &[Value]) -> Result<Option<Value>, Stop> {
        let bits: Vec<u64> = args.iter().map(|arg| arg.raw.addr).collect();
        if let Some(result) = kernels::call_math(name, &bits) {
            return Ok(Some(Value::new(args[0].bits, result)));
        }
        if let KernelResult::Handled(result) = self.call_text_kernel(name, args)? {
            return Ok(result);
        }
        let Some((op_name, elem_ty)) = name.rsplit_once('_') else {
            return Err(Stop::Extern(name.into()));
        };
        let stride: u32 = match (op_name, elem_ty) {
            (_, "f32") => 4,
            (_, "f64") => 8,
            ("matmul", "u8") => 1,
            ("matmul", "u16") => 2,
            ("matmul", "u32") => 4,
            ("matmul", "u64") => 8,
            _ => return Err(Stop::Extern(name.into())),
        };
        let expected_args = match op_name {
            "matmul" => 6,
            "transpose" => 4,
            "inverse" | "cholesky" => 3,
            _ => return Err(Stop::Extern(name.into())),
        };
        if args.len() != expected_args {
            return Err(Stop::Fault(format!(
                "kernel `{name}` received {} arguments, expected {expected_args}",
                args.len()
            )));
        }
        let dim_start = if op_name == "matmul" { 3 } else { 2 };
        let dims: Vec<usize> = args[dim_start..]
            .iter()
            .map(|arg| {
                usize::try_from(arg.raw.addr)
                    .map_err(|_| Stop::Fault("kernel dimension overflow".into()))
            })
            .collect::<Result<_, _>>()?;
        let checked_mul = |a: usize, b: usize| {
            a.checked_mul(b)
                .ok_or_else(|| Stop::Fault("kernel element count overflow".into()))
        };
        let (out_elems, inputs) = match (op_name, &dims[..]) {
            ("matmul", [rows, inner, cols]) => (
                checked_mul(*rows, *cols)?,
                vec![
                    (args[1].raw, checked_mul(*rows, *inner)?),
                    (args[2].raw, checked_mul(*inner, *cols)?),
                ],
            ),
            ("transpose", [rows, cols]) => (
                checked_mul(*rows, *cols)?,
                vec![(args[1].raw, checked_mul(*rows, *cols)?)],
            ),
            ("inverse" | "cholesky", [n]) => (
                checked_mul(*n, *n)?,
                vec![(args[1].raw, checked_mul(*n, *n)?)],
            ),
            _ => return Err(Stop::Extern(name.into())),
        };
        let byte_len = checked_mul(out_elems, stride as usize)?;
        let out_bytes = u64::try_from(byte_len)
            .map_err(|_| Stop::Fault("kernel byte length overflow".into()))?;
        let out_borrow = self
            .memory
            .borrow(args[0].raw, out_bytes, Access::Exclusive, true)?;
        let mut input_bytes = Vec::with_capacity(inputs.len());
        for (src, elems) in inputs {
            let src_bytes = match checked_mul(elems, stride as usize) {
                Ok(n) => n,
                Err(err) => {
                    self.memory.release(out_borrow);
                    return Err(err);
                }
            };
            match self.memory.read_bytes(src, src_bytes) {
                Ok(bytes) => input_bytes.push(bytes),
                Err(err) => {
                    self.memory.release(out_borrow);
                    return Err(err.into());
                }
            }
        }
        let (status, result_bytes) =
            run_matrix_kernel(op_name, elem_ty, &dims, out_elems, &input_bytes);
        let fill_res = self.memory.fill(out_borrow, &result_bytes);
        self.memory.release(out_borrow);
        fill_res?;
        Ok(status.map(Value::bool))
    }
}

fn run_matrix_kernel(
    op_name: &str,
    elem_ty: &str,
    dims: &[usize],
    out_elems: usize,
    inputs: &[Vec<u8>],
) -> (Option<bool>, Vec<u8>) {
    macro_rules! run_floats {
        ($float:ty, $matmul:ident, $transpose:ident, $inverse:ident, $cholesky:ident) => {{
            let decode = |bytes: &[u8]| -> Vec<$float> {
                bytes
                    .chunks_exact(size_of::<$float>())
                    .map(|chunk| <$float>::from_le_bytes(chunk.try_into().expect("exact chunk")))
                    .collect()
            };
            let decoded: Vec<_> = inputs.iter().map(|b| decode(b)).collect();
            let mut result = vec![<$float>::NAN; out_elems];
            let (to_ptr, from_ptr) = (result.as_mut_ptr(), decoded[0].as_ptr());
            // SAFETY: `result` and `decoded` were allocated with checked
            // lengths matching `dims`.
            let found = unsafe {
                match (op_name, dims) {
                    ("matmul", [rows, inner, cols]) => {
                        kernels::$matmul(
                            to_ptr,
                            from_ptr,
                            decoded[1].as_ptr(),
                            *rows,
                            *inner,
                            *cols,
                        );
                        None
                    }
                    ("transpose", [rows, cols]) => {
                        kernels::$transpose(to_ptr, from_ptr, *rows, *cols);
                        None
                    }
                    ("inverse", [n]) => Some(kernels::$inverse(to_ptr, from_ptr, *n)),
                    (_, dims) => Some(kernels::$cholesky(to_ptr, from_ptr, dims[0])),
                }
            };
            let bytes = result.iter().flat_map(|x| x.to_le_bytes()).collect();
            (found, bytes)
        }};
    }
    macro_rules! run_integers {
        ($int:ty, $matmul:ident) => {{
            let decode = |bytes: &[u8]| -> Vec<$int> {
                bytes
                    .chunks_exact(size_of::<$int>())
                    .map(|chunk| <$int>::from_le_bytes(chunk.try_into().expect("exact chunk")))
                    .collect()
            };
            let (left, right) = (decode(&inputs[0]), decode(&inputs[1]));
            let mut result = vec![0; out_elems];
            // SAFETY: `result`, `left`, and `right` have checked lengths matching `dims`.
            unsafe {
                kernels::$matmul(
                    result.as_mut_ptr(),
                    left.as_ptr(),
                    right.as_ptr(),
                    dims[0],
                    dims[1],
                    dims[2],
                );
            }
            let bytes = result.iter().flat_map(|x: &$int| x.to_le_bytes()).collect();
            (None, bytes)
        }};
    }
    match elem_ty {
        "u8" => run_integers!(u8, matmul_u8),
        "u16" => run_integers!(u16, matmul_u16),
        "u32" => run_integers!(u32, matmul_u32),
        "u64" => run_integers!(u64, matmul_u64),
        "f32" => run_floats!(f32, matmul_f32, transpose_f32, inverse_f32, cholesky_f32),
        _ => run_floats!(f64, matmul_f64, transpose_f64, inverse_f64, cholesky_f64),
    }
}

fn eval_binary(op: Op, ty: Scalar, a: Value, b: Value) -> Result<Value, Stop> {
    assert_eq!(a.bits, b.bits, "{op:?} requires matching operand widths");
    if let Scalar::Float(float) = ty {
        return Ok(eval_float_binary(op, float, a.raw.addr, b.raw.addr));
    }
    let (ua, ub) = (a.raw.addr, b.raw.addr);
    let bits = a.bits;
    let same = |value| Value::new(bits, value);
    let is_signed = matches!(ty, Scalar::Int(int) if int.is_signed());
    Ok(match op {
        Op::Add => same(ua.wrapping_add(ub)),
        Op::Sub => same(ua.wrapping_sub(ub)),
        Op::Mul => same(ua.wrapping_mul(ub)),
        Op::And => same(ua & ub),
        Op::Or => same(ua | ub),
        Op::Xor => same(ua ^ ub),
        Op::Shl => {
            let by = ub & (u64::from(bits) - 1);
            same(ua << by)
        }
        Op::Shr => {
            let by = ub & (u64::from(bits) - 1);
            if is_signed {
                same((a.signed() >> by).cast_unsigned())
            } else {
                same(ua >> by)
            }
        }
        Op::FloorDiv | Op::Mod => {
            if ub == 0 {
                return Err(Stop::Trap(DIVIDED_BY_ZERO));
            }
            let is_div = op == Op::FloorDiv;
            if !is_signed {
                return Ok(same(if is_div { ua / ub } else { ua % ub }));
            }
            let (sa, sb) = (a.signed(), b.signed());
            if sb == -1 {
                return Ok(same(if is_div { 0_u64.wrapping_sub(ua) } else { 0 }));
            }
            let mut quot = sa / sb;
            let mut rem = sa % sb;
            if rem != 0 && (rem ^ sb) < 0 {
                quot -= 1;
                rem += sb;
            }
            same((if is_div { quot } else { rem }).cast_unsigned())
        }
        Op::Div | Op::Min | Op::Max => unreachable!("integer operand with float operator {op:?}"),
    })
}

fn eval_float_binary(op: Op, float: Float, a: u64, b: u64) -> Value {
    match float {
        Float::F64 => {
            let (fa, fb) = (bits_to_f64(a), bits_to_f64(b));
            Value::from_f64(match op {
                Op::Add => fa + fb,
                Op::Sub => fa - fb,
                Op::Mul => fa * fb,
                Op::Div => fa / fb,
                Op::Min => min_ieee(fa, fb),
                Op::Max => -min_ieee(-fa, -fb),
                _ => unreachable!("float operand with integer operator {op:?}"),
            })
        }
        Float::F32 => {
            let (fa, fb) = (bits_to_f32(a), bits_to_f32(b));
            Value::from_f32(match op {
                Op::Add => fa + fb,
                Op::Sub => fa - fb,
                Op::Mul => fa * fb,
                Op::Div => fa / fb,
                // `f64` represents every `f32` value exactly.
                Op::Min => min_ieee(fa.into(), fb.into()) as f32,
                Op::Max => -min_ieee((-fa).into(), (-fb).into()) as f32,
                _ => unreachable!("float operand with integer operator {op:?}"),
            })
        }
    }
}

fn eval_compare(op: CompareOp, ty: Scalar, a: Value, b: Value) -> Value {
    let result = match ty {
        Scalar::Float(float) => {
            let (fa, fb) = (
                bits_to_f64_widened(float, a.raw.addr),
                bits_to_f64_widened(float, b.raw.addr),
            );
            match op {
                CompareOp::Eq => fa == fb,
                CompareOp::Ne => fa != fb,
                CompareOp::Lt => fa < fb,
                CompareOp::Le => fa <= fb,
                CompareOp::Gt => fa > fb,
                CompareOp::Ge => fa >= fb,
            }
        }
        Scalar::Int(int) if int.is_signed() => {
            let (sa, sb) = (a.signed(), b.signed());
            match op {
                CompareOp::Eq => sa == sb,
                CompareOp::Ne => sa != sb,
                CompareOp::Lt => sa < sb,
                CompareOp::Le => sa <= sb,
                CompareOp::Gt => sa > sb,
                CompareOp::Ge => sa >= sb,
            }
        }
        _ => {
            let (ua, ub) = (a.raw.addr, b.raw.addr);
            match op {
                CompareOp::Eq => ua == ub,
                CompareOp::Ne => ua != ub,
                CompareOp::Lt => ua < ub,
                CompareOp::Le => ua <= ub,
                CompareOp::Gt => ua > ub,
                CompareOp::Ge => ua >= ub,
            }
        }
    };
    Value::bool(result)
}

fn eval_convert(from: Scalar, to: Scalar, value: Value) -> Value {
    let (old_bits, new_bits) = (from.bits(), to.bits());
    match (from, to) {
        (Scalar::Float(a), Scalar::Float(b)) if a == b => value,
        (Scalar::Float(Float::F32), Scalar::Float(Float::F64)) => {
            Value::from_f64(bits_to_f32(value.raw.addr).into())
        }
        (Scalar::Float(Float::F64), Scalar::Float(Float::F32)) => {
            Value::from_f32(bits_to_f64(value.raw.addr) as f32)
        }
        (Scalar::Float(float), Scalar::Int(int)) if int.is_signed() => {
            let limit = i64::MAX >> (64 - new_bits);
            let converted = bits_to_f64_widened(float, value.raw.addr) as i64;
            Value::new(new_bits, converted.clamp(-limit - 1, limit).cast_unsigned())
        }
        (Scalar::Float(float), Scalar::Int(_)) => {
            let converted = bits_to_f64_widened(float, value.raw.addr) as u64;
            Value::new(new_bits, converted.min(mask(new_bits)))
        }
        (Scalar::Int(int), Scalar::Float(Float::F64)) if int.is_signed() => {
            Value::from_f64(value.signed() as f64)
        }
        (Scalar::Int(int), Scalar::Float(Float::F32)) if int.is_signed() => {
            Value::from_f32(value.signed() as f32)
        }
        (_, Scalar::Float(Float::F64)) => Value::from_f64(value.raw.addr as f64),
        (_, Scalar::Float(Float::F32)) => Value::from_f32(value.raw.addr as f32),
        _ if new_bits < old_bits => Value::new(new_bits, value.raw.addr),
        (Scalar::Int(int), _) if int.is_signed() && new_bits > old_bits => {
            Value::new(new_bits, value.signed().cast_unsigned())
        }
        _ => Value::new(new_bits, value.raw.addr),
    }
}

fn mask(bits: u32) -> u64 {
    u64::MAX >> (64 - bits)
}

fn bits_to_f64(bits: u64) -> f64 {
    f64::from_bits(bits)
}

fn bits_to_f32(bits: u64) -> f32 {
    f32::from_bits(bits as u32)
}

fn bits_to_f64_widened(float: Float, bits: u64) -> f64 {
    match float {
        Float::F32 => bits_to_f32(bits).into(),
        Float::F64 => bits_to_f64(bits),
    }
}

/// Returns the smaller value, propagating NaN and ordering `-0.0 < +0.0`.
fn min_ieee(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a < b || a == b && a.is_sign_negative() {
        a
    } else {
        b
    }
}
