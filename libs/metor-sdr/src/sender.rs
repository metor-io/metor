//! Sends blocks of samples to a radio when it is safe to do so.

use std::fmt;
use std::num::NonZeroU64;

use crate::ahead::Mark;
use crate::power::PowerPlan;
use crate::radio::{RadioError, RadioEvent, Transmitter};
use crate::timebase::{ClockReading, ClockStep, HostTime, RadioTime, SteadyTime, Timebase, WallTime};
use crate::{BLOCK_NANOS, BLOCK_SAMPLES, Iq16};

/// How long (ns) an operator arming heartbeat remains valid.
const ARMED_LEASE_NANOS: i64 = 100_000_000;
/// Minimum interval (ns) between successive radio start attempts.
const RESTART_BACKOFF_NANOS: i64 = 1_000_000_000;

/// Non-zero identifier for a radio transmit stream, counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId(NonZeroU64);

impl RunId {
    /// Creates a [`RunId`] from a non-zero integer, returning `None` for `0`.
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    /// Returns the underlying non-zero stream identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }

    /// Returns the next sequential [`RunId`], saturating at `u64::MAX`.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl From<RunId> for u64 {
    fn from(id: RunId) -> Self {
        id.get()
    }
}

impl TryFrom<u64> for RunId {
    type Error = ();

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value).ok_or(())
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identifies one operator arming session (typically wall-clock microseconds when armed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Session(i64);

impl Session {
    /// Creates a session identifier from a raw integer value.
    #[must_use]
    pub const fn new(id: i64) -> Self {
        Self(id)
    }

    /// Returns the underlying integer identifier.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Control and telemetry events delivered to a [`Sender`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SenderInput {
    /// The operator wants RF active for `session`, observed at host time `at`.
    Armed(Session, HostTime),
    /// A fresh bracketed radio clock reading.
    Clock(ClockReading),
    /// An asynchronous transmit event from the radio monitor.
    Event(RadioEvent),
    /// The radio monitor reported a driver error.
    MonitorFailed(RadioError),
}

/// Why RF was faulted off. A fault latches until the operator starts a new [`Session`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum Fault {
    #[error("the radio ran out of samples")]
    Underrun,
    #[error("samples reached the radio late")]
    Late,
    #[error("no block was ready when one had to be sent")]
    Starved,
    #[error("a block was not the one due")]
    OutOfStep,
    #[error("a block was louder than the power plan allows")]
    Loud,
    #[error(transparent)]
    Radio(#[from] RadioError),
    #[error(transparent)]
    Clock(#[from] ClockStep),
}

/// Why RF output is currently muted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum MuteReason {
    #[error("not armed")]
    NotArmed,
    #[error("the radio's clock has not been read")]
    NoClock,
    #[error("the radio is not streaming")]
    NoStream,
    #[error("the signal is not valid")]
    Invalid,
    #[error(transparent)]
    Fault(#[from] Fault),
}

/// Whether RF output is currently active or muted for a specific [`MuteReason`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RfState {
    /// RF output is active at the planned gain.
    Active,
    /// RF output is muted for the given reason.
    Muted(MuteReason),
}

impl RfState {
    /// Returns `true` if RF output is active.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    /// Returns the [`MuteReason`] if RF is muted, or `None` if active.
    #[must_use]
    pub const fn mute_reason(self) -> Option<MuteReason> {
        match self {
            Self::Active => None,
            Self::Muted(reason) => Some(reason),
        }
    }
}

/// Outcome of [`Sender::send`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SendOutcome {
    /// The radio stream remains active after this step.
    Streaming,
    /// The radio is not streaming (stopped or failed to start).
    NotStreaming,
}

impl SendOutcome {
    /// Returns `true` if the radio is still streaming.
    #[must_use]
    pub const fn is_streaming(self) -> bool {
        matches!(self, Self::Streaming)
    }
}

