//! Loads packs built as WebAssembly modules.

use core::ptr::NonNull;

use metor_fsw_3_ring::{NoWake, PAYLOAD_ALIGNMENT, RingBuffer, View};
use serde::{Deserialize, Serialize};

use crate::coordinator::MakeError;
use crate::def::{DefCx, DefError};
use crate::dl::{InstanceRings, Pack, PackError};
use crate::io::{DEFAULT_OPS, IoState};
use crate::mirror::{Mirror, Mirrors, mirror_config};
use crate::pack::def::{DefCxOwned, Instance, PackDef};
use crate::port::Input;
use crate::system::{PortDef, SystemDef};

use super::abi::{Args, GuestRing, guest_usize};
use super::guest::{Guest, Module, WasmError};
use super::io::IoCopy;
use super::lang::LangPack;
use super::step::WasmStep;
use super::{DEFAULT_FUEL, DEFAULT_MEMORY, DEFAULT_SETUP_FUEL};

/// How many times larger a guest's copy of a ring is than the real ring.
///
/// The copy wraps at a different point than the real ring, so the records from
/// a full ring can need more than one ring's worth of space.
const COPY_FACTOR: usize = 2;

/// Resource limits for each guest of a module.
///
/// Unset fields use the defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The memory ceiling for each guest, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<usize>,
    /// The fuel each step gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel: Option<u64>,
}

/// A pack compiled from a WebAssembly module.
///
/// Each instance it creates runs in its own guest.
pub struct WasmPack {
    module: Module,
    /// The memory ceiling for each guest, in bytes.
    memory: usize,
    /// The fuel each step gets.
    fuel: u64,
    def: PackDef,
}

impl core::fmt::Debug for WasmPack {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WasmPack")
            .field("memory", &self.memory)
            .field("fuel", &self.fuel)
            .field("systems", &self.def.systems.len())
            .finish()
    }
}

impl Pack {
    /// Opens a module, whether a Rust pack or one compiled from Python.
    pub(crate) fn open_module(bytes: &[u8], limits: &Limits) -> Result<Pack, PackError> {
        match LangPack::open(Module::compile(bytes)?, limits)? {
            Ok(pack) => Ok(Pack::Lang(pack)),
            Err(module) => WasmPack::from_module(module, limits).map(Pack::Wasm),
        }
    }
}

impl WasmPack {
    /// Compiles a module and reads its descriptor.
    ///
    /// The ABI version is checked first, in a scratch guest that then reads the
    /// descriptor. Setup runs with `DEFAULT_SETUP_FUEL`.
    pub fn open(bytes: &[u8], limits: &Limits) -> Result<WasmPack, PackError> {
        Self::from_module(Module::compile(bytes)?, limits)
    }

    fn from_module(module: Module, limits: &Limits) -> Result<WasmPack, PackError> {
        let memory = limits.memory.unwrap_or(DEFAULT_MEMORY);
        let mut guest = Guest::open_checked(&module, memory, DEFAULT_SETUP_FUEL)?;
        let def = guest.descriptor()?;
        Ok(WasmPack {
            module,
            memory,
            fuel: limits.fuel.unwrap_or(DEFAULT_FUEL),
            def,
        })
    }

    /// Returns the descriptor this pack exported.
    pub fn descriptor(&self) -> &PackDef {
        &self.def
    }

    /// Returns the definition of type `ty` for one instance's config.
    ///
    /// Each call runs in a scratch guest.
    pub fn def(&self, ty: &str, cx: &DefCx<'_>) -> Result<SystemDef, DefError> {
        let cx = DefCxOwned::encode(cx)?;
        let (status, bytes) = self.call_def(ty, &cx).map_err(|e| DefError::Pack {
            message: e.to_string(),
        })?;
        SystemDef::decode(status, Some(&bytes))
    }

