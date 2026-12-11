//! A signal and its radio on one thread.

use metor_sdr::power::{PowerError, PowerPlan};
use metor_sdr::radio::{RadioError, RadioEvent, Transmitter};
use metor_sdr::sender::{self, Sender};
use metor_sdr::timebase::{HostTime, Reading};

use crate::signal::Signal;
use crate::{Engine, EngineError, Motion, Prn, SatelliteView};

pub use metor_sdr::sender::{Fault, Muted, Session};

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

impl From<sender::Input> for Input {
    fn from(input: sender::Input) -> Self {
        match input {
            sender::Input::Armed(session, at) => Self::Armed(session, at),
            sender::Input::Clock(reading) => Self::Clock(reading),
            sender::Input::Event(event) => Self::Event(event),
            sender::Input::MonitorFailed(error) => Self::MonitorFailed(error),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub radio: sender::Status,
    /// By PRN.
    pub sky: [Option<SatelliteView>; Prn::COUNT],
}

/// A signal on its way to a radio.
pub struct Stream<T: Transmitter> {
    sender: Sender<T>,
    signal: Signal,
}

impl<T: Transmitter> Stream<T> {
    pub fn new(
        radio: T,
        engine: Engine,
        plan: &PowerPlan,
        motion: Motion,
    ) -> Result<Self, PowerError> {
        Ok(Self {
            sender: Sender::new(radio, plan)?,
            signal: Signal::new(engine, motion),
        })
    }

    pub fn apply(&mut self, input: Input) {
        let input = match input {
            Input::Motion(motion) => return self.signal.apply(motion),
            Input::Armed(session, at) => sender::Input::Armed(session, at),
            Input::Clock(reading) => sender::Input::Clock(reading),
            Input::Event(event) => sender::Input::Event(event),
            Input::MonitorFailed(error) => sender::Input::MonitorFailed(error),
        };
        self.sender.apply(input);
    }

    /// Sends the next millisecond, muted unless it is safe. Returns false if
    /// the radio is not streaming.
    pub fn step(&mut self, now: HostTime) -> Result<bool, EngineError> {
        let Some(next) = self.sender.next(now) else {
            return Ok(false);
        };
        let block = self.signal.make(now.wall, &next)?;
        Ok(self.sender.send(now, Some(block)))
    }

    pub fn status(&self, now: HostTime) -> Status {
        let mut sky = [None; Prn::COUNT];
        for view in self.signal.sky() {
            sky[view.prn.index()] = Some(view);
        }
        Status {
            radio: self.sender.status(now),
            sky,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
