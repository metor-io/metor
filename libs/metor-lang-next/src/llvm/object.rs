//! Makes object files, and says for which machines.

use std::sync::Once;

use inkwell::OptimizationLevel;
use inkwell::context::Context;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple,
};
use salsa::Database;

use super::{NativeError, Result, build, externs, llvm, optimize};
use crate::describe::describe;
use crate::host::Entry;
use crate::manifest::Manifest;

/// What to compile for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    /// As Rust names it, such as `aarch64-unknown-linux-gnu`. In a `build.rs`, that is
    /// `TARGET`.
    pub triple: String,
    /// As LLVM names it, such as `cortex-m7`.
    pub cpu: String,
}

impl Machine {
    /// The machine of this name, with the oldest CPU that it can have. For a Cortex-M with
    /// an FPU, that is for `f32` only.
    ///
    /// # Errors
    ///
    /// If it is no Linux or macOS on x86-64 or 64-bit ARM, and no Cortex-M.
    pub fn new(triple: &str) -> std::result::Result<Self, NativeError> {
        let parts: Vec<_> = triple.split('-').collect();
        let has_system = parts.contains(&"linux") || parts.contains(&"darwin");
        let cpu = match parts[0] {
            "x86_64" if has_system => "x86-64",
            "aarch64" if has_system => "generic",
            "thumbv6m" => "cortex-m0",
            "thumbv7m" => "cortex-m3",
            "thumbv7em" => "cortex-m4",
            "thumbv8m.main" => "cortex-m33",
            _ => return Err(NativeError::Machine(triple.into())),
        };
        Ok(Machine {
            triple: triple.into(),
            cpu: cpu.into(),
        })
    }

    /// The machine that this runs on.
    pub(super) fn host() -> Self {
        let triple = TargetMachine::get_default_triple();
        Machine {
            triple: triple.as_str().to_string_lossy().into_owned(),
            cpu: String::new(),
        }
    }

    pub(super) fn target(
        &self,
        level: OptimizationLevel,
        reloc: RelocMode,
        model: CodeModel,
    ) -> Result<TargetMachine> {
        static START: Once = Once::new();
        START.call_once(|| {
            Target::initialize_x86(&InitializationConfig::default());
            Target::initialize_aarch64(&InitializationConfig::default());
            Target::initialize_arm(&InitializationConfig::default());
        });
        // LLVM wants a vendor as well, or it takes the `eabihf` of a Cortex-M for a system.
        let triple = TargetMachine::normalize_triple(&TargetTriple::create(&self.triple));
        let target = Target::from_triple(&triple).map_err(llvm)?;
        let machine = target.create_target_machine(&triple, &self.cpu, "", level, reloc, model);
        machine.ok_or_else(|| NativeError::Machine(self.triple.clone()))
    }
}

/// Machine code in a file. In an object file, what the source declares with `@extern` is
/// still to be linked.
#[derive(Clone, Debug)]
pub struct Object {
    /// ELF, or Mach-O for macOS.
    pub bytes: Vec<u8>,
    pub manifest: Manifest,
}

/// Makes an object file. One for a library has what [`build`] makes `with_lists`, and may
/// only need what is in `metor-lang-std`.
pub(crate) fn object(
    db: &dyn Database,
    entries: &[Entry<'_>],
    machine: &Machine,
    is_library: bool,
) -> Result<Object> {
    // Firmware stays where it is linked. All else can be loaded anywhere.
    let reloc = match machine.triple.starts_with("thumb") {
        true => RelocMode::Static,
        false => RelocMode::PIC,
    };
    let target = machine.target(OptimizationLevel::Default, reloc, CodeModel::Default)?;
    let context = Context::create();
    let module = build(db, &context, entries, &target, is_library)?;
    if is_library {
        let mut names = externs(&module).map(|(name, _)| name);
        if let Some(name) = names.find(|name| metor_lang_std::address(name).is_none()) {
            return Err(NativeError::Missing(name));
        }
    }
    optimize(&module, &target)?;
    if !machine.triple.contains("darwin") {
        // So that the linker can leave out each that nothing calls.
        for function in module.get_functions() {
            if function.count_basic_blocks() > 0 {
                let name = function.get_name().to_string_lossy();
                let section = format!(".text.{name}");
                function.as_global_value().set_section(Some(&section));
            }
        }
    }
    let bytes = target.write_to_memory_buffer(&module, FileType::Object);
    Ok(Object {
        bytes: bytes.map_err(llvm)?.as_slice().to_vec(),
        manifest: describe(db, entries),
    })
}

#[cfg(feature = "shared")]
pub(crate) fn shared_library(db: &dyn Database, entries: &[Entry<'_>]) -> Result<Object> {
    let object = object(db, entries, &Machine::host(), true)?;
    Ok(Object {
        bytes: super::shared::link(&object.bytes)?,
        ..object
    })
}