/// The block a [`Sender`] expects next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NextBlock {
    /// Active stream run identifier.
    pub run: RunId,
    /// Sample index within `run` of this block's first sample.
    pub first_sample: u64,
    /// Wall-clock departure time of `first_sample`, once the radio clock is linked.
    pub leaves_at: Option<WallTime>,
}

impl NextBlock {
    /// Converts this due block into a [`Mark`] if its departure wall time is known.
    #[must_use]
    pub const fn to_mark(self) -> Option<Mark> {
        match self.leaves_at {
            Some(leaves_at) => Some(Mark {
                run: self.run,
                sample: self.first_sample,
                leaves_at,
            }),
            None => None,
        }
    }
}

/// A borrowed millisecond of complex baseband samples ready to transmit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block<'a> {
    /// Stream run identifier this block was generated for.
    pub run: RunId,
    /// Sample index within `run` of this block's first sample.
    pub first_sample: u64,
    /// Whether the signal generator considers this block valid to radiate.
    pub valid: bool,
    /// Exactly [`BLOCK_SAMPLES`] complex samples.
    pub samples: &'a [Iq16],
}

/// Snapshot of a [`Sender`]'s RF safety state and counters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SenderStatus {
    /// Whether RF is active or why it is muted.
    pub rf: RfState,
    /// Active radio TX gain in dB (`0.0` when muted).
    pub gain_db: f64,
    /// Cumulative radio TX underrun count.
    pub underruns: u64,
    /// Cumulative missing blocks while armed.
    pub starved: u64,
    /// Cumulative 1 ms blocks transmitted.
    pub blocks_sent: u64,
}

/// Tracks operator arming leases and latched faults.
#[derive(Debug, Default)]
struct Arming {
    /// Most recent arming session and the steady time it was last refreshed.
    session: Option<(Session, SteadyTime)>,
    /// Most recent latched fault and the session active when it tripped.
    fault: Option<(Fault, Option<Session>)>,
}

impl Arming {
    fn refresh(&mut self, session: Session, at: HostTime) {
        self.session = Some((session, at.steady));
    }

    fn trip(&mut self, fault: Fault) {
        self.fault = Some((fault, self.session.map(|(session, _)| session)));
    }

    fn state(&self, now: HostTime) -> RfState {
        let session = self.session.map(|(session, _)| session);
        if let Some((fault, ended)) = self.fault
            && ended == session
        {
            return RfState::Muted(fault.into());
        }
        match self.session {
            Some((_, heard))
                if now.steady.signed_duration_since(heard) <= ARMED_LEASE_NANOS =>
            {
                RfState::Active
            }
            _ => RfState::Muted(MuteReason::NotArmed),
        }
    }
}

/// The radio's active transmit stream.
#[derive(Clone, Copy, Debug)]
struct ActiveRun {
    id: RunId,
    /// Hardware clock timestamp when sample 0 leaves the antenna.
    start: RadioTime,
    /// Number of 1 ms blocks already submitted in this run.
    blocks: u64,
}

impl ActiveRun {
    const fn first_sample(&self) -> u64 {
        self.blocks * BLOCK_SAMPLES as u64
    }

    /// Hardware clock timestamp when the next block's first sample leaves the antenna.
    fn leaves_at(&self) -> RadioTime {
        let delta = i128::from(self.blocks).saturating_mul(i128::from(BLOCK_NANOS));
        let nanos = i128::from(self.start.as_nanos())
            .saturating_add(delta)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        RadioTime::from_nanos(nanos)
    }
}

/// Manages a [`Transmitter`] with deterministic RF power-capping, arming, and fault latching.
pub struct Sender<T: Transmitter> {
    radio: T,
    /// Planned TX gain (dB) while RF is active.
    gain_db: f64,
    /// Maximum permitted block mean power (dBFS).
    max_block_power_dbfs: f64,
    /// Whether the radio's gain is currently raised. Initialized to `true` so the
    /// very first mute transition always issues an explicit `set_gain(0.0)` call.
    loud: bool,
    run: Option<ActiveRun>,
    last_run_id: Option<RunId>,
    /// Monotonic time of the most recent stream start attempt.
    started_at: Option<SteadyTime>,
    timebase: Option<Timebase>,
    arming: Arming,
    /// Whether the last verified block was valid.
    valid: bool,
    zeros: Vec<Iq16>,
    underruns: u64,
    starved: u64,
    blocks_sent: u64,
}

