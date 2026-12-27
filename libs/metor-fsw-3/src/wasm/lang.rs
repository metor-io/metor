//! Packs compiled from Python source by `metor-lang`.
//!
//! A pack is a WASM module or a shared library. Neither knows anything of rings.
//! The host latches each input, copies it in, runs the system, and publishes the
//! frame it returns.

mod frame;
mod logs;
#[cfg(feature = "host")]
mod native;
mod replay;
mod step;
#[cfg(test)]
mod tests;
mod value;

#[cfg(feature = "host")]
use libloading::Library;
#[cfg(feature = "host")]
use metor_lang::manifest::SiteKind;
use metor_lang::manifest::{Manifest, SECTION, System, VERSION};
#[cfg(feature = "host")]
use std::sync::Arc;
use wasmi::{
    Instance as WasmInstance, Memory, Store, StoreLimits, TypedFunc, WasmParams, WasmResults,
};

use crate::coordinator::{MakeError, Step, SystemKind};
use crate::def::{DefCx, DefError};
use crate::dl::{InstanceRings, PackError};
use crate::fn_system::LOG_PORT;
use crate::pack::def::{Instance, PackDef, PackSystemDef};
use crate::port::Output;
use crate::system::SystemDef;

use self::frame::PortFrame;
use self::logs::Logs;
pub use self::logs::{Message, MessageValue, Sent};
#[cfg(feature = "host")]
use self::native::Native;
pub use self::replay::{Arg, Called, Replay, Stepped};
use self::step::{Failure, LangStep, StepArgs};
use super::guest::{Guest, GuestMemory, Module, PAGE, WasmError, call};
use super::{DEFAULT_FUEL, DEFAULT_MEMORY, DEFAULT_SETUP_FUEL, Limits};

/// Alignment of every block the host places in a guest.
const BLOCK_ALIGN: u32 = 16;

/// Pack compiled from Python source.
///
/// Each call to [`LangPack::create`] gives a system its own memory, and in a
/// WASM module its own guest.
pub struct LangPack {
    code: Code,
    manifest: Manifest,
    logs: Option<Logs>,
    def: PackDef,
}

enum Code {
    Module {
        module: Module,
        memory: usize,
        fuel: u64,
    },
    #[cfg(feature = "host")]
    Library(Arc<Library>),
}

impl core::fmt::Debug for LangPack {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LangPack")
            .field("native", &!matches!(self.code, Code::Module { .. }))
            .field("def", &self.def)
            .finish()
    }
}

/// Peeks the manifest `version` field before deserializing the full schema so
/// version mismatches report [`PackError::ManifestMismatch`] rather than a
/// generic decode error.
pub(super) fn parse_manifest(bytes: &[u8]) -> Result<Manifest, PackError> {
    #[derive(serde::Deserialize)]
    struct Header {
        version: u32,
    }
    let header: Header = serde_json::from_slice(bytes).map_err(|_| PackError::Decode)?;
    if header.version != VERSION {
        return Err(PackError::ManifestMismatch {
            found: header.version,
            expected: VERSION,
        });
    }
    serde_json::from_slice(bytes).map_err(|_| PackError::Decode)
}

impl LangPack {
    /// Opens `module` if it holds a `metor-lang` manifest, and otherwise
    /// returns it.
    #[cfg(feature = "host")]
    pub(super) fn open(module: Module, limits: &Limits) -> Result<Result<Self, Module>, PackError> {
        let Some(manifest) = module.custom_section(SECTION) else {
            return Ok(Err(module));
        };
        let manifest = parse_manifest(manifest)?;
        // Every site in a pack is one of its systems'.
        let mut sites = manifest.log.iter().flat_map(|log| &log.sites);
        if let Some(site) = sites.find(|site| site.kind == SiteKind::Message) {
            return Err(WasmError::Manifest(format!(
                "{}:{} sends a `{}` message, and systems can only log so far",
                site.file, site.line, site.message
            ))
            .into());
        }
        Self::from_code(module, manifest, limits).map(Ok)
    }

