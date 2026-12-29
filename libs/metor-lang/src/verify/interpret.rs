//! Runs MIR, and stops at anything a sound program never does.
//!
//! The backends trust that lowering and the borrow checker are right. This
//! does not: it finds an access outside a value, a read of bytes that nothing
//! wrote, a value used after it moved or ended, and a borrow that conflicts
//! with another.

use std::borrow::Cow;
use std::collections::HashMap;

use salsa::Database;

use super::memory::{Access, Address, Fault, Memory};
use super::semantics::{self, ADDRESS, Done, Eval, Leave, Machine, Prim, To, float_width, width};
use crate::db::{Def, Instance, Project};
use crate::describe::log_site;
use crate::entry::{LOG_HEADER, LOG_SIZE, record};
use crate::lower::lower;
use crate::manifest::Manifest;
use crate::mir::{Borrow, Callee, Function, Local, Note, Scalar, Site, Stmt};
use crate::native::STACK_OVERFLOW;
use crate::types::Float;
use crate::{kernels, text};

/// Why a call did not return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It stopped itself, with one of [`native`](crate::native)'s reasons.
    Trap(i32),
    /// It did what no sound program does. This is a bug in the compiler.
    Fault(String),
    /// It ran for too long.
    Steps,
    /// It calls something that only runs when compiled.
    Extern(String),
}

impl From<Fault> for Stop {
    fn from(Fault(message): Fault) -> Self {
        Stop::Fault(message)
    }
}

/// Calls can nest this deep, and use this many bytes of locals.
const MAX_DEPTH: usize = 200;
const MAX_STACK: u32 = 64 * 1024;
/// How many borrows there can be before looking for unused ones.
const MAX_BORROWS: usize = 256;

#[derive(Clone, Copy, Debug)]
pub(super) struct Value {
    pub bits: u32,
    /// The value, or the address and where it came from.
    pub raw: Address,
}

impl Value {
    pub(super) fn new(bits: u32, value: u64) -> Value {
        let at = value & (u64::MAX >> (64 - bits));
        let raw = Address { at, origin: None };
        Value { bits, raw }
    }

    pub(super) fn address(raw: Address) -> Value {
        Value { bits: ADDRESS, raw }
    }

    fn signed(self) -> i64 {
        let up = 64 - self.bits;
        (self.raw.at << up).cast_signed() >> up
    }
}

/// What a function's body is, if not what lowering says.
pub(super) type Bodies<'a, 'db> = HashMap<Instance<'db>, &'a Function<'db>>;

struct Frame<'db> {
    locals: Vec<Local>,
    /// A scalar's value, or a pointer, or the address of a local in memory.
    values: Vec<Value>,
    /// Whether each local has been initialized (always true for params and memory slots).
    initialized: Vec<bool>,
    def: Def<'db>,
    leave: Option<Leave<Value>>,
}

pub(super) struct Interpreter<'a, 'db> {
    pub db: &'db dyn Database,
    pub memory: &'a mut Memory,
    /// The log, if anything logs.
    pub log: Address,
    pub manifest: &'a Manifest,
    pub bodies: &'a Bodies<'a, 'db>,
    pub steps: u64,
    frames: Vec<Frame<'db>>,
    stack: u32,
}

impl<'a, 'db> Interpreter<'a, 'db> {
    pub(super) fn new(
        db: &'db dyn Database,
        memory: &'a mut Memory,
        log: Address,
        manifest: &'a Manifest,
        bodies: &'a Bodies<'a, 'db>,
    ) -> Self {
        Interpreter {
            db,
            memory,
            log,
            manifest,
            bodies,
            steps: 2_000_000,
            frames: Vec::new(),
            stack: 0,
        }
    }

