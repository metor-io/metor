//! Packs compiled from Python source by `metor-lang`.
//!
//! A pack is a WASM module or a shared library. Neither knows anything of rings.
//! The host latches each input, or queues its samples, copies them in, runs the
//! system, and publishes the frames it wrote.

mod frame;
mod logs;
mod native;
mod step;
pub(crate) mod system;
#[cfg(test)]
mod tests;
mod value;

use libloading::Library;
use metor_lang::manifest::{Manifest, SECTION, VERSION};
use std::sync::Arc;
use wasmi::{Func, Instance as WasmInstance, Memory, Store, StoreLimits, Val, ValType};

use crate::coordinator::{MakeError, Step, SystemKind};
use crate::def::{DefCx, DefError};
use crate::dl::{InstanceRings, PackError};
use crate::fn_system::LOG_PORT;
use crate::pack::def::{Instance, PackDef, PackStateDef, PackSystemDef};
use crate::port::Output;
use crate::system::{PortDef, SystemDef};

use self::frame::PortFrame;
use self::logs::Logs;
use self::native::Native;
use self::step::{By, Call, Failure, LangStep, Passed, alloc_params, blocks, check_functions};
use self::system::System;
use super::guest::{Guest, GuestMemory, Module, PAGE, WasmError, call, call_any};
use super::pack::Limits;
use super::{DEFAULT_FUEL, DEFAULT_MEMORY, DEFAULT_SETUP_FUEL};

/// Alignment of every block the host places in a guest.
const BLOCK_ALIGN: u32 = 16;

/// Pack compiled from Python source.
///
/// Each call to [`LangPack::create`] gives a system its own memory, and in a
/// WASM module its own guest.
pub struct LangPack {
    code: Code,
    manifest: Manifest,
    systems: Vec<System>,
    logs: Option<Logs>,
    def: PackDef,
}

enum Code {
    Module {
        module: Module,
        memory: usize,
        fuel: u64,
    },
    Library(Arc<Library>),
}

impl core::fmt::Debug for LangPack {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LangPack")
            .field("native", &matches!(self.code, Code::Library(_)))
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
    pub(super) fn open(module: Module, limits: &Limits) -> Result<Result<Self, Module>, PackError> {
        let Some(manifest) = module.custom_section(SECTION) else {
            return Ok(Err(module));
        };
        let manifest = parse_manifest(manifest)?;
        let code = Code::Module {
            module,
            memory: limits.memory.unwrap_or(DEFAULT_MEMORY),
            fuel: limits.fuel.unwrap_or(DEFAULT_FUEL),
        };
        Self::new(code, manifest).map(Ok)
    }

    /// Opens `library` if it holds a `metor-lang` manifest.
    ///
    /// # Safety
    ///
    /// `library` must be a trusted shared library built for this host ABI.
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
        let systems = system::systems(&manifest);
        let systems = systems.map_err(|refusal| WasmError::Manifest(refusal.to_string()))?;
        // Validate the log section before executing any guest setup code.
        let logs = manifest
            .log
            .clone()
            .map(|log| match &code {
                Code::Module { module, memory, .. } => {
                    let guest = LangGuest::new(module, *memory, DEFAULT_SETUP_FUEL)?;
                    Logs::new(log, guest.next)
                }
                Code::Library(_) => Logs::at_start(log),
            })
            .transpose()?;
        let defs = systems.iter().map(|system| match &code {
            Code::Module { module, memory, .. } => {
                describe(LangGuest::new(module, *memory, DEFAULT_SETUP_FUEL)?, system)
            }
            // SAFETY: `Code::Library` is only constructed in `unsafe fn from_library`.
            Code::Library(library) => describe(
                unsafe { Native::new(library, &manifest, blocks(system, None, Native::SLOT))? },
                system,
            ),
        });
        let def = PackDef {
            systems: defs.collect::<Result<_, _>>()?,
        };
        Ok(Self {
            logs,
            code,
            manifest,
            systems,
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
            Code::Library(library) => {
                let blocks = blocks(system, Some(&rings), Native::SLOT);
                // SAFETY: `Code::Library` is only constructed in `unsafe fn from_library`.
                let guest = unsafe { Native::new(library, &self.manifest, blocks) };
                let guest = guest.map_err(PackError::from)?;
                Box::new(LangStep::new(system, params, instance, rings, guest, logs)?)
            }
        })
    }

    fn system(&self, ty: &str) -> Option<&System> {
        self.systems.iter().find(|system| system.name == ty)
    }
}

fn unknown(ty: &str) -> String {
    format!("the pack has no system `{ty}`")
}