    /// Opens a module that `metor-lang` just compiled, to run what is in it
    /// outside a target: a system with [`replay`](Self::replay), or any other
    /// function with [`call`](Self::call).
    pub fn from_bytes(bytes: &[u8], limits: &Limits) -> Result<Self, PackError> {
        let module = Module::compile(bytes)?;
        let manifest = module.custom_section(SECTION).ok_or(PackError::Decode)?;
        let manifest = parse_manifest(manifest)?;
        Self::from_code(module, manifest, limits)
    }

    fn from_code(module: Module, manifest: Manifest, limits: &Limits) -> Result<Self, PackError> {
        let code = Code::Module {
            module,
            memory: limits.memory.unwrap_or(DEFAULT_MEMORY),
            fuel: limits.fuel.unwrap_or(DEFAULT_FUEL),
        };
        Self::new(code, manifest)
    }

    /// Opens `library` if it holds a `metor-lang` manifest.
    ///
    /// # Safety
    ///
    /// `library` must be a trusted shared library built for this host ABI.
    #[cfg(feature = "host")]
    pub(crate) unsafe fn from_library(library: &Arc<Library>) -> Option<Result<Self, PackError>> {
        // SAFETY: caller's contract.
        let manifest = unsafe { native::manifest(library)? };
        Some(manifest.and_then(|manifest| Self::new(Code::Library(library.clone()), manifest)))
    }

    fn new(code: Code, manifest: Manifest) -> Result<Self, PackError> {
        if manifest.version != VERSION {
            return Err(PackError::ManifestMismatch {
                found: manifest.version,
                expected: VERSION,
            });
        }
        // Validate the log section before executing any guest setup code.
        let logs = manifest
            .log
            .clone()
            .map(|log| match &code {
                Code::Module { module, memory, .. } => {
                    let guest = LangGuest::new(module, *memory, DEFAULT_SETUP_FUEL)?;
                    Logs::new(log, guest.next)
                }
                #[cfg(feature = "host")]
                Code::Library(_) => Logs::at_start(log),
            })
            .transpose()?;
        let defs = manifest.systems.iter().map(|system| match &code {
            Code::Module { module, memory, .. } => {
                describe(LangGuest::new(module, *memory, DEFAULT_SETUP_FUEL)?, system)
            }
            #[cfg(feature = "host")]
            Code::Library(library) => {
                // SAFETY: `Code::Library` is only constructed in `unsafe fn from_library`.
                let guest = unsafe { Native::new(library, &manifest, system)? };
                describe(guest, system)
            }
        });
        let def = PackDef {
            systems: defs.collect::<Result<_, _>>()?,
        };
        Ok(Self {
            logs,
            code,
            manifest,
            def,
        })
    }

    /// Returns the pack's descriptor.
    pub fn descriptor(&self) -> &PackDef {
        &self.def
    }

    /// Resolves the [`SystemDef`] for system type `ty` under `cx`.
    pub fn def(&self, ty: &str, cx: &DefCx<'_>) -> Result<SystemDef, DefError> {
        let system = self.system(ty).ok_or_else(|| DefError::Pack {
            message: unknown(ty),
        })?;
        system_def(system, cx).map_err(|e| DefError::Pack {
            message: e.to_string(),
        })
    }

