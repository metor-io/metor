//! Sends blocks of samples to a radio, when it is safe to.

use crate::power::{PowerError, PowerPlan, dbfs};
use crate::radio::{RadioError, RadioEvent, Transmitter};
use crate::timebase::{ClockStep, HostTime, RadioTime, Reading, Timebase, WallTime};
use crate::{BLOCK_NANOS, BLOCK_SAMPLES, Iq16};

/// How long (ns) the operator's word holds.
const ARMED_FOR: i64 = 100_000_000;
/// The least time (ns) between starts of the radio.
const RESTART_GAP: i64 = 1_000_000_000;

/// One time the operator armed the RF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session(pub i64);

/// What a sender is told.
#[derive(Clone, Copy, Debug)]
pub enum Input {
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

/// Why the RF is off.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum Muted {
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

/// The block a sender wants next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Next {
    /// The radio's stream, counted from 1.
    pub run: u64,
    /// The number in the run of the block's first sample.
    pub first: u64,
    /// When the first sample leaves, if the radio's clock has been read.
    pub leaves: Option<WallTime>,
}

/// A millisecond of samples.
#[derive(Clone, Copy, Debug)]
pub struct Block<'a> {
    pub run: u64,
    pub first: u64,
    /// Whether its maker would have it sent.
    pub valid: bool,
    pub samples: &'a [Iq16],
}

#[derive(Clone, Copy, Debug)]
pub struct Status {
    /// Whether the RF is on, or why not.
    pub rf: Result<(), Muted>,
    /// The radio's gain (dB).
    pub gain: f64,
    pub underruns: u64,
    /// Blocks that were not ready in time while armed.
    pub starved: u64,
    /// Milliseconds of signal sent.
    pub sent: i64,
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

/// The radio's current stream.
#[derive(Clone, Copy, Debug)]
struct Run {
    id: u64,
    /// When its first sample leaves.
    start: RadioTime,
    blocks: u64,
}

impl Run {
    fn first(&self) -> u64 {
        self.blocks * BLOCK_SAMPLES as u64
    }

    /// When the next block's first sample leaves.
    fn leaves(&self) -> RadioTime {
        RadioTime(self.start.0 + self.blocks as i64 * BLOCK_NANOS)
    }
}

/// A radio, and what keeps it safe.
pub struct Sender<T: Transmitter> {
    radio: T,
    /// The gain (dB) while the RF is on.
    gain: f64,
    /// The most a block's mean power may be (dBFS).
    loudest: f64,
    /// The radio's gain is up.
    loud: bool,
    run: Option<Run>,
    runs: u64,
    /// When the radio was last started, on the steady clock.
    started: Option<i64>,
    timebase: Option<Timebase>,
    arming: Arming,
    /// The last block was valid.
    valid: bool,
    zeros: Vec<Iq16>,
    underruns: u64,
    starved: u64,
    sent: i64,
}

impl<T: Transmitter> Sender<T> {
    /// Sends to `radio` as `plan` says, if it is a safe plan.
    pub fn new(radio: T, plan: &PowerPlan) -> Result<Self, PowerError> {
        Ok(Self {
            radio,
            gain: plan.gain()?,
            loudest: plan.loudest(),
            loud: true,
            run: None,
            runs: 0,
            started: None,
            timebase: None,
            arming: Arming::default(),
            valid: false,
            zeros: vec![Iq16::default(); BLOCK_SAMPLES],
            underruns: 0,
            starved: 0,
            sent: 0,
        })
    }

    pub fn apply(&mut self, input: Input) {
        match input {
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

    /// The block due next, starting the radio if it must. None if the radio
    /// is not streaming.
    pub fn next(&mut self, now: HostTime) -> Option<Next> {
        self.start(now);
        if self.check(now).is_err() {
            self.set_loud(false);
        }
        let run = self.run?;
        let leaves = self.timebase.as_ref().map(|t| t.wall(run.leaves()));
        Some(Next {
            run: run.id,
            first: run.first(),
            leaves,
        })
    }

    /// Sends `block`, or zeros unless it is safe to. A missing, unexpected,
    /// or loud block is a fault. Returns false if the radio is not streaming.
    pub fn send(&mut self, now: HostTime, block: Option<Block<'_>>) -> bool {
        let checked = self.run.map(|run| self.verify(run, block));
        match checked {
            Some(Ok(block)) => self.valid = block.valid,
            Some(Err(fault)) => self.trip(now, fault),
            None => {}
        }
        let on = self.check(now).is_ok();
        self.set_loud(on);
        let Some(run) = self.run else {
            return false;
        };
        let samples = match checked {
            Some(Ok(block)) if on && self.loud => block.samples,
            _ => &self.zeros,
        };
        match self.radio.send(samples) {
            Ok(()) => {
                self.sent += 1;
                self.run = Some(Run {
                    blocks: run.blocks + 1,
                    ..run
                });
            }
            Err(error) => self.stop(error.into()),
        }
        self.run.is_some()
    }

    pub fn status(&self, now: HostTime) -> Status {
        Status {
            rf: self.check(now),
            gain: if self.loud { self.gain } else { 0.0 },
            underruns: self.underruns,
            starved: self.starved,
            sent: self.sent,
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
        if !self.valid {
            return Err(Muted::Invalid);
        }
        Ok(())
    }

    /// The block, if it is the one due and within the power plan.
    fn verify<'a>(&self, run: Run, block: Option<Block<'a>>) -> Result<Block<'a>, Fault> {
        let block = block.ok_or(Fault::Starved)?;
        let due = block.run == run.id
            && block.first == run.first()
            && block.samples.len() == BLOCK_SAMPLES;
        if !due {
            return Err(Fault::OutOfStep);
        }
        let level = dbfs(block.samples);
        if level.is_nan() || level > self.loudest {
            return Err(Fault::Loud);
        }
        Ok(block)
    }

    /// Mutes, and keeps the stream going. A missing block counts only while
    /// armed, as until then its maker may not have begun.
    fn trip(&mut self, now: HostTime, fault: Fault) {
        if fault == Fault::Starved {
            if self.arming.check(now).is_err() {
                return;
            }
            self.starved += 1;
        }
        self.arming.trip(fault);
    }

    /// Mutes, and has the radio start over. The stream is ended at once, as
    /// one left to run dry would underrun, and fault the next.
    fn stop(&mut self, fault: Fault) {
        self.arming.trip(fault);
        if self.run.take().is_some() {
            // If it cannot be ended now, the next start ends it.
            let _ = self.radio.stop();
        }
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
            Ok(start) => {
                self.runs += 1;
                self.run = Some(Run {
                    id: self.runs,
                    start,
                    blocks: 0,
                });
            }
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
}

impl<T: Transmitter> Drop for Sender<T> {
    fn drop(&mut self) {
        let _ = self.radio.set_gain(0.0);
    }
}

#[cfg(test)]
mod tests;