    /// Calls a function, returning its scalar result.
    pub(super) fn run(
        &mut self,
        function: &Function<'db>,
        def: Def<'db>,
        args: &[Value],
    ) -> Result<Option<Value>, Stop> {
        if args.len() != function.params {
            return Err(Stop::Fault(format!(
                "call passed {} arguments, expected {}",
                args.len(),
                function.params
            )));
        }
        let mut values = Vec::with_capacity(function.locals.len());
        let mut initialized = vec![true; function.params];
        initialized.reserve(function.locals.len().saturating_sub(function.params));
        let mut held = Vec::new();
        for (i, borrow) in function.borrows.iter().enumerate() {
            let len = args.get(i + 1).map_or(0, |len| len.raw.at);
            match self.enter(*borrow, args[i], len, &mut held) {
                Ok(v) => values.push(v),
                Err(err) => {
                    for (address, _) in held {
                        self.memory.release(address);
                    }
                    return Err(err);
                }
            }
        }
        let mut frame = 0_u32;
        let mut allocated = Vec::new();
        for (i, local) in function.locals.iter().enumerate().skip(function.params) {
            let (val, init) = match local {
                Local::Scalar(scalar) => (Value::new(width(*scalar), 0), false),
                Local::Pointer => (Value::new(ADDRESS, 0), false),
                Local::Memory { size, .. } => {
                    frame = frame.saturating_add(*size);
                    let name = format!("`{}`'s local {i}", def.name(self.db));
                    if self.stack.saturating_add(frame) > MAX_STACK {
                        for addr in allocated {
                            self.memory.end(addr);
                        }
                        for (address, _) in held {
                            self.memory.release(address);
                        }
                        return Err(Stop::Trap(STACK_OVERFLOW));
                    }
                    let addr = self.memory.make(name, *size);
                    allocated.push(addr);
                    (Value::address(addr), true)
                }
            };
            values.push(val);
            initialized.push(init);
        }
        if self.frames.len() == MAX_DEPTH {
            for addr in allocated {
                self.memory.end(addr);
            }
            for (address, _) in held {
                self.memory.release(address);
            }
            return Err(Stop::Trap(STACK_OVERFLOW));
        }
        self.stack += frame;
        self.frames.push(Frame {
            locals: function.locals.clone(),
            values,
            initialized,
            def,
            leave: None,
        });
        let run_result = self.block(&function.body);
        let done = self.frames.pop().expect("pushed above");
        self.stack -= frame;
        for addr in allocated {
            self.memory.end(addr);
        }
        if let Err(err) = run_result {
            for (address, _) in held {
                self.memory.release(address);
            }
            return Err(err);
        }
        let result = match done.leave {
            Some(Leave::Return(result)) => result,
            None if function.result.is_none() => None,
            _ => {
                for (address, _) in held {
                    self.memory.release(address);
                }
                return Err(Stop::Fault("a path does not return".into()));
            }
        };
        let bits = |value: Option<u32>| value.unwrap_or(0);
        if bits(result.map(|value| value.bits)) != bits(function.result.map(width)) {
            for (address, _) in held {
                self.memory.release(address);
            }
            return Err(Stop::Fault("the result has another type".into()));
        }
        for (address, gone) in held {
            if gone > 0 {
                self.memory.forget(address, gone)?;
            }
            self.memory.release(address);
        }
        Ok(result)
    }

    /// Borrows what an argument points to until the call returns.
    fn enter(
        &mut self,
        borrow: Borrow,
        arg: Value,
        len: u64,
        held: &mut Vec<(Address, u64)>,
    ) -> Result<Value, Stop> {
        let (size, access) = match borrow {
            Borrow::None => return Ok(arg),
            // An optional one that is absent.
            _ if arg.raw.at == 0 => return Ok(arg),
            Borrow::Shared(size) => (size.into(), Access::Shared),
            Borrow::View(stride) => (len * u64::from(stride), Access::Shared),
            Borrow::Exclusive(size) | Borrow::Out(size) | Borrow::Owned(size) => {
                (size.into(), Access::Exclusive)
            }
        };
        let address = self.memory.borrow(arg.raw, size, access, true)?;
        if let Borrow::Out(_) = borrow {
            self.memory.forget(address, size)?;
        }
        let gone = matches!(borrow, Borrow::Owned(_)).then_some(size);
        held.push((address, gone.unwrap_or(0)));
        Ok(Value::address(address))
    }

