//! [`Step`] implementation running one system of a [`LangPack`](super::LangPack).

use core::sync::atomic::{AtomicU32, Ordering};
use std::borrow::Cow;
use std::sync::Arc;

use metor_fsw_3_ring::{NoWake, RingBuffer, frame_len};
use metor_lang::manifest::{Field, Type};
use metor_proto::types::Timestamp;
use metor_proto_wkt::LogEvent;

use crate::coordinator::{EndReason, MakeError, Params, Step, StepCx};
use crate::dl::{InstanceRings, PackError};
use crate::log::LogPort;
use crate::pack::def::Instance;
use crate::port::{Input, Output};
use crate::record::Bytes;
use crate::wasm::guest::{Trap, WasmError};

use super::Machine;
use super::frame::Stamped;
use super::logs::Logs;
use super::system::{self, Arg, Block, QUEUE_LEN, QUEUE_SIZE, System};
use super::value::{self, Check, encode_params};

/// Bytes of the time that a system is given.
const NOW_SIZE: u32 = size_of::<Timestamp>() as u32;

/// A function in a guest, and what to call it with.
///
/// Arguments stay where they are in the guest's memory, so that a step only
/// changes that. A machine passes each as its functions take it.
pub(super) struct Call<F> {
    pub func: F,
    /// Where the function leaves what it returns, if that is not nothing.
    pub result: Option<u32>,
    pub args: Vec<Passed>,
    /// The block of [`Machine::SLOT`] bytes for each argument.
    pub slots: u32,
}

/// An argument.
#[derive(Clone, Copy)]
pub(super) struct Passed {
    /// Where its value is, or nothing for the `None` of an optional argument.
    pub at: Option<u32>,
    pub by: By,
}

/// How WebAssembly takes an argument: a number, or the address of anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum By {
    Address,
    /// An `i32`, from this many bytes.
    Unsigned(u32),
    Signed(u32),
    I64,
    F32,
    F64,
}

impl By {
    fn of(ty: &Type) -> Self {
        match ty {
            Type::Bool => Self::Unsigned(1),
            Type::Enum { size: 8, .. } => Self::I64,
            Type::Enum { size, .. } => Self::Unsigned(*size),
            Type::Scalar(name) => match name.as_str() {
                "f32" => Self::F32,
                "f64" => Self::F64,
                "i8" | "i16" => Self::Signed(value::byte_len(ty)),
                "i64" | "u64" | "Timestamp" => Self::I64,
                _ => Self::Unsigned(value::byte_len(ty)),
            },
            _ => Self::Address,
        }
    }
}

impl Passed {
    fn address(at: u32) -> Self {
        Self {
            at: Some(at),
            by: By::Address,
        }
    }

    /// The parameter `field` of the block at `at`.
    fn field(at: u32, field: &Field) -> Self {
        Self {
            at: Some(at + field.offset),
            by: By::of(&field.ty),
        }
    }
}

/// Schedule step running a single system.
///
/// Each cycle copies the newest valid sample of every input into the guest, or
/// all of them if the system reads all, calls the system, and publishes the
/// frames it wrote.
pub(super) struct LangStep<M: Machine> {
    inputs: Vec<Port>,
    outputs: Vec<Publish>,
    dropped: Arc<AtomicU32>,
    log: LogPort,
    /// Absent if the pack never logs.
    logs: Option<Logs>,
    guest: M,
    call: Call<M::Func>,
    /// Where the guest reads the time, if it does.
    now: Option<u32>,
    end: Option<EndReason>,
}

enum Port {
    Latch(Latch),
    Queue(Queue),
}

/// An input and what its samples have to be.
struct Source {
    input: Input<Stamped>,
    checks: Vec<Check>,
    size: usize,
}

/// An input whose samples the guest reads one by one, and those it has not read
/// yet, in a block laid out as [`QUEUE_SIZE`] says.
struct Queue {
    source: Source,
    block: u32,
    /// The guest's copies.
    samples: u32,
    /// How many of them fit.
    room: u32,
    /// Which sample each of the guest's copies is.
    order: Vec<Arrival>,
    /// The bytes of the unread samples, in the order they came. Kept so that a
    /// step allocates nothing.
    unread: Vec<u8>,
}

