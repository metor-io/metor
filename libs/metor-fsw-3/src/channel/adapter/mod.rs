//! The channel adapter, which puts a cyclic system behind a channel.
//!
//! The adapter wraps the system's step. Each cycle it applies the commands
//! sent to its channel, steps the system if it is running, and reports the
//! channel's status. Each message is written as it is raised.

use std::sync::Arc;

use metor_fsw_3_ring::{Config, NoWake, RingBuffer, View, Writer};
use metor_proto::types::Timestamp;
use metor_proto_wkt::{SequenceChannelState, SequenceCommand, SequenceCommandKind};

use crate::coordinator::{
    Adapter, ChannelConfig, EndReason, MakeCx, MakeError, MakeFn, Params, RunState, Step, StepCx,
    catch_execute,
};
use crate::def::{DefCx, Records};
use crate::io::IoState;
use crate::port::{Input, Output, ring_capacity};
use crate::record::Record;
use crate::system::{PortDef, SystemDef};
use crate::thread::Threads;

use super::apply::{Command, Phase, State, accepts, apply};
use super::{
    ABORT_PORT, AbortRequest, COMMANDS_PORT, ChannelMessage, ChannelStatus, MESSAGE_PORT,
    STATUS_PORT,
};
use crate::FrameStr;

/// The number of records the private abort ring holds.
const ABORT_DEPTH: usize = 4;

/// Appends the channel's ports to a system's definition.
///
/// # Errors
/// Returns the name of a system port that already uses one of the channel's
/// port names.
pub(crate) fn def(mut inner: SystemDef, cx: &DefCx<'_>) -> Result<SystemDef, String> {
    let reserved = [COMMANDS_PORT, STATUS_PORT, MESSAGE_PORT];
    let mut taken = inner.inputs.iter().chain(&inner.outputs);
    if let Some(port) = taken.find(|p| reserved.contains(&p.name.as_ref())) {
        return Err(port.name.to_string());
    }
    let [commands, status, message] = channel_ports(cx);
    inner.inputs.push(commands);
    inner.outputs.extend([status, message]);
    Ok(inner)
}

/// Returns the ports every channel adds.
///
/// These are the commands input, then the status and message outputs.
pub(crate) fn channel_ports(cx: &DefCx<'_>) -> [PortDef; 3] {
    [
        Input::<SequenceCommand>::def(cx, COMMANDS_PORT),
        Output::<ChannelStatus>::def(cx, STATUS_PORT),
        Output::<ChannelMessage>::def(cx, MESSAGE_PORT),
    ]
}

/// Builds a system with `make` and wraps it in `channel`.
///
/// `cx.def` must be the definition [`def`] returned, so the channel's ports
/// are the last input and the last two outputs.
pub(crate) fn make_channel(
    make: &Arc<MakeFn>,
    channel: &ChannelConfig,
    mut cx: MakeCx<'_>,
) -> Result<Box<dyn Step>, MakeError> {
    // PANIC Safety: `def` appended one input and two outputs.
    let commands = cx.inputs.pop().expect("the commands input");
    let message = cx.outputs.pop().expect("the channel_message output");
    let status = cx.outputs.pop().expect("the channel_status output");
    let mut def = cx.def.clone();
    def.inputs.pop();
    def.outputs.truncate(cx.outputs.len());
    let mut inputs: Vec<Vec<RingBuffer>> = cx
        .inputs
        .into_iter()
        .map(|rings| rings.into_iter().cloned().collect())
        .collect();
    let abort = private_abort(&def, &mut inputs);
    let input_gates = build_input_gates(&def, &mut inputs)?;
    let recipe = SystemRecipe {
        make: make.clone(),
        id: cx.id.to_string(),
        adapter: Adapter::Channel(channel.clone()),
        def,
        params: cx.params.0.clone(),
        inputs,
        outputs: cx.outputs.into_iter().cloned().collect(),
        seed: cx.seed,
        namespace: cx.namespace.map(str::to_string),
        records: cx.records.clone(),
    };
    let mut threads = if cx.threads.is_deterministic() {
        Threads::deterministic()
    } else {
        Threads::default()
    };
    let inner = recipe.make(&mut threads, cx.io)?;
    let mut core = Core {
        name: channel.name.to_string(),
        phase: ChannelPhase::Live {
            inner,
            run: channel.start,
        },
        reported_end_reason: None,
        loaded: None,
        recipe,
        threads,
        input_gates,
        abort,
        status: writer(status),
        message: writer(message),
        clock: RunClock::default(),
    };
    if core.is_live_startable() {
        core.attach_inputs();
    }
    Ok(Box::new(Channel {
        commands: command_input(commands),
        core,
    }))
}

