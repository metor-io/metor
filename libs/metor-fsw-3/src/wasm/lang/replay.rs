//! Runs what a module holds outside a target: a system over recorded samples,
//! or a function that sends messages.

use metor_fsw_3_ring::{Config, NoWake, RingBuffer, View, WriteError, Writer};
use metor_lang::manifest::System;
use metor_proto::types::Timestamp;
use metor_proto_wkt::LogEvent;
use wasmi::Val;

use super::unknown;
use super::{Code, LangGuest, LangPack, Machine, Sent, system_def};
use crate::coordinator::{EndReason, MakeError, Step, StepCx};
use crate::def::DefCx;
use crate::dl::{InstanceRings, PackError};
use crate::io::IoState;
use crate::pack::def::Instance;
use crate::port::{Input, ring_capacity};
use crate::record::Record;
use crate::wasm::guest::{Trap, WasmError, call_any};

/// Samples a ring holds. Each is read before the next is written.
const DEPTH: usize = 2;
/// Log lines one step can leave.
const LOG_DEPTH: usize = 64;

/// One instance of a system, run a step at a time on samples it is handed.
///
/// It is the same step a target runs, on rings of its own.
pub struct Replay {
    // Dropped first, as it uses the rings.
    step: Box<dyn Step>,
    inputs: Vec<Writer<NoWake>>,
    output: Option<View<NoWake>>,
    log: Input<LogEvent>,
    io: IoState,
}

impl core::fmt::Debug for Replay {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Replay")
            .field("inputs", &self.inputs.len())
            .field("ended", &self.step.ended())
            .finish()
    }
}

/// What one step left.
#[derive(Clone, Debug, Default)]
pub struct Stepped {
    /// The frame it returned, if it returned one.
    pub output: Option<Vec<u8>>,
    pub lines: Vec<LogEvent>,
    /// Set if this was the last step, because it trapped or ran out of fuel.
    pub ended: Option<EndReason>,
}

/// A slice to pass to a function.
#[derive(Clone, Copy, Debug)]
pub struct Arg<'a> {
    /// The elements, one after another as `metor-lang` lays them out.
    pub bytes: &'a [u8],
    /// How many there are.
    pub count: usize,
}

/// What a call left.
#[derive(Clone, Debug, Default)]
pub struct Called {
    /// What it logged and sent, in order.
    pub sent: Vec<Sent>,
    /// How much more it logged or sent than there was room for.
    pub dropped: u32,
    /// Why it stopped, if it did not finish.
    pub ended: Option<Trap>,
}

impl LangPack {
    /// Makes an instance of the system `ty` to run outside a target.
    ///
    /// # Errors
    ///
    /// If there is no such system, or it does not take `params`.
    pub fn replay(&self, ty: &str, params: &serde_json::Value) -> Result<Replay, MakeError> {
        let system = self
            .system(ty)
            .ok_or_else(|| MakeError::Pack(unknown(ty)))?;
        let ring = |len: usize, depth: usize| {
            let too_large = || PackError::from(WasmError::TooLarge(len));
            RingBuffer::create_in_memory(Config {
                capacity: ring_capacity(len, depth).ok_or_else(too_large)?,
                max_readers: 1,
            })
            .map_err(|_| too_large())
        };
        let def = system_def(system, &DefCx::empty()).map_err(PackError::from)?;
        let System { inputs, output, .. } = system;
        let inputs = inputs.iter();
        let inputs = inputs.map(|input| ring(input.frame.size as usize, DEPTH));
        let inputs = inputs.collect::<Result<Vec<_>, _>>()?;
        let mut outputs = Vec::new();
        if let Some(frame) = output {
            outputs.push(ring(frame.size as usize, DEPTH)?);
        }
        outputs.push(ring(LogEvent::MAX_LEN, LOG_DEPTH)?);
        let edges: Vec<Vec<&RingBuffer>> = inputs.iter().map(|ring| vec![ring]).collect();
        let instance = Instance {
            id: ty.to_string(),
            def,
            adapter: None,
            seed: 0,
            deterministic: true,
        };
        let rings = InstanceRings {
            inputs: &edges,
            outputs: &outputs.iter().collect::<Vec<_>>(),
        };
        let step = self.create(ty, params, &instance, rings)?;
        // PANIC Safety: each ring was made above with one writer and one
        // reader, and the step took the other end.
        let mut views = outputs
            .iter()
            .map(|ring| ring.view(NoWake).expect("a free reader slot"));
        let output = output.is_some().then(|| views.next()).flatten();
        let log = Input::new(views.collect());
        let writers = inputs.iter();
        let writers = writers.map(|ring| ring.writer(NoWake).expect("a free writer"));
        Ok(Replay {
            step,
            inputs: writers.collect(),
            output,
            log,
            io: IoState::default(),
        })
    }