/// What a [`Queue`] sorts its samples by.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Arrival {
    stamp: Timestamp,
    /// The index of the producer, which breaks a tie as in [`Input::latest`].
    producer: usize,
    /// Where it is in [`Queue::unread`].
    index: usize,
}

/// An input and the guest's copy of its newest valid sample.
struct Latch {
    source: Source,
    /// The guest's copy.
    at: u32,
    /// Which of the system's arguments it is.
    arg: usize,
    /// The system does not run before the first sample.
    required: bool,
    /// Timestamp and byte length of the last rejected sample, to avoid logging
    /// duplicate faults every cycle while the same invalid sample remains head.
    last_fault: Option<(Timestamp, usize)>,
}

/// An output and the frames the guest leaves for it, laid out as
/// [`system::Output`] says.
struct Publish {
    output: Output<Bytes>,
    at: u32,
    /// The address of the first frame.
    frames: u32,
    depth: u32,
    /// Bytes of a frame.
    size: u32,
    count: Count,
}

/// What says how many frames there are.
#[derive(Clone, Copy)]
enum Count {
    /// The two counts that an `Output` starts with.
    Counts,
    /// The byte after an optional frame.
    Flag,
    /// It always returns one.
    One,
}

impl<M: Machine> core::fmt::Debug for LangStep<M> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LangStep")
            .field("inputs", &self.inputs.len())
            .field("outputs", &self.outputs.len())
            .field("ended", &self.end)
            .finish()
    }
}

impl<M: Machine> LangStep<M> {
    pub(super) fn new(
        system: &System,
        given: &serde_json::Value,
        instance: &Instance,
        rings: InstanceRings<'_>,
        mut guest: M,
        logs: Option<Logs>,
    ) -> Result<Self, MakeError> {
        if rings.inputs.len() != system.inputs.len() {
            return Err(MakeError::Pack(format!(
                "expected {} input rings for `{}`, got {}",
                system.inputs.len(),
                system.name,
                rings.inputs.len()
            )));
        }
        let (for_state, for_system) = split(system, given);
        let mut state = 0;
        if let Some(found) = &system.state {
            state = guest.alloc(found.size).map_err(PackError::from)?;
            let name = &found.constructor;
            if found.params.fields.is_empty() {
                guest.fill(name, state)?;
            } else {
                construct(&mut guest, state, found, &for_state)?;
            }
        }
        let mut memory = 0;
        if let Some(found) = &system.memory {
            memory = guest.alloc(found.size).map_err(PackError::from)?;
            guest.fill(&found.constructor, memory)?;
        }
        let params = alloc_params(&mut guest, &system.name, &system.params)?;
        set_params(&mut guest, &system.params, &for_system, params)?;
        let arg_of = |arg: Arg| system.args.iter().position(|a| *a == arg);
        let mut inputs = Vec::with_capacity(system.inputs.len());
        let mut blocks = Vec::with_capacity(system.inputs.len());
        for (index, (port, rings)) in system.inputs.iter().zip(rings.inputs).enumerate() {
            let views = rings.iter().map(|ring| {
                // PANIC Safety: the build pass counts one reader slot per edge.
                ring.view(NoWake).expect("a counted reader slot")
            });
            let source = Source {
                input: Input::new(views.collect()),
                checks: Check::all(&port.frame.fields),
                size: port.frame.size as usize,
            };
            inputs.push(if port.queue {
                let queue = Queue::new(&mut guest, source, rings).map_err(PackError::from)?;
                blocks.push(Some(queue.block));
                Port::Queue(queue)
            } else {
                blocks.push(None);
                Port::Latch(Latch {
                    source,
                    at: guest.alloc(port.frame.size).map_err(PackError::from)?,
                    // PANIC Safety: `system::systems` lists each input it finds
                    // as an argument.
                    arg: arg_of(Arg::Input(index)).expect("an argument"),
                    required: port.required,
                    last_fault: None,
                })
            });
        }
        let dropped = Arc::<AtomicU32>::default();
        // The last ring is `log`, which the manifest does not list.
        if rings.outputs.len() != system.outputs.len() + 1 {
            return Err(MakeError::Pack(format!(
                "expected {} output rings for `{}`, got {}",
                system.outputs.len() + 1,
                system.name,
                rings.outputs.len()
            )));
        }
        let mut outputs = Vec::with_capacity(system.outputs.len());
        for (port, ring) in system.outputs.iter().zip(rings.outputs) {
            let at = guest.alloc(port.size).map_err(PackError::from)?;
            let size = port.frame.size;
            // PANIC Safety: build allocates one ring per output.
            let writer = ring.writer(NoWake).expect("one writer per output ring");
            outputs.push(Publish {
                output: Output::with_dropped_counter(writer, size as usize, dropped.clone()),
                at,
                frames: at + port.frames_at(),
                depth: port.depth,
                size,
                count: match port {
                    system::Output { name: Some(_), .. } => Count::Counts,
                    system::Output { optional: true, .. } => Count::Flag,
                    _ => Count::One,
                },
            });
        }
        let mut now = None;
        if system.args.contains(&Arg::Now) {
            now = Some(guest.alloc(NOW_SIZE).map_err(PackError::from)?);
        }
        let args = system.args.iter().map(|arg| match arg {
            Arg::State => Passed::address(state),
            Arg::Memory => Passed::address(memory),
            Arg::Now => Passed {
                at: now,
                by: By::I64,
            },
            Arg::Input(i) => Passed {
                at: blocks[*i],
                by: By::Address,
            },
            Arg::Output(i) => Passed::address(outputs[*i].at),
            Arg::Param(i) => Passed::field(params, &system.params.fields[*i]),
        });
        let mut returned = outputs.iter();
        let returned = returned.find(|output| !matches!(output.count, Count::Counts));
        let returned = returned.map(|output| output.at);
        let call = prepare(&mut guest, &system.name, returned, args.collect());
        let call = call.map_err(PackError::from)?;
        let log = instance.def.log.and_then(|log| rings.outputs.get(log));
        let log = log.ok_or_else(|| MakeError::Pack("the system has no `log` port".into()))?;
        // PANIC Safety: build allocates one ring per output.
        let log = log.writer(NoWake).expect("one writer per output ring");
        Ok(Self {
            inputs,
            outputs,
            dropped,
            log: LogPort::new(Output::<LogEvent>::new(log)),
            logs,
            call,
            now,
            guest,
            end: None,
        })
    }