/// Detachable bridge from a real upstream ring to the wrapped system's input
/// ring. Discards upstream records while stopped and detaches `view` once
/// ended/gone/quiescing so upstream producers are never wedged.
struct InputGate {
    upstream: RingBuffer,
    view: Option<View<NoWake>>,
    downstream: Writer<NoWake>,
}

impl InputGate {
    fn attach(&mut self) {
        if self.view.is_none() {
            // PANIC Safety: the build pass counted one reader slot per edge.
            self.view = Some(self.upstream.view(NoWake).expect("a counted reader slot"));
        }
    }

    fn detach(&mut self) {
        self.view = None;
    }

    fn drain(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        while let Ok(Some(record)) = view.try_read() {
            let _ = self.downstream.try_write(&record);
        }
    }

    fn discard(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        while let Ok(Some(_)) = view.try_read() {}
    }
}

/// Replaces each external upstream input ring with a private ring fed through
/// an [`InputGate`], skipping the private `abort` ring and `io_cq`.
fn build_input_gates(
    def: &SystemDef,
    inputs: &mut [Vec<RingBuffer>],
) -> Result<Vec<InputGate>, MakeError> {
    let io_cq = def.io.map(|io| io.cq);
    let mut gates = Vec::new();
    for (port_idx, rings) in inputs.iter_mut().enumerate() {
        let port = &def.inputs[port_idx];
        if port.name == ABORT_PORT
            || io_cq == Some(port_idx)
            || port.record == crate::io::Sqe::NAME
            || port.record == crate::io::Cqe::NAME
        {
            continue;
        }
        for ring in rings.iter_mut() {
            let upstream = ring.clone();
            let capacity = upstream.config().capacity;
            let downstream = RingBuffer::create_in_memory(Config {
                capacity,
                max_readers: 1,
            })
            .map_err(|_| MakeError::MirrorTooLarge { capacity })?;
            // PANIC Safety: fresh ring has no writer claimed.
            let writer = downstream.writer(NoWake).expect("a fresh ring");
            *ring = downstream;
            gates.push(InputGate {
                upstream,
                view: None,
                downstream: writer,
            });
        }
    }
    Ok(gates)
}

/// Rebinds the system's `abort` input to a private ring.
///
/// Returns the writer the adapter uses to send aborts, or `None` if the
/// system has no `abort` input.
fn private_abort(def: &SystemDef, inputs: &mut [Vec<RingBuffer>]) -> Option<Output<AbortRequest>> {
    let index = def.inputs.iter().position(|p| p.name == ABORT_PORT)?;
    let ring = abort_ring();
    inputs[index] = vec![ring.clone()];
    Some(writer::<AbortRequest>(&ring))
}

/// Creates a ring that only the adapter writes and only the system reads.
fn abort_ring() -> RingBuffer {
    RingBuffer::create_in_memory(Config {
        // PANIC Safety: a small message record at a small depth fits any host.
        capacity: ring_capacity(AbortRequest::MAX_LEN, ABORT_DEPTH).expect("a small ring"),
        max_readers: 1,
    })
    .expect("a valid ring config")
}

fn command_input(rings: Vec<&RingBuffer>) -> Input<SequenceCommand> {
    // PANIC Safety: the build pass counts one reader slot per edge.
    Input::new(
        rings
            .into_iter()
            .map(|ring| ring.view(NoWake).expect("a counted reader slot"))
            .collect(),
    )
}

fn writer<T: Record>(ring: &RingBuffer) -> Output<T> {
    // PANIC Safety: one ring is allocated per output.
    Output::new(ring.writer(NoWake).expect("one writer per output ring"))
}

/// Everything needed to build the system again over the same rings.
struct SystemRecipe {
    make: Arc<MakeFn>,
    id: String,
    adapter: Adapter,
    def: SystemDef,
    params: serde_json::Value,
    inputs: Vec<Vec<RingBuffer>>,
    outputs: Vec<RingBuffer>,
    seed: u64,
    namespace: Option<String>,
    records: Arc<Records>,
}