    fn frame(&mut self) -> &mut Frame<'db> {
        self.frames.last_mut().expect("a call is running")
    }

    fn sweep(&mut self) {
        if self.memory.borrowed() > MAX_BORROWS {
            let frames = self.frames.iter();
            let values = frames.flat_map(|frame| frame.values.iter().map(|value| value.raw));
            self.memory.sweep(values);
        }
    }

    /// Calls one of the kernels for text, if `name` is one. Each checks all that
    /// the kernel reads and writes.
    fn text_kernel(&mut self, name: &str, args: &[Value]) -> Result<Option<Option<Value>>, Stop> {
        let int = |i: usize| args[i].raw.at;
        let mut read = |i: usize, len: u64| -> Result<Vec<u8>, Stop> {
            let mut bytes = Vec::with_capacity(len as usize);
            for at in 0..len {
                let byte = self.memory.read(args[i].raw.offset(at), 1)?;
                bytes.push(byte.at as u8);
            }
            Ok(bytes)
        };
        let usize_ = |x: usize| Some(Some(Value::new(32, x as u64)));
        if name == "text_len" {
            let bytes = read(0, int(1))?;
            // SAFETY: `bytes` is borrowed for the call.
            return Ok(usize_(unsafe {
                text::text_len(bytes.as_ptr(), bytes.len())
            }));
        }
        if name.starts_with("parse_") {
            let s = read(1, int(2))?;
            let Some((value, found)) = text::call_parse(name, &s) else {
                return Ok(None);
            };
            self.memory.fill(args[0].raw, &value)?;
            return Ok(Some(Some(Value::new(1, found.into()))));
        }
        if !name.starts_with("write_") {
            return Ok(None);
        }
        let size = int(args.len() - 1);
        let room = size.saturating_sub(1);
        let before = int(1).min(room);
        if name == "write_end" {
            let mut bytes = read(0, before)?;
            bytes.resize(size as usize, 0xAA);
            // SAFETY: `bytes` is borrowed for the call, and has `size` bytes.
            unsafe { text::write_end(bytes.as_mut_ptr(), int(1) as usize, bytes.len()) };
            self.memory.fill(args[0].raw, &bytes)?;
            return Ok(Some(None));
        }
        let mut bytes = vec![0; size as usize];
        let (out, len) = (bytes.as_mut_ptr(), int(1) as usize);
        let style = args.len() - 4;
        let (fill, width) = (int(style) as u32, int(style + 1) as usize);
        let (style, size) = (int(style + 2) as u32, bytes.len());
        // SAFETY: `bytes` and `s` are borrowed for the calls, and `bytes` has
        // `size` bytes.
        let after = unsafe {
            match name {
                "write_text" => {
                    let s = read(2, int(3))?;
                    text::write_text(out, len, s.as_ptr(), s.len(), fill, width, style, size)
                }
                "write_number_f32" => {
                    let x = f32::from_bits(int(2) as u32);
                    text::write_number_f32(out, len, x, fill, width, style, size)
                }
                "write_number_f64" => {
                    let x = f64::from_bits(int(2));
                    text::write_number_f64(out, len, x, fill, width, style, size)
                }
                "write_number_i64" => {
                    let x = int(2).cast_signed();
                    text::write_number_i64(out, len, x, fill, width, style, size)
                }
                "write_number_u64" => {
                    text::write_number_u64(out, len, int(2), fill, width, style, size)
                }
                _ => return Ok(None),
            }
        };
        let new = before..(after as u64).min(room);
        if new.start < new.end {
            let bytes = &bytes[new.start as usize..new.end as usize];
            self.memory.fill(args[0].raw.offset(new.start), bytes)?;
        }
        Ok(usize_(after))
    }

    /// Calls one of `nox`'s matrix kernels on copied buffers with checked bounds.
    fn kernel(&mut self, name: &str, args: &[Value]) -> Result<Option<Value>, Stop> {
        let bits: Vec<u64> = args.iter().map(|arg| arg.raw.at).collect();
        if let Some(result) = kernels::call_math(name, &bits) {
            return Ok(Some(Value::new(args[0].bits, result)));
        }
        if let Some(result) = self.text_kernel(name, args)? {
            return Ok(result);
        }
        let Some((what, number)) = name.rsplit_once('_') else {
            return Err(Stop::Extern(name.into()));
        };
        let stride: u32 = match (what, number) {
            (_, "f32") => 4,
            (_, "f64") => 8,
            ("matmul", "u8") => 1,
            ("matmul", "u16") => 2,
            ("matmul", "u32") => 4,
            ("matmul", "u64") => 8,
            _ => return Err(Stop::Extern(name.into())),
        };
        let min_args = match what {
            "matmul" => 6,
            "transpose" => 4,
            "inverse" | "cholesky" => 3,
            _ => return Err(Stop::Extern(name.into())),
        };
        if args.len() != min_args {
            return Err(Stop::Fault(format!(
                "kernel `{name}` received {} arguments, expected {min_args}",
                args.len()
            )));
        }
        let at = |i: usize| args[i].raw;
        let sizes = |from: usize| -> Result<Vec<usize>, Stop> {
            args[from..]
                .iter()
                .map(|arg| {
                    usize::try_from(arg.raw.at)
                        .map_err(|_| Stop::Fault("kernel dimension overflow".into()))
                })
                .collect()
        };
        let sizes: Vec<usize> = match what {
            "matmul" => sizes(3)?,
            _ => sizes(2)?,
        };
        let mul = |a: usize, b: usize| {
            a.checked_mul(b)
                .ok_or_else(|| Stop::Fault("kernel element count overflow".into()))
        };
        let (out, inputs) = match (what, &sizes[..]) {
            ("matmul", [rows, inner, cols]) => (
                mul(*rows, *cols)?,
                vec![(at(1), mul(*rows, *inner)?), (at(2), mul(*inner, *cols)?)],
            ),
            ("transpose", [rows, cols]) => (mul(*rows, *cols)?, vec![(at(1), mul(*rows, *cols)?)]),
            ("inverse" | "cholesky", [n]) => (mul(*n, *n)?, vec![(at(1), mul(*n, *n)?)]),
            _ => return Err(Stop::Extern(name.into())),
        };
        let byte_len = mul(out, stride as usize)?;
        let bytes = u64::try_from(byte_len)
            .map_err(|_| Stop::Fault("kernel byte length overflow".into()))?;
        let to = self.memory.borrow(at(0), bytes, Access::Exclusive, true)?;
        let mut words = Vec::new();
        for (from, len) in inputs {
            let mut buf = Vec::with_capacity(len);
            for i in 0..len {
                match self
                    .memory
                    .read(from.offset(i as u64 * u64::from(stride)), stride)
                {
                    Ok(word) => buf.push(word.at),
                    Err(err) => {
                        self.memory.release(to);
                        return Err(err.into());
                    }
                }
            }
            words.push(buf);
        }
        macro_rules! run {
            ($float:ty, $bits:ty, $matmul:ident, $transpose:ident, $inverse:ident, $cholesky:ident) => {{
                let floats = |words: &Vec<u64>| -> Vec<$float> {
                    words
                        .iter()
                        .map(|word| <$float>::from_bits(*word as $bits))
                        .collect()
                };
                let inputs: Vec<_> = words.iter().map(floats).collect();
                let mut result = vec![<$float>::NAN; out];
                let (to_ptr, from_ptr) = (result.as_mut_ptr(), inputs[0].as_ptr());
                // SAFETY: `result` and `inputs` were allocated with checked
                // lengths matching the exact dimensions passed to the kernel.
                let found = unsafe {
                    match (what, &sizes[..]) {
                        ("matmul", [rows, inner, cols]) => {
                            kernels::$matmul(
                                to_ptr,
                                from_ptr,
                                inputs[1].as_ptr(),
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
                        (_, sizes) => Some(kernels::$cholesky(to_ptr, from_ptr, sizes[0])),
                    }
                };
                let result = result.iter().flat_map(|x| x.to_le_bytes());
                (found, result.collect::<Vec<u8>>())
            }};
        }
        macro_rules! run_integers {
            ($int:ty, $matmul:ident) => {{
                let ints =
                    |words: &Vec<u64>| words.iter().map(|word| *word as $int).collect::<Vec<_>>();
                let (left, right) = (ints(&words[0]), ints(&words[1]));
                let mut result = vec![0; out];
                // SAFETY: as for floats, and only `matmul` gets here.
                unsafe {
                    kernels::$matmul(
                        result.as_mut_ptr(),
                        left.as_ptr(),
                        right.as_ptr(),
                        sizes[0],
                        sizes[1],
                        sizes[2],
                    );
                }
                let result = result.iter().flat_map(|x: &$int| x.to_le_bytes());
                (None, result.collect::<Vec<u8>>())
            }};
        }
        let (found, result) = match number {
            "u8" => run_integers!(u8, matmul_u8),
            "u16" => run_integers!(u16, matmul_u16),
            "u32" => run_integers!(u32, matmul_u32),
            "u64" => run_integers!(u64, matmul_u64),
            "f32" => run!(
                f32,
                u32,
                matmul_f32,
                transpose_f32,
                inverse_f32,
                cholesky_f32
            ),
            _ => run!(
                f64,
                u64,
                matmul_f64,
                transpose_f64,
                inverse_f64,
                cholesky_f64
            ),
        };
        let fill_res = self.memory.fill(to, &result);
        self.memory.release(to);
        fill_res?;
        Ok(found.map(|found| Value::new(1, found.into())))
    }
}

impl<'db> Machine<'db> for Interpreter<'_, 'db> {
    type Value = Value;
    type Halt = Stop;

    fn kind(&self, local: u32) -> Local {
        self.frames.last().expect("a call is running").locals[local as usize]
    }

    fn constant(&mut self, bits: u32, value: u64) -> Value {
        Value::new(bits, value)
    }

    fn prim(&mut self, prim: Prim, args: &[Value]) -> Value {
        compute(prim, args)
    }

    fn get(&mut self, local: u32) -> Eval<'db, Self> {
        let frame = self.frame();
        if !frame.initialized[local as usize] {
            return Err(Stop::Fault(format!("read of unset local {local}")));
        }
        Ok(frame.values[local as usize])
    }

    fn set(&mut self, local: u32, value: Value) {
        let frame = self.frame();
        let slot = &mut frame.values[local as usize];
        assert_eq!(slot.bits, value.bits, "a local holds one type");
        *slot = value;
        frame.initialized[local as usize] = true;
    }

    fn slot(&mut self, local: u32) -> Value {
        self.frame().values[local as usize]
    }

    fn offset(&mut self, address: Value, by: Value) -> Value {
        Value::address(address.raw.offset(by.raw.at))
    }

    fn read(&mut self, at: &Value, ty: Scalar) -> Eval<'db, Self> {
        let bits = width(ty).max(8);
        let raw = self.memory.read(at.raw, bits / 8)?;
        if ty == Scalar::Bool && raw.at > 1 {
            return Err(Stop::Fault(format!("a `bool` holds {}", raw.at)));
        }
        Ok(Value { bits, raw })
    }

    fn write(&mut self, at: &Value, ty: Scalar, value: Value) -> Done<'db, Self> {
        let bits = width(ty).max(8);
        assert_eq!(bits, value.bits, "a store writes its type");
        Ok(self.memory.write(at.raw, bits / 8, value.raw)?)
    }

    fn copy(&mut self, to: &Value, from: &Value, size: u32) -> Done<'db, Self> {
        let apart = to.raw.at.abs_diff(from.raw.at);
        if apart != 0 && apart < size.into() {
            return Err(Stop::Fault("a copy overlaps itself".into()));
        }
        Ok(self.memory.copy(to.raw, from.raw, size.into())?)
    }

    fn shift(&mut self, to: &Value, from: &Value, size: &Value) -> Done<'db, Self> {
        Ok(self.memory.copy(to.raw, from.raw, size.raw.at)?)
    }

    fn zero(&mut self, at: &Value, size: u32) -> Done<'db, Self> {
        Ok(self.memory.fill(at.raw, &vec![0; size as usize])?)
    }

    fn require(&mut self, test: &Value, status: i32) -> Done<'db, Self> {
        if test.raw.at == 0 {
            return Err(Stop::Trap(status));
        }
        Ok(())
    }

    fn choose(
        &mut self,
        test: Value,
        then: impl FnOnce(&mut Self) -> Eval<'db, Self>,
        orelse: impl FnOnce(&mut Self) -> Eval<'db, Self>,
    ) -> Eval<'db, Self> {
        if test.raw.at != 0 {
            then(self)
        } else {
            orelse(self)
        }
    }

    fn site(&mut self, site: &Site) -> Value {
        let def = self.frame().def;
        let site = log_site(self.db, def, site);
        let mut sites = self.manifest.log.iter().flat_map(|log| &log.sites);
        let index = sites.position(|other| *other == site);
        Value::new(32, index.expect("the manifest has every site") as u64)
    }

    fn data(&mut self, bytes: &[u8]) -> Value {
        Value::address(self.memory.constant(bytes))
    }

    fn log(&mut self) -> Value {
        Value::address(self.log)
    }

    fn call(
        &mut self,
        to: To<Value>,
        callee: Callee<'db>,
        args: Vec<(Value, Scalar)>,
    ) -> Done<'db, Self> {
        self.sweep();
        let mut values: Vec<Value> = args.into_iter().map(|(value, _)| value).collect();
        if let To::Address(to) = to {
            values.insert(0, to);
        }
        let result = match callee {
            Callee::Def(instance) => {
                let body = match self.bodies.get(&instance) {
                    Some(body) => Cow::Borrowed(*body),
                    None => Cow::Borrowed(&lower(self.db, instance).function),
                };
                self.run(&body, instance.def(self.db), &values)?
            }
            Callee::Record => {
                let def = self.frame().def;
                self.run(&record(), def, &values)?
            }
            Callee::External { library, function } => {
                let library = &Project::get(self.db).libraries(self.db)[library as usize];
                let mut exports = library.exports.iter();
                let export = exports.find(|(_, index)| **index == function);
                let (name, _) = export.expect("`@extern` names an export");
                if library.name != "nox" {
                    return Err(Stop::Extern(format!("{}.{name}", library.name)));
                }
                self.kernel(name, &values)?
            }
        };
        match (to, result) {
            (To::Local(to), Some(result)) => self.set(to, result),
            (To::Local(_), None) => {
                return Err(Stop::Fault("a call returns nothing".into()));
            }
            _ => {}
        }
        Ok(())
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) -> Done<'db, Self> {
        for stmt in stmts {
            self.steps = self.steps.checked_sub(1).ok_or(Stop::Steps)?;
            semantics::stmt(self, stmt)?;
            if self.frame().leave.is_some() {
                break;
            }
        }
        Ok(())
    }

    fn branch(&mut self, test: Value, then: &[Stmt<'db>], orelse: &[Stmt<'db>]) -> Done<'db, Self> {
        self.block(if test.raw.at != 0 { then } else { orelse })
    }

    fn repeat(&mut self, body: &[Stmt<'db>]) -> Done<'db, Self> {
        loop {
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
        }
    }

    fn leave(&mut self, how: Leave<Value>) -> Done<'db, Self> {
        self.frame().leave = Some(how);
        Ok(())
    }

    fn note(&mut self, note: &Note) -> Done<'db, Self> {
        match note {
            Note::View { view, stride } => {
                let len = self.get(view + 1)?.raw.at;
                let at = self.get(*view)?.raw;
                let size = len * u64::from(*stride);
                let view_ = self.memory.borrow(at, size, Access::Shared, false)?;
                self.set(*view, Value::address(view_));
            }
            Note::Exclusive { to, size } => {
                let at = self.get(*to)?.raw;
                let size = (*size).into();
                let borrow = self.memory.borrow(at, size, Access::Exclusive, false)?;
                self.set(*to, Value::address(borrow));
            }
            Note::Changed { at, size } => {
                let at = semantics::address(self, at)?;
                self.memory.change(at.raw, (*size).into())?;
            }
            Note::Moved { at, size } => {
                let at = semantics::address(self, at)?;
                self.memory.forget(at.raw, (*size).into())?;
            }
        }
        Ok(())
    }
}