impl<T: Transmitter> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender")
            .field("gain_db", &self.gain_db)
            .field("max_block_power_dbfs", &self.max_block_power_dbfs)
            .field("loud", &self.loud)
            .field("run", &self.run)
            .field("underruns", &self.underruns)
            .field("starved", &self.starved)
            .field("blocks_sent", &self.blocks_sent)
            .finish_non_exhaustive()
    }
}

impl<T: Transmitter> Sender<T> {
    /// Creates a new [`Sender`] enforcing the validated `plan` on `radio`.
    #[must_use]
    pub fn new(radio: T, plan: PowerPlan) -> Self {
        Self {
            radio,
            gain_db: plan.gain().as_f64(),
            max_block_power_dbfs: plan.max_block_power().as_f64(),
            // Start `true` so startup muting explicitly drives `set_gain(0.0)`.
            loud: true,
            run: None,
            last_run_id: None,
            started_at: None,
            timebase: None,
            arming: Arming::default(),
            valid: false,
            zeros: vec![Iq16::ZERO; BLOCK_SAMPLES],
            underruns: 0,
            starved: 0,
            blocks_sent: 0,
        }
    }

    /// Applies a control or telemetry [`SenderInput`].
    pub fn apply(&mut self, input: SenderInput) {
        match input {
            SenderInput::Armed(session, at) => self.arming.refresh(session, at),
            SenderInput::Clock(reading) => self.record_clock(reading),
            SenderInput::Event(RadioEvent::Underrun) => {
                self.underruns += 1;
                self.stop_stream(Fault::Underrun);
            }
            SenderInput::Event(RadioEvent::Late) => self.stop_stream(Fault::Late),
            SenderInput::MonitorFailed(error) => self.stop_stream(error.into()),
        }
    }

    /// Returns the block due next, starting the radio stream if needed.
    ///
    /// Returns `None` if the radio is not currently streaming.
    #[must_use]
    pub fn next_block(&mut self, now: HostTime) -> Option<NextBlock> {
        self.ensure_started(now);
        if !self.rf_state(now).is_active() {
            self.set_loud(false);
        }
        let run = self.run?;
        let leaves_at = self
            .timebase
            .as_ref()
            .map(|tb| tb.to_wall_time(run.leaves_at()));
        Some(NextBlock {
            run: run.id,
            first_sample: run.first_sample(),
            leaves_at,
        })
    }

    /// Transmits `block`, or zeros whenever RF is muted or a safety check fails.
    ///
    /// A missing, out-of-step, or overly loud block latches a [`Fault`] and mutes RF.
    pub fn send(&mut self, now: HostTime, block: Option<Block<'_>>) -> SendOutcome {
        let checked = self.run.map(|run| self.verify(run, block));
        match checked {
            Some(Ok(block)) => self.valid = block.valid,
            Some(Err(fault)) => self.trip(now, fault),
            None => {}
        }
        let active = self.rf_state(now).is_active();
        self.set_loud(active);
        let Some(run) = self.run else {
            return SendOutcome::NotStreaming;
        };
        let samples = match checked {
            Some(Ok(block)) if active && self.loud => block.samples,
            _ => &self.zeros,
        };
        match self.radio.send(samples) {
            Ok(()) => {
                self.blocks_sent += 1;
                self.run = Some(ActiveRun {
                    blocks: run.blocks + 1,
                    ..run
                });
            }
            Err(error) => self.stop_stream(error.into()),
        }
        if self.run.is_some() {
            SendOutcome::Streaming
        } else {
            SendOutcome::NotStreaming
        }
    }