    /// Runs the system, returning whether it had the inputs it needs.
    fn run(&mut self, now: Timestamp) -> Result<bool, Failure> {
        let mut waits = false;
        for port in &mut self.inputs {
            match port {
                Port::Latch(latch) => {
                    let at = &mut self.call.args[latch.arg].at;
                    latch.refresh(&mut self.guest, &mut self.log, now, at)?;
                    waits |= latch.required && at.is_none();
                }
                Port::Queue(queue) => queue.refresh(&mut self.guest, &mut self.log, now)?,
            }
        }
        if waits {
            return Ok(false);
        }
        for publish in &self.outputs {
            if matches!(publish.count, Count::Counts) {
                self.guest.write(publish.at, &[0; 2 * size_of::<u32>()])?;
            }
        }
        if let Some(at) = self.now {
            self.guest.write(at, &now.0.to_le_bytes())?;
        }
        self.guest.run(&self.call, false)?;
        Ok(true)
    }

    /// Forwards what the guest logged, however its run went.
    fn drain_logs(&mut self, now: Timestamp) -> Result<(), Failure> {
        match &self.logs {
            Some(logs) => Ok(logs.drain(&mut self.guest, &mut self.log, now)?),
            None => Ok(()),
        }
    }

    /// Publishes the frames that the guest left. Those it gave no timestamp get
    /// `now`.
    fn publish(&mut self, now: Timestamp) -> Result<(), Failure> {
        for publish in &mut self.outputs {
            let (count, dropped) = match publish.count {
                Count::Counts => (
                    word(&self.guest, publish.at)?,
                    word(&self.guest, publish.at + 4)?,
                ),
                Count::Flag => (self.guest.bytes(publish.at + publish.size, 1)?[0].into(), 0),
                Count::One => (1, 0),
            };
            if count > publish.depth {
                return Err(WasmError::OutOfBounds {
                    offset: publish.at,
                    len: count as usize,
                }
                .into());
            }
            self.dropped.fetch_add(dropped, Ordering::Relaxed);
            for i in 0..count {
                let at = publish.frames + i * publish.size;
                if stamp(self.guest.bytes(at, NOW_SIZE as usize)?) == UNSTAMPED {
                    self.guest.write(at, &now.0.to_le_bytes())?;
                }
                let frame = self.guest.bytes(at, publish.size as usize)?;
                // `dropped` counts a frame that does not fit.
                let _ = publish.output.write(frame);
            }
        }
        Ok(())
    }

