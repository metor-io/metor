//! Verification tools for catching compiler bugs in lowering and borrow checking.
//!
//! [`Program`] executes MIR under a borrow- and initialization-tracking
//! interpreter to catch unsoundness in lowering or the borrow checker.

mod interpret;
mod memory;
#[cfg(all(test, feature = "native"))]
mod tests;

use salsa::Database;

use crate::Compiler;
use crate::compiler::deep;
use crate::db::SourceFile;
use crate::entry::{Entry, entries};
use crate::manifest::Manifest;
use crate::mir::Local;
pub use interpret::Stop;
use interpret::{Interpreter, LOG_BYTES, Value};
use memory::{Address, Memory};

/// All exported entry points in `file`.
#[salsa::tracked(returns(ref))]
fn exports<'db>(db: &'db dyn Database, file: SourceFile) -> Vec<Entry<'db>> {
    entries(db, &[file]).all
}

/// A compiled module executed by the MIR interpreter over host-shared memory.
pub struct Program {
    compiler: Compiler,
    file: SourceFile,
    manifest: Manifest,
    memory: Memory,
    host: Address,
    log: Address,
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("manifest", &self.manifest)
            .field("base", &self.host.addr)
            .finish_non_exhaustive()
    }
}

impl Program {
    /// Interprets the module `name`, ignoring any compile diagnostics. Allocates
    /// `size` zero-initialized bytes of host memory.
    ///
    /// Returns `None` if no module named `name` exists.
    pub fn new(compiler: &Compiler, name: &str, size: u32) -> Option<Program> {
        let compiler = compiler.clone();
        let file = compiler.file(name)?;
        let manifest = crate::link::link(&compiler.db, file).manifest.clone();
        let mut memory = Memory::default();
        let mut alloc_zeroed = |name, size| {
            let addr = memory.allocate(name, size);
            memory.zero(addr, size).expect("newly allocated block");
            addr
        };
        let host = alloc_zeroed("the host's memory", size);
        let log = alloc_zeroed("the log", LOG_BYTES);
        Some(Program {
            compiler,
            file,
            manifest,
            memory,
            host,
            log,
        })
    }

    fn host_address(&self, offset: u32) -> Address {
        match offset {
            0 => Address::NULL,
            offset => self.host.offset(offset.into()),
        }
    }

    /// Returns the base address corresponding to host offset 0.
    pub fn base(&self) -> u64 {
        self.host.addr
    }

    /// Writes `bytes` into host memory starting at `offset`.
    ///
    /// # Panics
    ///
    /// Panics if `offset..offset + bytes.len()` lies outside the allocated host memory.
    pub fn write(&mut self, offset: u32, bytes: &[u8]) {
        let addr = self.host.offset(offset.into());
        self.memory.fill(addr, bytes).expect("within host memory");
    }

    /// Writes `bytes` into the log buffer starting at `offset`.
    ///
    /// # Panics
    ///
    /// Panics if `offset..offset + bytes.len()` lies outside the log buffer.
    pub fn write_log(&mut self, offset: u32, bytes: &[u8]) {
        let addr = self.log.offset(offset.into());
        self.memory.fill(addr, bytes).expect("within log buffer");
    }

    /// Writes the 8-byte address of host offset `to` (or null if `to == 0`) at
    /// host offset `offset`.
    ///
    /// # Panics
    ///
    /// Panics if `offset..offset + 8` lies outside the allocated host memory.
    pub fn write_pointer(&mut self, offset: u32, to: u32) {
        let addr = self.host.offset(offset.into());
        let target = self.host_address(to);
        self.memory
            .write(addr, 8, target)
            .expect("within host memory");
    }

    /// Reads `size` bytes of host memory starting at `offset`, with `None` for
    /// each byte that was never written. Returns an empty `Vec` if the range is
    /// out of bounds.
    pub fn read(&self, offset: u32, size: usize) -> Vec<Option<u8>> {
        self.memory.inspect(self.host.offset(offset.into()), size)
    }

    /// Reads `size` bytes from the start of the log buffer. Returns an empty
    /// `Vec` if `size` exceeds the log buffer.
    pub fn read_log(&self, size: usize) -> Vec<Option<u8>> {
        self.memory.inspect(self.log, size)
    }

    /// Calls an export with scalar arguments as raw bits and pointer arguments
    /// as host-memory offsets. Returns a scalar result's raw bits.
    ///
    /// # Errors
    ///
    /// Returns why the call stopped. [`Stop::Fault`] indicates a compiler bug
    /// when the module compiled without diagnostics.
    ///
    /// # Panics
    ///
    /// Panics if no export is named `name`.
    pub fn call(&mut self, name: &str, args: &[u64]) -> Result<Option<u64>, Stop> {
        let entries = exports(&self.compiler.db, self.file);
        let entry = entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("no export is named `{name}`"));
        let body = entry.code.body(&self.compiler.db);
        let mut arg_values = Vec::with_capacity(args.len());
        for (local, arg) in body.locals.iter().zip(args) {
            let value = match local {
                Local::Scalar(scalar) => Value::new(scalar.bits(), *arg),
                _ => {
                    let offset = u32::try_from(*arg).map_err(|_| {
                        Stop::Fault(format!("host offset {arg} exceeds 32-bit range"))
                    })?;
                    Value::address(self.host_address(offset))
                }
            };
            arg_values.push(value);
        }
        let mut interpreter = Interpreter::new(
            &self.compiler.db,
            &mut self.memory,
            self.log,
            &self.manifest,
        );
        let result = deep(|| interpreter.run(body, entry.def, &arg_values));
        if result.is_err() {
            self.memory.clear_borrows();
        }
        Ok(result?.map(|value| value.raw.addr))
    }
}