impl SystemRecipe {
    fn make(&self, threads: &mut Threads, io: &mut IoState) -> Result<Box<dyn Step>, MakeError> {
        (self.make)(MakeCx {
            id: &self.id,
            adapter: Some(&self.adapter),
            def: &self.def,
            params: Params(&self.params),
            inputs: self
                .inputs
                .iter()
                .map(|rings| rings.iter().collect())
                .collect(),
            outputs: self.outputs.iter().collect(),
            threads,
            io,
            seed: self.seed,
            namespace: self.namespace.as_deref(),
            records: &self.records,
        })
    }
}

/// The step for a system behind a channel.
///
/// It applies the commands sent to the channel, then steps the system if it
/// is running.
pub struct Channel {
    commands: Input<SequenceCommand>,
    core: Core,
}

impl core::fmt::Debug for Channel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Channel")
            .field("name", &self.core.name)
            .field("state", &self.core.channel_state())
            .finish()
    }
}

struct Core {
    name: String,
    phase: ChannelPhase,
    /// The end last reported as a message.
    reported_end_reason: Option<EndReason>,
    /// The last name a `Load` accepted. A reset loads it again.
    loaded: Option<String>,
    recipe: SystemRecipe,
    threads: Threads,
    input_gates: Vec<InputGate>,
    abort: Option<Output<AbortRequest>>,
    status: Output<ChannelStatus>,
    message: Output<ChannelMessage>,
    clock: RunClock,
}

/// The run and abort clocks a channel reports in its status.
///
/// Both count the cycles' time only while the system runs, so a stop pauses
/// them. The run clock holds at the run's length once it ends, and a reset or
/// load starts a fresh one. The abort clock starts at an accepted abort and
/// goes back to zero when the run ends.
#[derive(Default)]
struct RunClock {
    run: Stopwatch,
    abort: Option<Stopwatch>,
}

impl RunClock {
    fn start_abort(&mut self) {
        self.abort.get_or_insert_default();
    }

    /// Advances to `now` and returns `(elapsed, abort_elapsed)` in seconds.
    fn tick(&mut self, now: Timestamp, running: bool, ended: bool) -> (f64, f64) {
        if ended {
            self.abort = None;
        }
        let elapsed = self.run.advance(now, running);
        let abort = self.abort.as_mut().map_or(0.0, |w| w.advance(now, running));
        (elapsed, abort)
    }
}

/// Seconds counted across the stretches something ran.
#[derive(Default)]
struct Stopwatch {
    /// Seconds from the stretches before the current one.
    banked: f64,
    /// When the current stretch began.
    since: Option<Timestamp>,
}

impl Stopwatch {
    fn advance(&mut self, now: Timestamp, running: bool) -> f64 {
        let seconds = |from: Timestamp| now.0.saturating_sub(from.0).max(0) as f64 / 1e6;
        if running {
            self.since.get_or_insert(now);
        } else if let Some(since) = self.since.take() {
            self.banked += seconds(since);
        }
        self.banked + self.since.map_or(0.0, seconds)
    }
}

/// Where a channel's system is.
enum ChannelPhase {
    /// Made, and stepped while `run` is `Running` and it has not ended.
    Live { inner: Box<dyn Step>, run: RunState },
    /// Gone: its make or load failed, or it panicked.
    Gone(EndReason),
    /// Dropped, and made again once its ops in flight finish.
    Restarting,
    /// Loading `name` once its ops in flight finish.
    Loading { inner: Box<dyn Step>, name: String },
}

impl ChannelPhase {
    fn inner(&self) -> Option<&dyn Step> {
        match self {
            Self::Live { inner, .. } | Self::Loading { inner, .. } => Some(inner.as_ref()),
            Self::Gone(_) | Self::Restarting => None,
        }
    }
}

impl Step for Channel {
    fn execute(&mut self, now: Timestamp, cx: &mut StepCx<'_>) {
        let Self { commands, core } = self;
        for command in commands.drain() {
            match command {
                Ok(command) if command.channel == core.name => {
                    core.command(command.command, now, cx.io);
                }
                _ => {}
            }
        }
        core.step(now, cx);
    }
}

impl Core {
    fn command(&mut self, kind: SequenceCommandKind, now: Timestamp, io: &mut IoState) {
        let message = match apply(self.state(self.channel_state()), Command::of(&kind)) {
            Ok(()) => self.transition(kind, io),
            Err(refusal) => refused(refusal),
        };
        self.say(&message, now);
    }

    /// What `apply` checks, for a channel in `channel`.
    fn state(&self, channel: SequenceChannelState) -> State {
        State {
            phase: Phase::of(channel),
            abortable: self.abort.is_some(),
            loadable: self.phase.inner().is_some_and(|inner| inner.loads()),
        }
    }

