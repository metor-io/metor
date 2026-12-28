//! [`Step`] implementation running one system of a [`LangPack`](super::LangPack).

use core::sync::atomic::{AtomicU32, Ordering};
use std::borrow::Cow;
use std::sync::Arc;

use metor_fsw_3_ring::{NoWake, RingBuffer, frame_len};
use metor_lang::manifest::{QUEUE_COUNT, QUEUE_READ, QUEUE_SIZE, RAN, System, WAITING};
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
use super::value::{Check, encode_params};

/// Addresses passed to `step`: `(state, now, params, inputs, outputs)`.
pub(super) type StepArgs = (u32, i64, u32, u32, u32);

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
    step: M::Step,
    state: u32,
    params: u32,
    /// The address of each input's queue, or of its sample, which is zero
    /// before its first.
    input_table: u32,
    output_table: u32,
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
    /// The input's entry in the input table.
    entry: u32,
    /// Timestamp and byte length of the last rejected sample, to avoid logging
    /// duplicate faults every cycle while the same invalid sample remains head.
    last_fault: Option<(Timestamp, usize)>,
}

/// An output and the frames the guest leaves for it, laid out as
/// [`metor_lang::manifest::Output`] says.
struct Publish {
    output: Output<Bytes>,
    at: u32,
    /// The address of the first frame.
    frames: u32,
    depth: u32,
    /// Bytes of a frame.
    size: u32,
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
        let step = guest.step(system).map_err(PackError::from)?;
        let state = match system.state_size {
            0 => 0,
            size => guest.alloc_initialized(system, "init", size)?,
        };
        let params = guest.alloc_initialized(system, "params", system.params_size)?;
        set_params(&mut guest, system, given, params)?;
        let input_table = alloc_table(&mut guest, system.inputs.len())?;
        let mut inputs = Vec::with_capacity(system.inputs.len());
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
            let entry = input_table + M::ADDRESS * index as u32;
            inputs.push(if port.queue {
                let queue = Queue::new(&mut guest, source, rings, entry);
                Port::Queue(queue.map_err(PackError::from)?)
            } else {
                Port::Latch(Latch {
                    source,
                    at: guest.alloc(port.frame.size).map_err(PackError::from)?,
                    entry,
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
        let output_table = alloc_table(&mut guest, system.outputs.len())?;
        let mut outputs = Vec::with_capacity(system.outputs.len());
        for (index, (port, ring)) in system.outputs.iter().zip(rings.outputs).enumerate() {
            let too_large = || PackError::from(WasmError::TooLarge(usize::MAX));
            let len = port.size().ok_or_else(too_large)?;
            let at = guest.alloc(len).map_err(PackError::from)?;
            guest
                .write_address(output_table + M::ADDRESS * index as u32, at)
                .map_err(PackError::from)?;
            let size = port.frame.size;
            // PANIC Safety: build allocates one ring per output.
            let writer = ring.writer(NoWake).expect("one writer per output ring");
            outputs.push(Publish {
                output: Output::with_dropped_counter(writer, size as usize, dropped.clone()),
                at,
                frames: at + port.frames_at(),
                depth: port.depth,
                size,
            });
        }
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
            step,
            state,
            params,
            input_table,
            output_table,
            guest,
            end: None,
        })
    }

    /// Runs the system, returning whether it had the inputs it needs.
    fn run(&mut self, now: Timestamp) -> Result<bool, Failure> {
        for port in &mut self.inputs {
            match port {
                Port::Latch(latch) => latch.refresh(&mut self.guest, &mut self.log, now)?,
                Port::Queue(queue) => queue.refresh(&mut self.guest, &mut self.log, now)?,
            }
        }
        let args = (
            self.state,
            now.0,
            self.params,
            self.input_table,
            self.output_table,
        );
        match self.guest.run(self.step, args)? {
            RAN => Ok(true),
            WAITING => Ok(false),
            _ => Err(Failure::Status),
        }
    }

    /// Forwards what the guest logged, however its run went.
    fn drain_logs(&mut self, now: Timestamp) -> Result<(), Failure> {
        match &self.logs {
            Some(logs) => Ok(logs.drain(&mut self.guest, &mut self.log, now)?),
            None => Ok(()),
        }
    }

    /// Publishes the frames that the guest left.
    fn publish(&mut self) -> Result<(), Failure> {
        for publish in &mut self.outputs {
            let count = word(&self.guest, publish.at)?;
            let dropped = word(&self.guest, publish.at + 4)?;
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

/// Bytes of each block that [`Queue::new`] reserves for `system`, or `None` if
/// one is too large.
pub(super) fn queue_blocks(system: &System, rings: &InstanceRings<'_>) -> Option<Vec<u32>> {
    let inputs = system.inputs.iter().zip(rings.inputs);
    let queues = inputs.filter(|(input, _)| input.queue);
    let blocks = queues.flat_map(|(input, rings)| {
        let samples = room(rings, input.frame.size).and_then(|n| n.checked_mul(input.frame.size));
        [Some(QUEUE_SIZE), samples]
    });
    blocks.collect()
}

/// Reserves a table of `count` addresses.
fn alloc_table<M: Machine>(guest: &mut M, count: usize) -> Result<u32, PackError> {
    let bytes = u32::try_from(count)
        .ok()
        .and_then(|count| M::ADDRESS.checked_mul(count))
        .ok_or(WasmError::TooLarge(usize::MAX))?;
    Ok(guest.alloc(bytes)?)
}

fn set_params(
    guest: &mut impl Machine,
    system: &System,
    given: &serde_json::Value,
    at: u32,
) -> Result<(), MakeError> {
    let len = system.params_size as usize;
    let mut bytes = guest.bytes(at, len).map_err(PackError::from)?.to_vec();
    encode_params(&system.params, Params(given), &mut bytes)?;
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
        entry: u32,
    ) -> Result<Self, WasmError> {
        let size = source.size;
        let too_large = || WasmError::TooLarge(usize::MAX);
        let room = room(rings, size as u32).ok_or_else(too_large)?;
        let bytes = room.checked_mul(size as u32).ok_or_else(too_large)?;
        let block = guest.alloc(QUEUE_SIZE)?;
        let samples = guest.alloc(bytes)?;
        guest.write_address(block, samples)?;
        guest.write_address(entry, block)?;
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
        let count = word(guest, self.block + QUEUE_COUNT)?;
        let read = word(guest, self.block + QUEUE_READ)?;
        // Compiled code changes only how many it read, and up to `count`.
        if read > count || count as usize != self.order.len() {
            return Err(WasmError::OutOfBounds {
                offset: self.block,
                len: count as usize,
            });
        }
        let Source {
            input,
            checks,
            size,
        } = &mut self.source;
        let size = *size;
        let (left, room) = ((count - read) as usize, self.room as usize);
        let kept = guest.bytes(self.samples + read * size as u32, left * size)?;
        self.unread.clear();
        self.unread.extend_from_slice(kept);
        self.order.drain(..read as usize);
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
        guest.write(self.block + QUEUE_COUNT, &count.to_le_bytes())?;
        guest.write(self.block + QUEUE_READ, &0_u32.to_le_bytes())
    }
}

/// The timestamp that starts a frame.
fn stamp(sample: &[u8]) -> Timestamp {
    let bytes = sample.first_chunk().copied();
    Timestamp(i64::from_le_bytes(bytes.unwrap_or_default()))
}

impl Latch {
    /// Copies in the newest sample. A sample that cannot be read leaves the
    /// one before it, as [`Sample`](crate::Sample) does.
    fn refresh(
        &mut self,
        guest: &mut impl Machine,
        log: &mut LogPort,
        now: Timestamp,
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
        guest.write_address(self.entry, self.at)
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
            if ran { self.publish() } else { Ok(()) }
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