    /// Instantiates system type `ty` bound to `rings`.
    pub fn create(
        &self,
        ty: &str,
        params: &serde_json::Value,
        instance: &Instance,
        rings: InstanceRings<'_>,
    ) -> Result<Box<dyn Step>, MakeError> {
        let system = self
            .system(ty)
            .ok_or_else(|| MakeError::Pack(unknown(ty)))?;
        let logs = self.logs.clone();
        Ok(match &self.code {
            Code::Module {
                module,
                memory,
                fuel,
            } => {
                let guest = LangGuest::new(module, *memory, *fuel).map_err(PackError::from)?;
                Box::new(LangStep::new(system, params, instance, rings, guest, logs)?)
            }
            #[cfg(feature = "host")]
            Code::Library(library) => {
                // SAFETY: `Code::Library` is only constructed in `unsafe fn from_library`.
                let guest = unsafe { Native::new(library, &self.manifest, system) };
                let guest = guest.map_err(PackError::from)?;
                Box::new(LangStep::new(system, params, instance, rings, guest, logs)?)
            }
        })
    }

    fn system(&self, ty: &str) -> Option<&System> {
        self.manifest
            .systems
            .iter()
            .find(|system| system.name == ty)
    }
}

fn unknown(ty: &str) -> String {
    format!("the pack has no system `{ty}`")
}

/// Lists a system's ports: its inputs, the frame it returns, and `log`.
fn system_def(system: &System, cx: &DefCx<'_>) -> Result<SystemDef, WasmError> {
    let inputs = system.inputs.iter().map(|input| {
        let frame = PortFrame::new(&input.frame)?;
        Ok(frame.port(cx, &input.name))
    });
    let output = system.output.as_ref().map(|output| {
        let frame = PortFrame::new(output)?;
        Ok::<_, WasmError>(frame.port(cx, frame.record()))
    });
    let inputs = inputs.collect::<Result<_, WasmError>>()?;
    let mut outputs = Vec::from_iter(output.transpose()?);
    outputs.push(Output::<metor_proto_wkt::LogEvent>::def(cx, LOG_PORT));
    Ok(SystemDef {
        name: system.name.clone().into(),
        inputs,
        log: Some(outputs.len() - 1),
        outputs,
        grants: Vec::new(),
        io: None,
    })
}

/// What runs a system's code, and the memory it shares with the host.
///
/// Addresses are offsets into that memory.
trait Machine {
    type Step: Copy;

    /// Bytes of an address in a table.
    const ADDRESS: u32;

    /// Reserves `len` zeroed bytes.
    fn alloc(&mut self, len: u32) -> Result<u32, WasmError>;
    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), WasmError>;
    fn bytes(&self, at: u32, len: usize) -> Result<&[u8], WasmError>;
    /// Writes the address of `to` to `slot` in a pointer table.
    fn write_address(&mut self, slot: u32, to: u32) -> Result<(), WasmError>;
    /// Invokes entry point `what` to initialize the block at `at`.
    fn call_initializer(&mut self, system: &System, what: &str, at: u32) -> Result<(), PackError>;
    fn step(&self, system: &System) -> Result<Self::Step, WasmError>;
    /// Runs a step, and returns its status.
    fn run(&mut self, step: Self::Step, args: StepArgs) -> Result<i32, Failure>;

    /// Reserves `len` bytes and invokes entry point `what` to initialize them.
    fn alloc_initialized(
        &mut self,
        system: &System,
        what: &str,
        len: u32,
    ) -> Result<u32, PackError> {
        let at = self.alloc(len)?;
        self.call_initializer(system, what, at)?;
        Ok(at)
    }
}

fn describe(mut machine: impl Machine, system: &System) -> Result<PackSystemDef, PackError> {
    let at = machine.alloc_initialized(system, "params", system.params_size)?;
    let defaults = machine.bytes(at, system.params_size as usize)?;
    Ok(PackSystemDef {
        ty: system.name.clone(),
        kind: SystemKind::Cyclic,
        def: system_def(system, &DefCx::empty())?,
        takes_inputs: false,
        takes_outputs: false,
        doc: system.doc.clone().into(),
        params: value::schema(&system.params, defaults)?,
    })
}

/// Instantiated module whose free memory the host hands out.
struct LangGuest {
    /// Declared before `_backing` so `store` drops while the memory is live.
    store: Store<StoreLimits>,
    memory: Memory,
    instance: WasmInstance,
    /// The first free byte.
    next: u32,
    /// What each step can use.
    fuel: u64,
    _backing: GuestMemory,
}