    fn fail(&mut self, now: Timestamp, failure: Failure) {
        let (kind, message, reason) = failure.describe();
        self.log.fault(now, kind, message);
        self.end = Some(reason);
        // Frees the reader slots, so that producers do not wait for them.
        self.inputs.clear();
    }
}

fn word(guest: &impl Machine, at: u32) -> Result<u32, WasmError> {
    let bytes = guest.bytes(at, size_of::<u32>())?;
    // PANIC Safety: `bytes` returns as many as it was asked for.
    Ok(u32::from_le_bytes(bytes.try_into().expect("4 bytes")))
}

/// How many samples of `size` bytes `rings` hold at most.
fn room(rings: &[&RingBuffer], size: u32) -> Option<u32> {
    let rings = rings.iter();
    let room = rings.map(|ring| ring.config().capacity / frame_len(size as usize));
    u32::try_from(room.sum::<usize>()).ok()
}

/// Bytes of each block that `system` needs, given the bytes of a slot, or
/// `None` if one is too large. Without `rings` it leaves out those of queues.
pub(super) fn blocks(
    system: &System,
    rings: Option<&InstanceRings<'_>>,
    slot: u32,
) -> Option<Vec<u32>> {
    let slots = |args: usize| slot.checked_mul(u32::try_from(args).ok()?);
    let mut blocks = vec![system.params.size, NOW_SIZE, slots(system.args.len())?];
    if let Some(state) = &system.state {
        let args = 1 + state.params.fields.len();
        blocks.extend([state.size, state.params.size, slots(args)?]);
    }
    blocks.extend(system.memory.iter().map(|memory| memory.size));
    for (i, input) in system.inputs.iter().enumerate() {
        if !input.queue {
            blocks.push(input.frame.size);
        } else if let Some(rings) = rings.and_then(|rings| rings.inputs.get(i)) {
            blocks.push(QUEUE_SIZE);
            blocks.push(room(rings, input.frame.size)?.checked_mul(input.frame.size)?);
        }
    }
    blocks.extend(system.outputs.iter().map(|output| output.size));
    Some(blocks)
}

/// Reserves a block of parameters, with the defaults of the function `name`.
pub(super) fn alloc_params(
    guest: &mut impl Machine,
    name: &str,
    params: &Block,
) -> Result<u32, PackError> {
    let at = guest.alloc(params.size)?;
    if params.defaults > 0 {
        guest.fill(&format!("{name}.defaults"), at)?;
    }
    Ok(at)
}

/// Checks that `guest` has the functions of `system`, with the types that its
/// manifest says.
pub(super) fn check_functions(guest: &mut impl Machine, system: &System) -> Result<(), WasmError> {
    // `By` alone decides a type.
    let passed = |by| Passed { at: None, by };
    let field = |field: &Field| passed(By::of(&field.ty));
    if let Some(state) = &system.state
        && !state.params.fields.is_empty()
    {
        let fields = state.params.fields.iter().map(field);
        let args: Vec<_> = [passed(By::Address)].into_iter().chain(fields).collect();
        guest.func(&state.constructor, false, &args)?;
    }
    let args = system.args.iter().map(|arg| match arg {
        Arg::State | Arg::Memory | Arg::Input(_) | Arg::Output(_) => passed(By::Address),
        Arg::Now => passed(By::I64),
        Arg::Param(i) => field(&system.params.fields[*i]),
    });
    let returns = system.outputs.iter().any(|output| output.name.is_none());
    guest.func(&system.name, returns, &args.collect::<Vec<_>>())?;
    Ok(())
}

fn prepare<M: Machine>(
    guest: &mut M,
    name: &str,
    result: Option<u32>,
    args: Vec<Passed>,
) -> Result<Call<M::Func>, WasmError> {
    let too_large = || WasmError::TooLarge(usize::MAX);
    let count = u32::try_from(args.len()).map_err(|_| too_large())?;
    let slots = guest.alloc(M::SLOT.checked_mul(count).ok_or_else(too_large)?)?;
    Ok(Call {
        func: guest.func(name, result.is_some(), &args)?,
        result,
        args,
        slots,
    })
}