    /// Returns the channel's state: its terminal state if ended, or whether it
    /// is running or stopped.
    fn channel_state(&self) -> SequenceChannelState {
        match (&self.phase, self.ended()) {
            (ChannelPhase::Restarting | ChannelPhase::Loading { .. }, _) => {
                SequenceChannelState::Quiescing
            }
            (_, Some(end)) => end_state(end),
            (
                ChannelPhase::Live {
                    run: RunState::Running,
                    ..
                },
                None,
            ) => SequenceChannelState::Running,
            _ => SequenceChannelState::Stopped,
        }
    }

    /// Starts a fresh run: its clocks start over, and its end, whatever it
    /// is, is reported even if it matches the last run's.
    fn fresh_run(&mut self) {
        self.clock = RunClock::default();
        self.reported_end_reason = None;
    }

    /// Applies an accepted command and returns its message.
    fn transition(&mut self, kind: SequenceCommandKind, io: &mut IoState) -> String {
        match kind {
            SequenceCommandKind::Start => {
                self.set_run(RunState::Running);
                "started".into()
            }
            SequenceCommandKind::Stop => {
                self.set_run(RunState::Stopped);
                "stopped".into()
            }
            SequenceCommandKind::Abort => self.abort(),
            SequenceCommandKind::Reset => self.reset(io),
            SequenceCommandKind::Load { name } => self.defer_load(name, io),
        }
    }

    fn set_run(&mut self, state: RunState) {
        if let ChannelPhase::Live { run, .. } = &mut self.phase {
            *run = state;
        }
    }

    fn abort(&mut self) -> String {
        let written = self
            .abort
            .as_mut()
            .is_some_and(|abort| abort.write(&AbortRequest {}).is_ok());
        if !written {
            return refused("the abort ring is full");
        }
        self.clock.start_abort();
        "abort requested".into()
    }

    /// Replaces `self.phase`, catching any panic when dropping the old phase.
    fn replace_phase(&mut self, next: ChannelPhase) {
        let old = core::mem::replace(&mut self.phase, next);
        let _ = crate::panic::catch(|| drop(old));
    }

    fn is_running(&self) -> bool {
        matches!(
            self.phase,
            ChannelPhase::Live {
                run: RunState::Running,
                ..
            }
        ) && self.ended().is_none()
    }

    fn is_live_startable(&self) -> bool {
        matches!(self.phase, ChannelPhase::Live { .. }) && self.ended().is_none()
    }

    fn attach_inputs(&mut self) {
        for gate in &mut self.input_gates {
            gate.attach();
        }
    }

    fn detach_inputs(&mut self) {
        for gate in &mut self.input_gates {
            gate.detach();
        }
    }

    fn drain_inputs(&mut self) {
        for gate in &mut self.input_gates {
            gate.drain();
        }
    }

    fn discard_inputs(&mut self) {
        for gate in &mut self.input_gates {
            gate.discard();
        }
    }

    /// Resets the system. An IO system is dropped now and made again once its
    /// ops in flight finish.
    fn reset(&mut self, io: &mut IoState) -> String {
        self.detach_inputs();
        if !self.has_io(io) {
            return self.restart_message(io);
        }
        self.replace_phase(ChannelPhase::Restarting);
        io.quiesce_system(&self.recipe.id);
        "quiescing".into()
    }

    fn restart_message(&mut self, io: &mut IoState) -> String {
        let phase = core::mem::replace(&mut self.phase, ChannelPhase::Restarting);
        let kept = match (phase, &self.loaded) {
            (ChannelPhase::Live { inner, .. }, Some(_)) => Some(inner),
            (other, _) => {
                let _ = crate::panic::catch(|| drop(other));
                None
            }
        };
        let mut inner = match kept {
            Some(inner) => inner,
            None => match self.remake(io) {
                Ok(inner) => inner,
                Err(reason) => return self.fail(reason),
            },
        };
        if let Some(name) = self.loaded.clone() {
            match crate::panic::catch(|| inner.load(&name, &mut StepCx::new(io))) {
                Some(Ok(())) => {
                    self.phase = ChannelPhase::Live {
                        inner,
                        run: RunState::Stopped,
                    };
                    self.fresh_run();
                    return format!("loaded {name}");
                }
                Some(Err(err)) => {
                    // Keep the live slot usable so an operator can load another candidate.
                    self.loaded = None;
                    self.phase = ChannelPhase::Live {
                        inner,
                        run: RunState::Stopped,
                    };
                    self.fresh_run();
                    return refused(err);
                }
                None => {
                    let _ = crate::panic::catch(|| drop(inner));
                    self.loaded = None;
                    return self.fail("the load panicked".into());
                }
            }
        }
        self.phase = ChannelPhase::Live {
            inner,
            run: RunState::Stopped,
        };
        self.fresh_run();
        "reset".into()
    }