    /// Creates one instance of type `ty` in a new guest.
    ///
    /// The guest works on copies of the host's rings, placed in its own memory.
    /// A system with a `Cap` lays out its IO arena in the guest, and the host
    /// keeps a mirror of it as the system's member. A remade guest is given a
    /// copy of the mirror, rewinds it, and runs its constructor in it.
    pub fn create(
        &self,
        ty: &str,
        params: &serde_json::Value,
        instance: &Instance,
        InstanceRings { inputs, outputs }: InstanceRings<'_>,
        io: &mut IoState,
    ) -> Result<WasmStep, MakeError> {
        let (params, def) = instance.encode(params)?;
        let mut guest = self.guest().map_err(PackError::from)?;
        let capped = !instance.def.grants.is_empty();
        let ins = Copies::inputs(&mut guest, &instance.def.inputs, inputs, capped)?;
        let outs = Copies::outputs(&mut guest, &instance.def.outputs, outputs, capped)?;
        let mirrors = Mirrors::new(&instance.def, ins.mirrors, outs.mirrors);
        let io_views = ins.io.zip(outs.io);
        let given = io_views
            .as_ref()
            .and_then(|_| io.arena(&instance.id)?.region())
            .filter(|(_, len)| *len > 0)
            .map(|(_, len)| GuestRing::alloc_zeroed(&mut guest, len))
            .transpose()?;
        let (handle, region) = call_create(
            &mut guest,
            ty.as_bytes(),
            &params,
            &def,
            &ins.rings,
            &outs.rings,
            given,
        )?;
        let copy = io_views
            .filter(|_| region.len > 0)
            .map(|(cq, sq)| attach(&guest, io, instance, region, sq, cq))
            .transpose()?;
        Ok(WasmStep::new(mirrors, copy, guest, handle, self.fuel))
    }

    /// Instantiates a new guest using setup fuel.
    fn guest(&self) -> Result<Guest, WasmError> {
        Guest::new(&self.module, self.memory, DEFAULT_SETUP_FUEL)
    }

    /// Calls `metor_fsw_def` in a new guest.
    ///
    /// Returns the status and the bytes the export wrote.
    fn call_def(&self, ty: &str, cx: &[u8]) -> Result<(u32, Vec<u8>), PackError> {
        let mut guest = self.guest()?;
        let mut args = Args::new(&mut guest);
        let ty = args.byte_slice(ty.as_bytes())?;
        let cx = args.byte_slice(cx)?;
        let out = args.descriptor_out()?;
        let status = args.guest.def(ty, cx, out, DEFAULT_SETUP_FUEL)?;
        Ok((status, args.written(out)?))
    }
}

impl Guest {
    /// Reads the pack's descriptor.
    fn descriptor(&mut self) -> Result<PackDef, PackError> {
        let mut args = Args::new(self);
        let out = args.descriptor_out()?;
        let status = args.guest.pack_def(out, DEFAULT_SETUP_FUEL)?;
        PackDef::decode(status, Some(&args.written(out)?))
    }
}

impl From<PackError> for MakeError {
    /// A trap means the guest panicked. Any other failure is the host's.
    fn from(error: PackError) -> Self {
        match error {
            PackError::Trap(trap) => MakeError::Panicked(trap.to_string()),
            error => MakeError::Wasm(error.to_string()),
        }
    }
}

impl GuestRing {
    /// Allocates a zeroed region of `len` bytes in the guest, for a remade
    /// guest's constructor to lay out its IO arena in.
    fn alloc_zeroed(guest: &mut Guest, len: usize) -> Result<GuestRing, MakeError> {
        let len = guest_usize(len)?;
        let offset = guest.alloc_nonnull(len, 8)?;
        let zeroes = vec![0; len as usize];
        guest.write(offset, &zeroes).map_err(PackError::from)?;
        Ok(GuestRing { offset, len })
    }

