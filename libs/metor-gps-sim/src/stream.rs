//! Sends the engine's signal to a radio, when it is safe to.

use crate::engine::{SAMPLE_RATE, STEP_SAMPLES};
use crate::radio::{RadioError, RadioEvent, Transmitter};
use crate::timebase::{ClockStep, HostTime, RadioTime, Reading, Timebase};
use crate::{Engine, EngineError, Faults, Iq16, Motion, Prn, SatelliteView, VehicleState};

/// How long (ns) the operator's word holds.
const ARMED_FOR: i64 = 100_000_000;
/// How old (ns) the vehicle's state may be.
const STATE_AGE: i64 = 50_000_000;
/// The least time (ns) between starts of the radio.
const RESTART_GAP: i64 = 1_000_000_000;
const STEP_NANOS: i64 = STEP_SAMPLES as i64 * 1_000_000_000 / SAMPLE_RATE as i64;

/// One time the operator armed the RF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session(pub i64);

/// What a stream is told.
#[derive(Clone, Copy, Debug)]
pub enum Input {
    Motion(Motion),
    /// The operator still wants the RF on, as of this time.
    Armed(Session, HostTime),
    Clock(Reading),
    Event(RadioEvent),
    MonitorFailed(RadioError),
}

/// Why the RF was cut off. It stays off until the operator arms again.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum Fault {
    #[error("the radio ran out of samples")]
    Underrun,
    #[error("samples reached the radio late")]
    Late,
    #[error(transparent)]
    Radio(#[from] RadioError),
    #[error(transparent)]
    Clock(#[from] ClockStep),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// Why the RF is off.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum Muted {
    #[error("not armed")]
    NotArmed,
    #[error("no recent vehicle state")]
    NoState,
    #[error("the radio's clock has not been read")]
    NoClock,
    #[error("the radio is not streaming")]
    NoStream,
    #[error(transparent)]
    Fault(#[from] Fault),
}

#[derive(Clone, Copy, Debug)]
pub struct Status {
    /// Whether the RF is on, or why not.
    pub rf: Result<(), Muted>,
    /// The radio's gain (dB).
    pub gain: f64,
    pub underruns: u64,
    /// Milliseconds of signal sent.
    pub sent: i64,
    /// By PRN.
    pub sky: [Option<SatelliteView>; Prn::COUNT],
}

/// The operator's word, and what overrides it.
#[derive(Debug, Default)]
struct Arming {
    /// The last session, and the steady time it was last heard from.
    session: Option<(Session, i64)>,
    /// The last fault, and the session it ended.
    fault: Option<(Fault, Option<Session>)>,
}

impl Arming {
    fn hear(&mut self, session: Session, at: HostTime) {
        self.session = Some((session, at.steady));
    }

    fn trip(&mut self, fault: Fault) {
        self.fault = Some((fault, self.session.map(|(session, _)| session)));
    }

    fn check(&self, now: HostTime) -> Result<(), Muted> {
        let session = self.session.map(|(session, _)| session);
        if let Some((fault, ended)) = self.fault
            && ended == session
        {
            return Err(fault.into());
        }
        match self.session {
            Some((_, heard)) if now.steady - heard <= ARMED_FOR => Ok(()),
            _ => Err(Muted::NotArmed),
        }
    }
}

/// When the radio's current stream began, and how far into it we are.
#[derive(Clone, Copy, Debug)]
struct Run {
    start: RadioTime,
    steps: i64,
}

impl Run {
    /// When the next step's last sample leaves.
    fn end(&self) -> RadioTime {
        RadioTime(self.start.0 + (self.steps + 1) * STEP_NANOS)
    }
}

/// A signal on its way to a radio.
pub struct Stream<T: Transmitter> {
    radio: T,
    engine: Engine,
    /// The gain (dB) while the RF is on.
    gain: f64,
    /// The radio's gain is up.
    loud: bool,
    run: Option<Run>,
    /// When the radio was last started, on the steady clock.
    started: Option<i64>,
    timebase: Option<Timebase>,
    motion: Motion,
    arming: Arming,
    faults: Faults,
    iq: Vec<Iq16>,
    underruns: u64,
    sent: i64,
}

impl<T: Transmitter> Stream<T> {
    /// `gain` (dB) is what the radio has while the RF is on.
    pub fn new(radio: T, engine: Engine, gain: f64, motion: Motion) -> Self {
        Self {
            radio,
            engine,
            gain,
            loud: true,
            run: None,
            started: None,
            timebase: None,
            motion,
            arming: Arming::default(),
            faults: Faults::default(),
            iq: vec![Iq16::default(); STEP_SAMPLES],
            underruns: 0,
            sent: 0,
        }
    }

    pub fn apply(&mut self, input: Input) {
        match input {
            Input::Motion(motion) if motion.is_finite() => self.motion = motion,
            Input::Motion(_) => {}
            Input::Armed(session, at) => self.arming.hear(session, at),
            Input::Clock(reading) => self.read_clock(reading),
            Input::Event(RadioEvent::Underrun) => {
                self.underruns += 1;
                self.stop(Fault::Underrun);
            }
            Input::Event(RadioEvent::Late) => self.stop(Fault::Late),
            Input::MonitorFailed(error) => self.stop(error.into()),
        }
    }

    /// Sends the next millisecond, muted unless it is safe. Returns false if
    /// the radio is not streaming.
    pub fn step(&mut self, now: HostTime) -> bool {
        self.start(now);
        let on = self.check(now).is_ok();
        self.set_loud(on);
        self.faults.mute = !(on && self.loud);
        let Some(run) = self.run else {
            return false;
        };
        let end = self.vehicle(now, run);
        match self.send(&end) {
            Ok(()) => {
                self.sent += 1;
                self.run = Some(Run {
                    steps: run.steps + 1,
                    ..run
                });
            }
            Err(fault) => self.stop(fault),
        }
        self.run.is_some()
    }

    pub fn status(&self, now: HostTime) -> Status {
        let mut sky = [None; Prn::COUNT];
        for view in self.engine.sky() {
            sky[view.prn.index()] = Some(view);
        }
        Status {
            rf: self.check(now),
            gain: if self.loud { self.gain } else { 0.0 },
            underruns: self.underruns,
            sent: self.sent,
            sky,
        }
    }

    /// Whether the RF may be on, or why not.
    fn check(&self, now: HostTime) -> Result<(), Muted> {
        self.arming.check(now)?;
        if self.run.is_none() {
            return Err(Muted::NoStream);
        }
        if self.timebase.is_none() {
            return Err(Muted::NoClock);
        }
        if !self.motion_is_fresh(now) {
            return Err(Muted::NoState);
        }
        Ok(())
    }

    fn motion_is_fresh(&self, now: HostTime) -> bool {
        (now.wall.0 - self.motion.time.0).abs() <= STATE_AGE
    }

    /// Mutes, and has the radio start over.
    fn stop(&mut self, fault: Fault) {
        self.arming.trip(fault);
        self.run = None;
    }

    /// Starts the radio, unless it is streaming or just tried.
    fn start(&mut self, now: HostTime) {
        let recent = |at: i64| now.steady - at < RESTART_GAP;
        if self.run.is_some() || self.started.is_some_and(recent) {
            return;
        }
        self.started = Some(now.steady);
        self.set_loud(false);
        if self.loud {
            return;
        }
        match self.radio.start() {
            Ok(start) => self.run = Some(Run { start, steps: 0 }),
            Err(error) => self.stop(error.into()),
        }
    }

    fn set_loud(&mut self, loud: bool) {
        if loud == self.loud {
            return;
        }
        match self.radio.set_gain(if loud { self.gain } else { 0.0 }) {
            Ok(()) => self.loud = loud,
            Err(error) => self.stop(error.into()),
        }
    }

    fn read_clock(&mut self, reading: Reading) {
        match &mut self.timebase {
            None => self.timebase = Some(Timebase::new(reading)),
            Some(timebase) => {
                if let Err(step) = timebase.add(reading) {
                    self.arming.trip(step.into());
                }
            }
        }
    }

    /// The vehicle when the next step's last sample leaves.
    fn vehicle(&self, now: HostTime, run: Run) -> VehicleState {
        if !self.motion_is_fresh(now) {
            return self.motion.state;
        }
        let leaves = self.timebase.as_ref().map(|t| t.wall(run.end()));
        self.motion.at(leaves.unwrap_or(now.wall))
    }

    fn send(&mut self, end: &VehicleState) -> Result<(), Fault> {
        self.engine.step(end, &self.faults, &mut self.iq)?;
        Ok(self.radio.send(&self.iq)?)
    }
}

impl<T: Transmitter> Drop for Stream<T> {
    fn drop(&mut self) {
        let _ = self.radio.set_gain(0.0);
    }
}

#[cfg(test)]
pub(crate) mod tests;