    /// Calls the function `name`, which returns nothing, and collects what it
    /// logged and sent, even if it stopped early. It can use `fuel`, whatever
    /// the limit of a step is.
    ///
    /// # Errors
    ///
    /// If the pack is not a module, or has no function `name` that takes `args`.
    pub fn call(
        &self,
        name: &str,
        args: &[Arg<'_>],
        now: Timestamp,
        fuel: u64,
    ) -> Result<Called, PackError> {
        let (module, memory) = match &self.code {
            Code::Module { module, memory, .. } => (module, *memory),
            #[cfg(feature = "host")]
            Code::Library(_) => {
                return Err(WasmError::MissingExport("a module's functions").into());
            }
        };
        let views = args.iter().map(|arg| arg.bytes.len());
        // Each view is aligned, which can take a block more.
        let ceiling = views.fold(memory, |sum, len| sum.saturating_add(len + 16));
        let mut guest = LangGuest::new(module, ceiling, fuel)?;
        let heap = guest.next;
        let mut values = Vec::with_capacity(args.len() * 2);
        for arg in args {
            let too_large = || WasmError::TooLarge(arg.bytes.len());
            let len = u32::try_from(arg.bytes.len()).map_err(|_| too_large())?;
            let count = u32::try_from(arg.count).map_err(|_| too_large())?;
            let at = guest.alloc(len)?;
            guest.write(at, arg.bytes)?;
            values.push(Val::I32(at.cast_signed()));
            values.push(Val::I32(count.cast_signed()));
        }
        let func = guest.instance.get_func(&guest.store, name);
        let func =
            func.ok_or_else(|| WasmError::Manifest(format!("the module has no `{name}`")))?;
        let mut called = Called {
            ended: call_any(&mut guest.store, func, &values, fuel).err(),
            ..Called::default()
        };
        if let Some(logs) = &self.logs {
            let sent = &mut called.sent;
            called.dropped = logs.take(&mut guest, heap, now, |one| sent.push(one))?;
        }
        Ok(called)
    }
}

impl Replay {
    /// Hands the system each sample there is, one for each input in order, and
    /// runs it once at `now`.
    ///
    /// # Errors
    ///
    /// If a sample is larger than its input's frame.
    pub fn step(
        &mut self,
        now: Timestamp,
        samples: &[Option<&[u8]>],
    ) -> Result<Stepped, WriteError> {
        for (input, sample) in self.inputs.iter_mut().zip(samples) {
            if let Some(sample) = sample {
                input.try_write(sample)?;
            }
        }
        self.step.execute(now, &mut StepCx::new(&mut self.io));
        let mut stepped = Stepped {
            ended: self.step.ended().cloned(),
            ..Stepped::default()
        };
        if let Some(output) = &mut self.output {
            stepped.output = output.try_read().ok().flatten().map(|frame| frame.to_vec());
        }
        stepped.lines.extend(self.log.drain().flatten());
        Ok(stepped)
    }
}
