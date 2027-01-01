//! Loads machine code into this process.

use std::sync::Once;

use inkwell::OptimizationLevel;
use inkwell::context::Context;
use inkwell::execution_engine::ExecutionEngine;
use inkwell::targets::{CodeModel, InitializationConfig, RelocMode, Target, TargetMachine};
use salsa::Database;

use super::{NativeError, Result, build, llvm, optimize};
use crate::describe::describe;
use crate::host::Entry;
use crate::manifest::Manifest;
use crate::native::{self, Trap};

/// Machine code that is loaded into this process.
#[derive(Debug)]
pub struct Jit {
    /// This uses `_context`, so it is dropped first.
    engine: ExecutionEngine<'static>,
    _context: OwnedContext,
    pub manifest: Manifest,
}

impl Jit {
    /// The address of an export, which is a C function, for as long as this lives.
    #[must_use]
    pub fn address(&self, name: &str) -> Option<usize> {
        self.engine.get_function_address(name).ok()
    }

    /// Calls the export `name`, for a host that only learns now what it takes.
    ///
    /// # Errors
    ///
    /// Says why it stopped, if it did.
    ///
    /// # Panics
    ///
    /// If there is no such export.
    ///
    /// # Safety
    ///
    /// `args` has the address of each argument, in order, which for a scalar is where that
    /// is. `out` has room for the result, if there is one. All are what the manifest says,
    /// and `context` was made on this thread, by a function that still runs.
    pub unsafe fn call(
        &self,
        name: &str,
        context: &native::Context,
        out: *mut u8,
        args: &[*const u8],
    ) -> std::result::Result<(), Trap> {
        type Call = unsafe extern "C" fn(&native::Context, *mut u8, *const *const u8) -> i32;
        let address = self.address(&format!("{name}_call"));
        let address = address.expect("there is such an export");
        let address = std::ptr::with_exposed_provenance::<()>(address);
        // SAFETY: each `_call` has this type, and the caller promises the rest.
        let status = unsafe {
            let function = std::mem::transmute::<*const (), Call>(address);
            function(context, out, args.as_ptr())
        };
        Trap::check(status)
    }
}

/// A context that what has a `'static` borrow of it is kept beside.
#[derive(Debug)]
struct OwnedContext(*mut Context);

impl Drop for OwnedContext {
    fn drop(&mut self) {
        // SAFETY: `Box::into_raw` made it, and whatever used it is gone.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

pub(crate) fn jit(
    db: &dyn Database,
    entries: &[Entry<'_>],
    with_optimizing: bool,
    externs: &dyn Fn(&str) -> Option<usize>,
) -> Result<Jit> {
    let level = match with_optimizing {
        true => OptimizationLevel::Default,
        false => OptimizationLevel::None,
    };
    let target = host(level)?;
    let owned = OwnedContext(Box::into_raw(Box::new(Context::create())));
    // SAFETY: nothing that has this borrow lives longer than `owned`. Here, all of it is
    // declared after that, and in a `Jit` it is dropped first.
    let context: &'static Context = unsafe { &*owned.0 };
    let module = build(db, context, entries, &target)?;
    if with_optimizing {
        optimize(&module, &target)?;
    }
    let engine = module.create_jit_execution_engine(level).map_err(llvm)?;
    for function in module.get_functions() {
        let name = function.get_name().to_string_lossy();
        if function.count_basic_blocks() == 0 && !name.starts_with("llvm.") {
            let address = externs(&name);
            let address = address.ok_or_else(|| NativeError::Missing(name.into_owned()))?;
            engine.add_global_mapping(&function, address);
        }
    }
    Ok(Jit {
        engine,
        _context: owned,
        manifest: describe(db, entries),
    })
}

/// The machine that this runs on.
fn host(level: OptimizationLevel) -> Result<TargetMachine> {
    static START: Once = Once::new();
    START.call_once(|| {
        let started = Target::initialize_native(&InitializationConfig::default());
        started.expect("LLVM was built for this machine");
    });
    let triple = TargetMachine::get_default_triple();
    let target = Target::from_triple(&triple).map_err(llvm)?;
    let (reloc, model) = (RelocMode::Default, CodeModel::JITDefault);
    let machine = target.create_target_machine(&triple, "", "", level, reloc, model);
    machine.ok_or_else(|| llvm("there is no such machine"))
}