    /// Loads `name`. On an IO system whose step holds an occupant, the load
    /// waits for its ops in flight. Any other step loads, or refuses, at once.
    fn defer_load(&mut self, name: String, io: &mut IoState) -> String {
        let occupied = self
            .phase
            .inner()
            .is_some_and(|inner| inner.occupant().is_some());
        let defer = occupied && self.has_io(io);
        // PANIC Safety: `apply` refuses a load unless the system is live: a
        // gone system is not loadable, and a quiescing one refuses it.
        let ChannelPhase::Live { inner, run } =
            core::mem::replace(&mut self.phase, ChannelPhase::Restarting)
        else {
            unreachable!("a load reaches only a live system")
        };
        if defer {
            let message = format!("loading {name}");
            self.phase = ChannelPhase::Loading { inner, name };
            io.quiesce_system(&self.recipe.id);
            return message;
        }
        self.load(inner, run, name, io)
    }

    /// Whether the system does IO.
    fn has_io(&self, io: &IoState) -> bool {
        io.index(&self.recipe.id).is_some()
    }

    /// Runs the deferred reset or load once the system is idle.
    fn settle(&mut self, now: Timestamp, io: &mut IoState) {
        let id = &self.recipe.id;
        if !io.is_system_idle(id) {
            return;
        }
        io.end_quiescing_system(id);
        let message = match core::mem::replace(&mut self.phase, ChannelPhase::Restarting) {
            ChannelPhase::Restarting => self.restart_message(io),
            ChannelPhase::Loading { inner, name } => self.load(inner, RunState::Stopped, name, io),
            phase => {
                self.phase = phase;
                return;
            }
        };
        self.say(&message, now);
    }

    /// Loads `name` into `inner`, which was in `run`. A refused load leaves
    /// `inner` as it was.
    fn load(
        &mut self,
        mut inner: Box<dyn Step>,
        run: RunState,
        name: String,
        io: &mut IoState,
    ) -> String {
        match crate::panic::catch(|| inner.load(&name, &mut StepCx::new(io))) {
            Some(Ok(())) => {
                self.phase = ChannelPhase::Live {
                    inner,
                    run: RunState::Stopped,
                };
                let message = format!("loaded {name}");
                self.loaded = Some(name);
                self.fresh_run();
                message
            }
            Some(Err(error)) => {
                self.phase = ChannelPhase::Live { inner, run };
                refused(error)
            }
            None => {
                crate::panic::catch(|| drop(inner));
                self.fail("the load panicked".into())
            }
        }
    }

    /// Builds the system again over the same rings. The old one must already
    /// be dropped.
    fn remake(&mut self, io: &mut IoState) -> Result<Box<dyn Step>, String> {
        let made = crate::panic::catch(|| self.recipe.make(&mut self.threads, io))
            .ok_or_else(|| "the system's constructor panicked".to_string())?;
        made.map_err(|e| e.to_string())
    }

    /// Ends the channel as failed and returns its message.
    ///
    /// The end is marked as already reported, so the next cycle does not
    /// report it again.
    fn fail(&mut self, reason: String) -> String {
        let end = EndReason::Failed(reason.into());
        let message = end_message(&end);
        self.reported_end_reason = Some(end.clone());
        self.phase = ChannelPhase::Gone(end);
        message
    }

    fn step(&mut self, now: Timestamp, cx: &mut StepCx<'_>) {
        if matches!(
            self.phase,
            ChannelPhase::Restarting | ChannelPhase::Loading { .. }
        ) {
            self.detach_inputs();
            self.settle(now, cx.io);
        } else if self.is_running() {
            self.attach_inputs();
            self.drain_inputs();
            if let ChannelPhase::Live {
                inner,
                run: RunState::Running,
            } = &mut self.phase
                && catch_execute(inner.as_mut(), now, cx)
            {
                let panicked = ChannelPhase::Gone(EndReason::Panicked);
                self.replace_phase(panicked);
            }
            if !self.is_live_startable() {
                self.detach_inputs();
            }
        } else if self.is_live_startable() {
            self.attach_inputs();
            self.discard_inputs();
        } else {
            self.detach_inputs();
        }
        self.report_end(now);
        self.write_status(now);
    }