    /// Returns a snapshot of the current RF safety state and counters at `now`.
    #[must_use]
    pub fn status(&self, now: HostTime) -> SenderStatus {
        SenderStatus {
            rf: self.rf_state(now),
            gain_db: if self.loud { self.gain_db } else { 0.0 },
            underruns: self.underruns,
            starved: self.starved,
            blocks_sent: self.blocks_sent,
        }
    }

    fn rf_state(&self, now: HostTime) -> RfState {
        if let RfState::Muted(reason) = self.arming.state(now) {
            return RfState::Muted(reason);
        }
        if self.run.is_none() {
            return RfState::Muted(MuteReason::NoStream);
        }
        if self.timebase.is_none() {
            return RfState::Muted(MuteReason::NoClock);
        }
        if !self.valid {
            return RfState::Muted(MuteReason::Invalid);
        }
        RfState::Active
    }

    /// Verifies that `block` matches the due run/sample index and stays within the power cap.
    fn verify<'a>(&self, run: ActiveRun, block: Option<Block<'a>>) -> Result<Block<'a>, Fault> {
        let block = block.ok_or(Fault::Starved)?;
        let due = block.run == run.id
            && block.first_sample == run.first_sample()
            && block.samples.len() == BLOCK_SAMPLES;
        if !due {
            return Err(Fault::OutOfStep);
        }
        let level = Iq16::mean_power_dbfs(block.samples);
        if level.is_nan() || level > self.max_block_power_dbfs {
            return Err(Fault::Loud);
        }
        Ok(block)
    }

    /// Mutes RF while keeping the stream alive. Missing blocks only count while armed.
    fn trip(&mut self, now: HostTime, fault: Fault) {
        if fault == Fault::Starved {
            if !self.arming.state(now).is_active() {
                return;
            }
            self.starved += 1;
        }
        self.arming.trip(fault);
    }

    /// Mutes RF and terminates the current stream so it does not run dry into the next run.
    fn stop_stream(&mut self, fault: Fault) {
        self.arming.trip(fault);
        if self.run.take().is_some() {
            // If stopping fails now, the next `start` resets the stream anyway.
            let _ = self.radio.stop();
        }
    }

    /// Starts the radio stream unless it is already streaming or recently failed to start.
    fn ensure_started(&mut self, now: HostTime) {
        let recent = |at: SteadyTime| now.steady.signed_duration_since(at) < RESTART_BACKOFF_NANOS;
        if self.run.is_some() || self.started_at.is_some_and(recent) {
            return;
        }
        self.started_at = Some(now.steady);
        self.set_loud(false);
        if self.loud {
            return;
        }
        match self.radio.start() {
            Ok(start) => {
                let next_id = self
                    .last_run_id
                    .map_or_else(|| RunId::new(1).expect("1 is non-zero"), RunId::next);
                self.last_run_id = Some(next_id);
                self.run = Some(ActiveRun {
                    id: next_id,
                    start,
                    blocks: 0,
                });
            }
            Err(error) => self.stop_stream(error.into()),
        }
    }

    fn set_loud(&mut self, loud: bool) {
        if loud == self.loud {
            return;
        }
        match self.radio.set_gain(if loud { self.gain_db } else { 0.0 }) {
            Ok(()) => self.loud = loud,
            Err(error) => self.stop_stream(error.into()),
        }
    }

    fn record_clock(&mut self, reading: ClockReading) {
        match &mut self.timebase {
            None => self.timebase = Some(Timebase::new(reading)),
            Some(timebase) => {
                if let Err(step) = timebase.record(reading) {
                    self.arming.trip(step.into());
                }
            }
        }
    }
}

impl<T: Transmitter> Drop for Sender<T> {
    fn drop(&mut self) {
        let _ = self.radio.set_gain(0.0);
    }
}

#[cfg(test)]
mod tests;