    /// Creates a ring in guest memory to mirror `port`'s real ring of
    /// `capacity` bytes, with `readers` reader slots.
    ///
    /// The copy is [`COPY_FACTOR`] times as large. The host formats it before
    /// the guest sees it.
    fn create(
        guest: &mut Guest,
        port: &PortDef,
        capacity: usize,
        readers: usize,
    ) -> Result<(GuestRing, RingBuffer), MakeError> {
        let too_large = || MakeError::MirrorTooLarge { capacity };
        let config = mirror_config(capacity, COPY_FACTOR, readers)?;
        let len = config.region_len().map_err(|_| too_large())?;
        let len = u32::try_from(len).map_err(|_| too_large())?;
        let offset = guest
            .alloc_nonnull(len, PAYLOAD_ALIGNMENT as u32)
            .map_err(|e| copy_ring_error(e, port, len))?;
        let base = guest
            .region(offset, len as usize)
            .map_err(PackError::from)?;
        // SAFETY: the region is `len` bytes in the guest's memory, and the
        // guest has not seen it yet. Every handle on the ring either ends up in
        // `WasmStep::mirrors`, which is declared before `guest`, or is dropped
        // before `guest` on an error. So the memory outlives all of them. From
        // then on, the guest and host both follow the ring protocol.
        let ring = unsafe { RingBuffer::create_raw(base.as_ptr(), len as usize, config) }
            .map_err(|e| MakeError::Wasm(e.to_string()))?;
        Ok((GuestRing { offset, len }, ring))
    }
}

/// Names `port` when the guest allocator refuses its `len`-byte copy ring.
fn copy_ring_error(error: PackError, port: &PortDef, len: u32) -> MakeError {
    match error {
        PackError::Wasm(WasmError::Alloc(_)) => MakeError::CopyRingTooLarge {
            port: port.name.to_string(),
            len: len as usize,
        },
        error => error.into(),
    }
}

/// Makes the host's mirror of the IO arena the guest laid out at `region`,
/// and the copy that keeps the two in step.
fn attach(
    guest: &Guest,
    io: &mut IoState,
    instance: &Instance,
    region: GuestRing,
    sq: View<NoWake>,
    cq: View<NoWake>,
) -> Result<IoCopy, MakeError> {
    let len = region.len as usize;
    let mirror = io.get_or_add_member(&instance.id);
    if mirror.region().is_none() {
        mirror.set_owned(vec![0; len].into());
    }
    if mirror.region().is_none_or(|(_, l)| l != len) {
        return Err(MakeError::Wasm("a remade guest moved its IO arena".into()));
    }
    let base = guest
        .host_ptr(region.offset, len)
        .map_err(PackError::from)?;
    let ops = instance.def.io.map_or(DEFAULT_OPS, |ports| ports.ops);
    let guest = NonNull::slice_from_raw_parts(base, len);
    // SAFETY: the guest's memory never moves, and `WasmStep` drops the copy
    // before the guest.
    Ok(unsafe {
        IoCopy::new(
            guest,
            mirror,
            Input::new(vec![sq]),
            Input::new(vec![cq]),
            ops,
        )
    })
}

/// Copies the `create` arguments into guest memory and calls `metor_fsw_create`.
fn call_create(
    guest: &mut Guest,
    ty: &[u8],
    params: &[u8],
    def: &[u8],
    inputs: &[Vec<GuestRing>],
    outputs: &[GuestRing],
    io_arena: Option<GuestRing>,
) -> Result<(u32, GuestRing), MakeError> {
    let mut args = Args::new(guest);
    let ty = args.byte_slice(ty)?;
    let params = args.byte_slice(params)?;
    let def = args.byte_slice(def)?;
    let edges = inputs
        .iter()
        .map(|edge| args.rings(edge))
        .collect::<Result<Vec<_>, _>>()?;
    let inputs = args.ports(&edges)?;
    let outputs = args.ring_slice(outputs)?;
    let io_arena = args.io_arena(io_arena)?;
    let handle = args.word()?;
    let out = args.out(16 * 1024)?;
    let create = (
        ty,
        params,
        def,
        inputs,
        outputs,
        io_arena,
        handle,
        out.dst,
        out.capacity,
        out.written,
    );
    let status = args
        .guest
        .create(create, DEFAULT_SETUP_FUEL)
        .map_err(PackError::from)?;
    MakeError::check_create(status, args.written(out).ok().as_deref())?;
    let instance_handle = args.guest.read_u32(handle).map_err(PackError::from)?;
    if instance_handle == 0 {
        return Err(MakeError::Pack("returned a null instance handle".into()));
    }
    Ok((instance_handle, args.ring(io_arena)?))
}