/// Makes a state at `at` from the parameters `given`.
fn construct(
    guest: &mut impl Machine,
    at: u32,
    state: &system::State,
    given: &serde_json::Value,
) -> Result<(), MakeError> {
    let name = &state.constructor;
    let params = alloc_params(guest, name, &state.params)?;
    set_params(guest, &state.params, given, params)?;
    let fields = state.params.fields.iter();
    let fields = fields.map(|field| Passed::field(params, field));
    let args = [Passed::address(at)].into_iter().chain(fields).collect();
    let call = prepare(guest, name, None, args).map_err(PackError::from)?;
    let made = guest.run(&call, true);
    made.map_err(|failure| MakeError::Pack(format!("`{name}`: {}", failure.describe().1)))
}

/// Splits a system's configuration into the parameters of its state, and the rest.
fn split(system: &System, given: &serde_json::Value) -> (serde_json::Value, serde_json::Value) {
    let mut rest = given.clone();
    let mut state = serde_json::Map::new();
    if let (Some(found), Some(rest)) = (&system.state, rest.as_object_mut()) {
        for field in &found.params.fields {
            state.extend(rest.remove_entry(&field.name));
        }
    }
    (state.into(), rest)
}

fn set_params(
    guest: &mut impl Machine,
    params: &Block,
    given: &serde_json::Value,
    at: u32,
) -> Result<(), MakeError> {
    let len = params.size as usize;
    let mut bytes = guest.bytes(at, len).map_err(PackError::from)?.to_vec();
    encode_params(&params.fields, Params(given), &mut bytes)?;
    Ok(guest.write(at, &bytes).map_err(PackError::from)?)
}

impl Source {
    /// Why `sample` is not one that the guest can have.
    fn refusal(checks: &[Check], size: usize, sample: &[u8]) -> Option<&'static str> {
        if sample.len() != size {
            Some("sample length does not match frame layout")
        } else if !checks.iter().all(|check| check.accepts(sample)) {
            Some("a field holds a value its type does not have")
        } else {
            None
        }
    }
}

impl Queue {
    fn new(
        guest: &mut impl Machine,
        source: Source,
        rings: &[&RingBuffer],
    ) -> Result<Self, WasmError> {
        let size = source.size;
        let too_large = || WasmError::TooLarge(usize::MAX);
        let room = room(rings, size as u32).ok_or_else(too_large)?;
        let bytes = room.checked_mul(size as u32).ok_or_else(too_large)?;
        let block = guest.alloc(QUEUE_SIZE)?;
        let samples = guest.alloc(bytes)?;
        Ok(Self {
            source,
            block,
            samples,
            room,
            unread: Vec::with_capacity(bytes as usize),
            order: Vec::with_capacity(room as usize),
        })
    }

    /// Drops the samples that the guest has read, and adds the new ones. Any
    /// that do not fit wait in their rings.
    fn refresh(
        &mut self,
        guest: &mut impl Machine,
        log: &mut LogPort,
        now: Timestamp,
    ) -> Result<(), WasmError> {
        let left = word(guest, self.block + QUEUE_LEN)? as usize;
        // Compiled code only makes the slice smaller, from its start.
        let Some(read) = self.order.len().checked_sub(left) else {
            return Err(WasmError::OutOfBounds {
                offset: self.block,
                len: left,
            });
        };
        let Source {
            input,
            checks,
            size,
        } = &mut self.source;
        let size = *size;
        let room = self.room as usize;
        let kept = guest.bytes(self.samples + (read * size) as u32, left * size)?;
        self.unread.clear();
        self.unread.extend_from_slice(kept);
        self.order.drain(..read);
        for (index, arrival) in self.order.iter_mut().enumerate() {
            arrival.index = index;
        }
        for (producer, sample) in input.drain_each().take(room - left) {
            let sample = match sample {
                Ok(sample) => zerocopy::IntoBytes::as_bytes(sample),
                Err(error) => {
                    log.fault(now, "sample", error.to_string());
                    continue;
                }
            };
            if let Some(reason) = Source::refusal(checks, size, sample) {
                log.fault(now, "sample", reason);
                continue;
            }
            self.order.push(Arrival {
                stamp: stamp(sample),
                producer,
                index: self.order.len(),
            });
            self.unread.extend_from_slice(sample);
        }
        if read == 0 && self.order.len() == left {
            return Ok(());
        }
        self.order.sort_unstable();
        for (to, arrival) in (0_u32..).zip(&self.order) {
            let sample = &self.unread[arrival.index * size..][..size];
            guest.write(self.samples + to * size as u32, sample)?;
        }
        let count = self.order.len() as u32;
        guest.write_address(self.block, self.samples)?;
        guest.write(self.block + QUEUE_LEN, &count.to_le_bytes())
    }
}