/// The log's size in memory.
pub(super) const LOG_BYTES: u32 = LOG_HEADER + LOG_SIZE;

/// Applies an operation.
pub(super) fn compute(prim: Prim, args: &[Value]) -> Value {
    let x = args[0];
    let a = x.raw.at;
    let b = args.get(1).map_or(0, |b| b.raw.at);
    let same = |value| Value::new(x.bits, value);
    let truth = |value: bool| Value::new(1, value.into());
    if !matches!(prim, Prim::Select) && args.len() == 2 {
        assert_eq!(x.bits, args[1].bits, "{prim:?} takes one type");
    }
    match prim {
        Prim::Add => same(a.wrapping_add(b)),
        Prim::Sub => same(a.wrapping_sub(b)),
        Prim::Mul => same(a.wrapping_mul(b)),
        Prim::And => same(a & b),
        Prim::Or => same(a | b),
        Prim::Xor => same(a ^ b),
        Prim::Shl => same(if b < x.bits.into() { a << b } else { 0 }),
        Prim::LShr => same(if b < x.bits.into() { a >> b } else { 0 }),
        Prim::AShr => {
            let by = b.min(u64::from(x.bits) - 1);
            same((x.signed() >> by).cast_unsigned())
        }
        Prim::UDiv => same(a / b),
        Prim::URem => same(a % b),
        Prim::SDiv => same((x.signed() / args[1].signed()).cast_unsigned()),
        Prim::SRem => same((x.signed() % args[1].signed()).cast_unsigned()),
        Prim::Eq => truth(a == b),
        Prim::ULt => truth(a < b),
        Prim::SLt => truth(x.signed() < args[1].signed()),
        Prim::Select => args[if a != 0 { 1 } else { 2 }],
        Prim::Trunc(bits) | Prim::ZExt(bits) => Value::new(bits, a),
        Prim::SExt(bits) => Value::new(bits, x.signed().cast_unsigned()),
        Prim::FNeg(float) => same(a ^ (1 << (float_width(float) - 1))),
        Prim::FAdd(Float::F64) => of(f(a) + f(b)),
        Prim::FSub(Float::F64) => of(f(a) - f(b)),
        Prim::FMul(Float::F64) => of(f(a) * f(b)),
        Prim::FDiv(Float::F64) => of(f(a) / f(b)),
        Prim::FMin(Float::F64) => of(least(f(a), f(b))),
        Prim::FMax(Float::F64) => of(-least(-f(a), -f(b))),
        Prim::FSqrt(Float::F64) => of(f(a).sqrt()),
        Prim::FAdd(Float::F32) => of32(f32_(a) + f32_(b)),
        Prim::FSub(Float::F32) => of32(f32_(a) - f32_(b)),
        Prim::FMul(Float::F32) => of32(f32_(a) * f32_(b)),
        Prim::FDiv(Float::F32) => of32(f32_(a) / f32_(b)),
        // `f64` holds every `f32`.
        Prim::FMin(Float::F32) => of32(least(f32_(a).into(), f32_(b).into()) as f32),
        Prim::FMax(Float::F32) => of32(-least((-f32_(a)).into(), (-f32_(b)).into()) as f32),
        Prim::FSqrt(Float::F32) => of32(f32_(a).sqrt()),
        Prim::FEq(float) => truth(wide(float, a) == wide(float, b)),
        Prim::FLt(float) => truth(wide(float, a) < wide(float, b)),
        Prim::FLe(float) => truth(wide(float, a) <= wide(float, b)),
        Prim::FToS(float, bits) => {
            let limit = i64::MAX >> (64 - bits);
            let value = wide(float, a) as i64;
            Value::new(bits, value.clamp(-limit - 1, limit).cast_unsigned())
        }
        Prim::FToU(float, bits) => {
            let value = wide(float, a) as u64;
            Value::new(bits, value.min(u64::MAX >> (64 - bits)))
        }
        Prim::SToF(_, Float::F64) => of(x.signed() as f64),
        Prim::SToF(_, Float::F32) => of32(x.signed() as f32),
        Prim::UToF(_, Float::F64) => of(a as f64),
        Prim::UToF(_, Float::F32) => of32(a as f32),
        Prim::FToF(Float::F32, _) => of(f32_(a).into()),
        Prim::FToF(Float::F64, _) => of32(f(a) as f32),
    }
}

fn f(bits: u64) -> f64 {
    f64::from_bits(bits)
}

fn f32_(bits: u64) -> f32 {
    f32::from_bits(bits as u32)
}

fn wide(float: Float, bits: u64) -> f64 {
    match float {
        Float::F32 => f32_(bits).into(),
        Float::F64 => f(bits),
    }
}

fn of(value: f64) -> Value {
    Value::new(64, value.to_bits())
}

fn of32(value: f32) -> Value {
    Value::new(32, value.to_bits().into())
}

/// The smaller one, or NaN if either is. -0 is below 0.
fn least(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a < b || a == b && a.is_sign_negative() {
        a
    } else {
        b
    }
}