/// Lists a system's ports: its inputs, its outputs, and `log`.
fn system_def(system: &System, cx: &DefCx<'_>) -> Result<SystemDef, WasmError> {
    let inputs = system.inputs.iter().map(|input| {
        let frame = PortFrame::new(&input.frame)?;
        Ok(frame.port(cx, &input.name))
    });
    let inputs = inputs.collect::<Result<_, WasmError>>()?;
    let mut outputs = Vec::<PortDef>::with_capacity(system.outputs.len() + 1);
    for output in &system.outputs {
        let frame = PortFrame::new(&output.frame)?;
        let name = output.name.as_deref().unwrap_or(frame.record());
        if outputs.iter().any(|port| port.name == name) {
            let message = format!("two outputs are named `{name}`");
            return Err(WasmError::Manifest(message));
        }
        if !output.fits() {
            let message = format!("output `{name}` has no room for its frames");
            return Err(WasmError::Manifest(message));
        }
        outputs.push(PortDef {
            depth: output.depth as usize,
            ..frame.port(cx, name)
        });
    }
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
    /// A function that a [`Call`] runs.
    type Func;

    /// Bytes that a [`Call`] needs for each of its arguments.
    const SLOT: u32;

    /// Reserves `len` zeroed bytes.
    fn alloc(&mut self, len: u32) -> Result<u32, WasmError>;
    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), WasmError>;
    fn bytes(&self, at: u32, len: usize) -> Result<&[u8], WasmError>;
    /// Writes the address of `to` to `slot`.
    fn write_address(&mut self, slot: u32, to: u32) -> Result<(), WasmError>;
    /// Has `name`, which writes defaults or makes a class from no parameters, fill
    /// the block at `at`.
    fn fill(&mut self, name: &str, at: u32) -> Result<(), PackError>;
    /// Finds the function `name`, which takes these arguments.
    fn func(&mut self, name: &str, returns: bool, args: &[Passed])
    -> Result<Self::Func, WasmError>;
    /// Calls a function. One that is part of setting up can take longer.
    fn run(&mut self, call: &Call<Self::Func>, setup: bool) -> Result<(), Failure>;
}

fn describe(mut machine: impl Machine, system: &System) -> Result<PackSystemDef, PackError> {
    check_functions(&mut machine, system)?;
    let mut schemas = Vec::new();
    let state = system.state.as_ref();
    let state_params = state.map(|state| (&state.constructor, &state.params));
    for (name, params) in state_params
        .into_iter()
        .chain([(&system.name, &system.params)])
    {
        // Before anything is laid out by it.
        if !value::fits(&params.fields, params.size) {
            let message = format!("the parameters of `{name}` have a bad layout");
            return Err(WasmError::Manifest(message).into());
        }
        let at = alloc_params(&mut machine, name, params)?;
        let defaults = machine.bytes(at, params.size as usize)?;
        schemas.push((&params.fields[..], defaults.to_vec()));
    }
    let state = state.filter(|state| !state.params.fields.is_empty());
    Ok(PackSystemDef {
        ty: system.name.clone(),
        kind: SystemKind::Cyclic,
        def: system_def(system, &DefCx::empty())?,
        takes_inputs: false,
        takes_outputs: false,
        doc: system.doc.clone().into(),
        params: value::schema(&schemas)?,
        state: state.map(|state| PackStateDef {
            ty: state.name.clone(),
            params: state.params.fields.iter().map(|f| f.name.clone()).collect(),
        }),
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
    /// The arguments of the last call, kept so that a step allocates nothing.
    vals: Vec<Val>,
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
            vals: Vec::new(),
            _backing: inst.backing,
        })
    }

    /// Reads the number at `at` as WebAssembly passes it.
    fn val(&self, Passed { at, by }: Passed) -> Result<Val, WasmError> {
        let Some(at) = at else {
            return Ok(Val::I32(0));
        };
        let low = |len: u32| {
            let mut bits = [0; 8];
            bits[..len as usize].copy_from_slice(self.bytes(at, len as usize)?);
            Ok::<_, WasmError>(u64::from_le_bytes(bits))
        };
        Ok(match by {
            By::Address => Val::I32(at.cast_signed()),
            By::Unsigned(len) => Val::I32(low(len)? as i32),
            By::Signed(len) => {
                let unused = 32 - 8 * len;
                Val::I32(((low(len)? as i32) << unused) >> unused)
            }
            By::I64 => Val::I64(low(8)?.cast_signed()),
            By::F32 => Val::F32(f32::from_bits(low(4)? as u32).into()),
            By::F64 => Val::F64(f64::from_bits(low(8)?).into()),
        })
    }
}

fn no_match(name: &str) -> WasmError {
    WasmError::Manifest(format!("the module has no `{name}` to match"))
}

impl Machine for LangGuest {
    type Func = Func;

    const SLOT: u32 = 0;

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

    fn fill(&mut self, name: &str, at: u32) -> Result<(), PackError> {
        let fill = self.instance.get_func(&self.store, name);
        let fill = fill.and_then(|func| func.typed::<u32, ()>(&self.store).ok());
        let fill = fill.ok_or_else(|| no_match(name))?;
        Ok(call(&mut self.store, fill, at, DEFAULT_SETUP_FUEL)?)
    }

    fn func(&mut self, name: &str, returns: bool, args: &[Passed]) -> Result<Func, WasmError> {
        self.vals.reserve(1 + args.len());
        let found = self.instance.get_func(&self.store, name);
        let found = found.ok_or_else(|| no_match(name))?;
        let args = args.iter().map(|arg| match arg.by {
            By::Address | By::Unsigned(_) | By::Signed(_) => ValType::I32,
            By::I64 => ValType::I64,
            By::F32 => ValType::F32,
            By::F64 => ValType::F64,
        });
        let wanted = returns.then_some(ValType::I32).into_iter().chain(args);
        let ty = found.ty(&self.store);
        let same = ty.params().iter().copied().eq(wanted) && ty.results().is_empty();
        same.then_some(found).ok_or_else(|| no_match(name))
    }

    fn run(&mut self, call: &Call<Func>, setup: bool) -> Result<(), Failure> {
        let mut vals = core::mem::take(&mut self.vals);
        vals.clear();
        vals.extend(call.result.map(|at| Val::I32(at.cast_signed())));
        for arg in &call.args {
            vals.push(self.val(*arg)?);
        }
        let fuel = if setup { DEFAULT_SETUP_FUEL } else { self.fuel };
        let ran = call_any(&mut self.store, call.func, &vals, fuel);
        self.vals = vals;
        Ok(ran?)
    }
}
