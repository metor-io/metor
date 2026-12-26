//! Verification tools for checking the compiler's lowering, borrow checker,
//! and LLVM backend.
//!
//! [`Program`] executes MIR under a borrow- and initialization-tracking
//! interpreter to catch unsoundness in lowering or the borrow checker. With
//! the `native` feature, [`Compiler::compile_proven`] symbolically verifies
//! that emitted LLVM IR preserves MIR semantics before optimization.

#[cfg(feature = "native")]
mod emitted;
mod interpret;
#[cfg(feature = "native")]
mod ir;
mod memory;
#[cfg(feature = "native")]
mod paths;
#[cfg(feature = "native")]
pub(crate) mod prove;
mod semantics;
#[cfg(feature = "native")]
mod solver;
#[cfg(feature = "native")]
mod terms;
#[cfg(all(test, feature = "native"))]
mod tests;

use std::borrow::Cow;

use salsa::Database;

use crate::Compiler;
use crate::compiler::deep;
use crate::db::{Def, Instance, SourceFile, defs};
use crate::entry::step;
use crate::link::is_system;
use crate::lower::{default_params, initial_state, lower};
use crate::manifest::Manifest;
use crate::mir::{Function, Local};
use crate::syntax::Head;
use crate::types::signature;
pub use interpret::Stop;
use interpret::{Bodies, Interpreter, LOG_BYTES, Value};
use memory::{Address, Memory};
#[cfg(feature = "native")]
pub use prove::Proof;

/// A function that a host can call.
struct Entry<'db> {
    /// What WASM exports it as.
    name: String,
    def: Def<'db>,
    body: Cow<'db, Function<'db>>,
}

/// Every function that a module exports, for a machine whose addresses take 8
/// bytes.
fn entries<'db>(db: &'db dyn Database, file: SourceFile) -> Vec<Entry<'db>> {
    let mut entries = Vec::new();
    for def in defs(db, file).iter().copied() {
        let Head::Function(head) = def.head(db) else {
            continue;
        };
        let name = def.name(db);
        let mut add = |name, body| entries.push(Entry { name, def, body });
        let plain = Instance::plain(db, def);
        if is_system(db, def) {
            add(
                format!("{name}.params"),
                Cow::Borrowed(default_params(db, def)),
            );
            let ctx = signature(db, plain).ctx.as_ref();
            if let Some(state) = ctx.and_then(|ctx| ctx.state) {
                add(
                    format!("{name}.init"),
                    Cow::Borrowed(initial_state(db, state)),
                );
            }
            add(format!("{name}.step"), Cow::Owned(step(db, def, 8)));
        } else if head.generics.is_empty() && head.external.is_none() {
            add(name.into(), Cow::Borrowed(&lower(db, plain).function));
        }
    }
    entries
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
            .field("base", &self.host.at)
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
        let mut make = |name, size| {
            let at = memory.make(name, size);
            let zeros = vec![0; size as usize];
            memory.fill(at, &zeros).expect("newly allocated block");
            at
        };
        let (host, log) = (make("the host's memory", size), make("the log", LOG_BYTES));
        Some(Program {
            compiler,
            file,
            manifest,
            memory,
            host,
            log,
        })
    }

    fn at(&self, at: u32) -> Address {
        match at {
            0 => Address::NULL,
            at => self.host.offset(at.into()),
        }
    }

    /// Returns the base address corresponding to host offset 0.
    pub fn base(&self) -> u64 {
        self.host.at
    }

    /// Writes `bytes` into host memory starting at `at`.
    ///
    /// # Panics
    ///
    /// Panics if `at..at + bytes.len()` lies outside the allocated host memory.
    pub fn write(&mut self, at: u32, bytes: &[u8]) {
        let at = self.host.offset(at.into());
        self.memory.fill(at, bytes).expect("within host memory");
    }

    /// Writes `bytes` into the log buffer starting at `at`.
    ///
    /// # Panics
    ///
    /// Panics if `at..at + bytes.len()` lies outside the log buffer.
    pub fn write_log(&mut self, at: u32, bytes: &[u8]) {
        let at = self.log.offset(at.into());
        self.memory.fill(at, bytes).expect("within log buffer");
    }

    /// Writes the 8-byte address of host offset `to` (or null if `to == 0`) at
    /// host offset `at`.
    ///
    /// # Panics
    ///
    /// Panics if `at..at + 8` lies outside the allocated host memory.
    pub fn write_pointer(&mut self, at: u32, to: u32) {
        let (at, to) = (self.host.offset(at.into()), self.at(to));
        let written = self.memory.write(at, 8, to);
        written.expect("within host memory");
    }

    /// Reads the host's memory, with `None` for each byte that the program left
    /// without a value.
    pub fn read(&self, at: u32, size: usize) -> Vec<Option<u8>> {
        self.memory.look(self.host.offset(at.into()), size)
    }

    /// Reads the log, which starts with how much of it is used.
    pub fn read_log(&self, size: usize) -> Vec<Option<u8>> {
        self.memory.look(self.log, size)
    }

    /// Calls an export with scalars as bits, and addresses as places in the
    /// host's memory. Returns a scalar result's bits.
    ///
    /// # Errors
    ///
    /// Returns why the call stopped. [`Stop::Fault`] is a bug in the compiler,
    /// if the module has no errors.
    ///
    /// # Panics
    ///
    /// If there is no such export, or it takes other arguments.
    pub fn call(&mut self, name: &str, args: &[u64]) -> Result<Option<u64>, Stop> {
        let entries = entries(&self.compiler.db, self.file);
        let entry = entries.into_iter().find(|entry| entry.name == name);
        let entry = entry.unwrap_or_else(|| panic!("no export is named `{name}`"));
        let locals = entry.body.locals.iter().zip(args);
        let args: Vec<_> = locals
            .map(|(local, arg)| match local {
                Local::Scalar(scalar) => Value::new(semantics::width(*scalar), *arg),
                _ => Value::address(self.at(*arg as u32)),
            })
            .collect();
        let bodies = Bodies::new();
        let mut interpreter = Interpreter::new(
            &self.compiler.db,
            &mut self.memory,
            self.log,
            &self.manifest,
            &bodies,
        );
        let result = deep(|| interpreter.run(&entry.body, entry.def, &args));
        if result.is_err() {
            self.memory.abandon();
        }
        Ok(result?.map(|value| value.raw.at))
    }
}