impl LangGuest {
    fn new(module: &Module, ceiling: usize, fuel: u64) -> Result<Self, WasmError> {
        let inst = Guest::instantiate(module, ceiling, DEFAULT_SETUP_FUEL)?;
        let base = inst.instance.get_global(&inst.store, "heap_base");
        let next = base
            .and_then(|global| global.get(&inst.store).i32())
            .ok_or(WasmError::MissingExport("heap_base"))?
            .cast_unsigned();
        if next == 0 || (next as usize) > inst.memory.data_size(&inst.store) {
            return Err(WasmError::Manifest(format!(
                "invalid `heap_base` offset {next}"
            )));
        }
        Ok(Self {
            next,
            store: inst.store,
            memory: inst.memory,
            instance: inst.instance,
            fuel,
            _backing: inst.backing,
        })
    }

    /// Resolves the entry point `what` of `system`.
    fn entry<P: WasmParams, R: WasmResults>(
        &self,
        system: &System,
        what: &str,
    ) -> Result<TypedFunc<P, R>, WasmError> {
        let name = format!("{}.{what}", system.name);
        let func = self.instance.get_func(&self.store, &name);
        func.and_then(|func| func.typed(&self.store).ok())
            .ok_or_else(|| WasmError::Manifest(format!("the module has no `{name}` to match")))
    }
}

impl Machine for LangGuest {
    type Step = TypedFunc<StepArgs, i32>;

    const ADDRESS: u32 = 4;

    /// Grows the memory if needed.
    fn alloc(&mut self, len: u32) -> Result<u32, WasmError> {
        let too_large = || WasmError::TooLarge(len as usize);
        let at = self
            .next
            .checked_next_multiple_of(BLOCK_ALIGN)
            .ok_or_else(too_large)?;
        let end = at.checked_add(len).ok_or_else(too_large)?;
        let prev_size = self.memory.data_size(&self.store);
        let missing = (end as usize).saturating_sub(prev_size);
        if missing > 0 {
            let pages = missing.div_ceil(PAGE) as u64;
            self.memory
                .grow(&mut self.store, pages)
                .map_err(|_| WasmError::Alloc(len))?;
        }
        // Zero any pre-existing bytes within the original memory size; newly
        // grown pages are guaranteed zeroed by WebAssembly.
        let existing_end = (end as usize).min(prev_size);
        if (at as usize) < existing_end {
            self.memory.data_mut(&mut self.store)[at as usize..existing_end].fill(0);
        }
        self.next = end;
        Ok(at)
    }

    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), WasmError> {
        self.memory
            .write(&mut self.store, at as usize, bytes)
            .map_err(|_| WasmError::OutOfBounds {
                offset: at,
                len: bytes.len(),
            })
    }

    fn bytes(&self, at: u32, len: usize) -> Result<&[u8], WasmError> {
        let start = at as usize;
        start
            .checked_add(len)
            .and_then(|end| self.memory.data(&self.store).get(start..end))
            .ok_or(WasmError::OutOfBounds { offset: at, len })
    }

    fn write_address(&mut self, slot: u32, to: u32) -> Result<(), WasmError> {
        self.write(slot, &to.to_le_bytes())
    }

    fn call_initializer(&mut self, system: &System, what: &str, at: u32) -> Result<(), PackError> {
        let fill: TypedFunc<u32, ()> = self.entry(system, what)?;
        Ok(call(&mut self.store, fill, at, DEFAULT_SETUP_FUEL)?)
    }

    fn step(&self, system: &System) -> Result<Self::Step, WasmError> {
        self.entry(system, "step")
    }

    fn run(&mut self, step: Self::Step, args: StepArgs) -> Result<i32, Failure> {
        Ok(call(&mut self.store, step, args, self.fuel)?)
    }
}