/// The timestamp of a frame that was given none.
const UNSTAMPED: Timestamp = Timestamp(i64::MIN);

/// The timestamp that starts a frame.
fn stamp(sample: &[u8]) -> Timestamp {
    let bytes = sample.first_chunk().copied();
    Timestamp(i64::from_le_bytes(bytes.unwrap_or_default()))
}

impl Latch {
    /// Copies in the newest sample, and says where in `at`. A sample that cannot be read leaves the
    /// one before it, as [`Sample`](crate::Sample) does.
    fn refresh(
        &mut self,
        guest: &mut impl Machine,
        log: &mut LogPort,
        now: Timestamp,
        at: &mut Option<u32>,
    ) -> Result<(), WasmError> {
        let sample = match self.source.input.latest() {
            Ok(Some(sample)) => sample,
            Ok(None) => return Ok(()),
            Err(error) => {
                log.fault(now, "sample", error.to_string());
                return Ok(());
            }
        };
        let stamp = crate::record::Payload::timestamp(sample).unwrap_or(Timestamp(0));
        let bytes = zerocopy::IntoBytes::as_bytes(sample);
        if let Some(reason) = Source::refusal(&self.source.checks, self.source.size, bytes) {
            let key = (stamp, bytes.len());
            if self.last_fault != Some(key) {
                self.last_fault = Some(key);
                log.fault(now, "sample", reason);
            }
            return Ok(());
        }
        self.last_fault = None;
        guest.write(self.at, bytes)?;
        *at = Some(self.at);
        Ok(())
    }
}

/// Why a guest cannot go on.
pub(super) enum Failure {
    Trap(Trap),
    /// Machine code stopped itself, and said why.
    Stopped(&'static str),
    /// The module left its memory in a state its manifest does not allow.
    Memory(WasmError),
    Status,
}

impl From<Trap> for Failure {
    fn from(trap: Trap) -> Self {
        Self::Trap(trap)
    }
}

impl From<WasmError> for Failure {
    fn from(error: WasmError) -> Self {
        Self::Memory(error)
    }
}

impl Failure {
    /// Returns the kind and message to log, and why the step ended.
    fn describe(self) -> (&'static str, Cow<'static, str>, EndReason) {
        match self {
            Self::Trap(Trap::OutOfFuel) => (
                "fuel",
                "the guest ran out of fuel".into(),
                EndReason::Failed("out of fuel".into()),
            ),
            Self::Trap(trap) => ("trap", trap.as_str().into(), EndReason::Panicked),
            Self::Stopped(reason) => ("trap", reason.into(), EndReason::Panicked),
            Self::Memory(error) => ("trap", error.to_string().into(), EndReason::Panicked),
            Self::Status => (
                "bad_status",
                "guest returned an unknown status".into(),
                EndReason::Panicked,
            ),
        }
    }
}

impl<M: Machine> Step for LangStep<M> {
    fn execute(&mut self, now: Timestamp, _cx: &mut StepCx<'_>) {
        if self.end.is_some() {
            return;
        }
        let ran = self.run(now);
        let drained = self.drain_logs(now);
        let done = ran.and_then(|ran| {
            drained?;
            if ran { self.publish(now) } else { Ok(()) }
        });
        if let Err(failure) = done {
            self.fail(now, failure);
        }
        self.log.report_failed_writes(&self.dropped, now);
        self.log.flush(now);
    }

    fn fault(&mut self, now: Timestamp, message: &str) {
        self.log.fault(now, "panic", message.to_string());
    }

    fn ended(&self) -> Option<&EndReason> {
        self.end.as_ref()
    }
}