    fn ended(&self) -> Option<&EndReason> {
        match &self.phase {
            ChannelPhase::Gone(end) => Some(end),
            phase => phase.inner().and_then(|inner| inner.ended()),
        }
    }

    /// Reports how the system ended, once per change.
    ///
    /// Raises a message the first cycle the end differs from the last one
    /// reported.
    fn report_end(&mut self, now: Timestamp) {
        if self.ended() == self.reported_end_reason.as_ref() {
            return;
        }
        let end = self.ended().cloned();
        if let Some(end) = &end {
            self.say_end(end, now);
        }
        self.reported_end_reason = end;
    }

    fn say_end(&mut self, end: &EndReason, now: Timestamp) {
        match end {
            EndReason::Completed => self.say("completed", now),
            EndReason::Aborted => self.say("aborted", now),
            EndReason::Failed(reason) => self.say_fmt(format_args!("failed: {reason}"), now),
            EndReason::Panicked => self.say("panicked", now),
            EndReason::Unloaded => self.say("unloaded", now),
        }
    }

    fn say_fmt(&mut self, args: core::fmt::Arguments<'_>, now: Timestamp) {
        let mut buf = StackMsg::new();
        let _ = core::fmt::Write::write_fmt(&mut buf, args);
        self.say(buf.as_str(), now);
    }

    /// Writes `text` as a message raised at `now`.
    ///
    /// Every message is its own record, even several in one cycle.
    fn say(&mut self, text: &str, now: Timestamp) {
        let message = ChannelMessage {
            timestamp: now,
            text: FrameStr::truncated(text),
        };
        let _ = self.message.write(&message);
    }

    fn write_status(&mut self, now: Timestamp) {
        let channel = self.channel_state();
        let state = self.state(channel);
        let (elapsed, abort_elapsed) = self.clock.tick(
            now,
            state.phase == Phase::Running,
            state.phase == Phase::Ended,
        );
        let occupant = self.phase.inner().and_then(|inner| inner.occupant());
        let status = ChannelStatus {
            timestamp: now,
            state: channel.code(),
            loaded: occupant.map_or(u32::MAX, |o| o.index),
            artifact: occupant.map(|o| o.artifact).unwrap_or_default(),
            hash: occupant.map(|o| o.hash).unwrap_or_default(),
            elapsed,
            abort_elapsed,
            accepts: accepts(state).0,
            _pad: 0,
        };
        let _ = self.status.write(&status);
    }
}

/// Fixed-capacity UTF-8 formatter for [`ChannelMessage`] text without heap allocation.
struct StackMsg {
    buf: [u8; 128],
    len: usize,
}

impl StackMsg {
    const fn new() -> Self {
        Self {
            buf: [0; 128],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        // PANIC Safety: `write_str` only appends valid UTF-8 on char boundaries.
        core::str::from_utf8(&self.buf[..self.len]).expect("valid utf-8")
    }
}

impl core::fmt::Write for StackMsg {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = self.buf.len() - self.len;
        if room == 0 {
            return Ok(());
        }
        let mut take = s.len().min(room);
        while !s.is_char_boundary(take) {
            take -= 1;
        }
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

/// The message for a refused command.
fn refused(reason: impl core::fmt::Display) -> String {
    format!("refused: {reason}")
}

/// The state of a channel whose system ended with `end`.
fn end_state(end: &EndReason) -> SequenceChannelState {
    match end {
        EndReason::Completed => SequenceChannelState::Completed,
        EndReason::Aborted => SequenceChannelState::Aborted,
        EndReason::Failed(_) => SequenceChannelState::Failed,
        EndReason::Panicked => SequenceChannelState::Panicked,
        EndReason::Unloaded => SequenceChannelState::Unloaded,
    }
}

/// The message for how a system ended.
fn end_message(end: &EndReason) -> String {
    match end {
        EndReason::Completed => "completed".into(),
        EndReason::Aborted => "aborted".into(),
        EndReason::Failed(reason) => format!("failed: {reason}"),
        EndReason::Panicked => "panicked".into(),
        EndReason::Unloaded => "unloaded".into(),
    }
}

#[cfg(test)]
mod tests;