/// The guest copies of a system's rings.
struct Copies<R> {
    /// The mirrors between each copy and its real ring.
    mirrors: Vec<Mirror<NoWake>>,
    /// Where each copy is in guest memory.
    rings: Vec<R>,
    /// A second reader on the copy of the IO port, for `IoCopy`.
    io: Option<View<NoWake>>,
}

type CopiedRing = (GuestRing, Mirror<NoWake>, Option<View<NoWake>>);

/// Creates one guest copy ring and its mirror (real->copy for inputs,
/// copy->real for outputs), plus a second reader when `capped && port.is_io()`.
fn copy_ring(
    guest: &mut Guest,
    port: &PortDef,
    real: &RingBuffer,
    capped: bool,
    is_input: bool,
) -> Result<CopiedRing, MakeError> {
    let readers = 1 + usize::from(capped && port.is_io());
    let (guest_ring, copy) = GuestRing::create(guest, port, real.config().capacity, readers)?;
    // PANIC Safety: build counted one reader/writer on `real`, and `copy` is fresh.
    let (from, into) = if is_input {
        (
            real.view(NoWake).expect("a counted reader slot"),
            copy.writer(NoWake).expect("a fresh ring"),
        )
    } else {
        (
            copy.view(NoWake).expect("a fresh ring"),
            real.writer(NoWake).expect("one writer per output ring"),
        )
    };
    let io = (readers > 1).then(|| copy.view(NoWake).expect("a second reader"));
    Ok((guest_ring, Mirror::new(port.name.clone(), from, into), io))
}

impl Copies<Vec<GuestRing>> {
    /// Creates a guest copy of each input edge's ring, and mirrors that fill
    /// each copy from its real ring.
    fn inputs(
        guest: &mut Guest,
        ports: &[PortDef],
        inputs: &[Vec<&RingBuffer>],
        capped: bool,
    ) -> Result<Self, MakeError> {
        let mut copies = Copies {
            mirrors: Vec::new(),
            rings: Vec::with_capacity(ports.len()),
            io: None,
        };
        for (port, reals) in ports.iter().zip(inputs) {
            let mut edge = Vec::with_capacity(reals.len());
            for real in reals {
                let (ring, mirror, io) = copy_ring(guest, port, real, capped, true)?;
                copies.mirrors.push(mirror);
                copies.io = copies.io.or(io);
                edge.push(ring);
            }
            copies.rings.push(edge);
        }
        Ok(copies)
    }
}

impl Copies<GuestRing> {
    /// Creates a guest copy of each output ring, and mirrors that drain each
    /// copy into its real ring.
    fn outputs(
        guest: &mut Guest,
        ports: &[PortDef],
        outputs: &[&RingBuffer],
        capped: bool,
    ) -> Result<Self, MakeError> {
        let mut copies = Copies {
            mirrors: Vec::with_capacity(ports.len()),
            rings: Vec::with_capacity(ports.len()),
            io: None,
        };
        for (port, real) in ports.iter().zip(outputs) {
            let (ring, mirror, io) = copy_ring(guest, port, real, capped, false)?;
            copies.mirrors.push(mirror);
            copies.io = copies.io.or(io);
            copies.rings.push(ring);
        }
        Ok(copies)
    }
}
