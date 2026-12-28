//! [`Step`] implementation running one system of a [`LangPack`](super::LangPack).

use core::sync::atomic::{AtomicU32, Ordering};
use std::borrow::Cow;
use std::sync::Arc;

use metor_fsw_3_ring::NoWake;
use metor_lang::manifest::{RAN, System, WAITING};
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
/// Each cycle copies the newest valid sample of every input into the guest,
/// calls the system, and publishes the frames it wrote.
pub(super) struct LangStep<M: Machine> {
    inputs: Vec<Latch>,
    outputs: Vec<Publish>,
    dropped: Arc<AtomicU32>,
    log: LogPort,
    /// Absent if the pack never logs.
    logs: Option<Logs>,
    guest: M,
    step: M::Step,
    state: u32,
    params: u32,
    /// The address of each input's sample, or zero before its first.
    input_table: u32,
    output_table: u32,
    end: Option<EndReason>,
}

/// An input and the guest's copy of its newest valid sample.
struct Latch {
    input: Input<Stamped>,
    checks: Vec<Check>,
    size: usize,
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
            inputs.push(Latch {
                // PANIC Safety: the build pass counts one reader slot per edge.
                input: Input::new(
                    rings
                        .iter()
                        .map(|ring| ring.view(NoWake).expect("a counted reader slot"))
                        .collect(),
                ),
                checks: Check::all(&port.frame.fields),
                size: port.frame.size as usize,
                at: guest.alloc(port.frame.size).map_err(PackError::from)?,
                entry: input_table + M::ADDRESS * index as u32,
                last_fault: None,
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
        for latch in &mut self.inputs {
            latch.refresh(&mut self.guest, &mut self.log, now)?;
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
            let word = |at| -> Result<u32, WasmError> {
                let bytes = self.guest.bytes(at, size_of::<u32>())?;
                // PANIC Safety: `bytes` returns as many as it was asked for.
                Ok(u32::from_le_bytes(bytes.try_into().expect("4 bytes")))
            };
            let (count, dropped) = (word(publish.at)?, word(publish.at + 4)?);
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

impl Latch {
    /// Copies in the newest sample. A sample that cannot be read leaves the
    /// one before it, as [`Sample`](crate::Sample) does.
    fn refresh(
        &mut self,
        guest: &mut impl Machine,
        log: &mut LogPort,
        now: Timestamp,
    ) -> Result<(), WasmError> {
        let sample = match self.input.latest() {
            Ok(Some(sample)) => sample,
            Ok(None) => return Ok(()),
            Err(error) => {
                log.fault(now, "sample", error.to_string());
                return Ok(());
            }
        };
        let stamp = crate::record::Payload::timestamp(sample).unwrap_or(Timestamp(0));
        let bytes = zerocopy::IntoBytes::as_bytes(sample);
        let fault = if bytes.len() != self.size {
            Some("sample length does not match frame layout")
        } else if !self.checks.iter().all(|check| check.accepts(bytes)) {
            Some("a field holds a value its type does not have")
        } else {
            None
        };
        if let Some(reason) = fault {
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
