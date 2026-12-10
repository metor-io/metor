//! A stand-in radio for tests.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use crate::Iq16;
use crate::radio::{Monitor, RadioError, RadioEvent, Transmitter};
use crate::timebase::{HostTime, RadioTime};

/// What the radio has been told, and how it should fail.
#[derive(Default)]
pub(crate) struct Log {
    pub gain: Option<f64>,
    pub starts: usize,
    pub last: Vec<Iq16>,
    pub event: Option<RadioEvent>,
    pub send_fails: bool,
    pub start_fails: bool,
    pub gain_fails: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Fake(Arc<Mutex<Log>>);

impl Fake {
    pub fn log(&self) -> MutexGuard<'_, Log> {
        self.0.lock().unwrap()
    }

    /// Whether the gain is up.
    pub fn loud(&self) -> bool {
        self.log().gain != Some(0.0)
    }

    /// Whether the last samples sent were zeros.
    pub fn sends_zeros(&self) -> bool {
        self.log().last.iter().all(|s| *s == Iq16::default())
    }
}

fn result(fails: bool) -> Result<(), RadioError> {
    if fails {
        Err(RadioError::Driver(7))
    } else {
        Ok(())
    }
}

impl Transmitter for Fake {
    fn start(&mut self) -> Result<RadioTime, RadioError> {
        let mut log = self.log();
        result(log.start_fails)?;
        log.starts += 1;
        Ok(RadioTime(0))
    }

    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError> {
        let mut log = self.log();
        result(log.send_fails)?;
        log.last = iq.to_vec();
        Ok(())
    }

    fn set_gain(&mut self, db: f64) -> Result<(), RadioError> {
        let mut log = self.log();
        result(log.gain_fails)?;
        log.gain = Some(db);
        Ok(())
    }
}

impl Monitor for Fake {
    fn now(&mut self) -> Result<RadioTime, RadioError> {
        Ok(RadioTime(HostTime::now().steady))
    }

    fn event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError> {
        let event = self.log().event.take();
        if event.is_none() {
            thread::sleep(timeout);
        }
        Ok(event)
    }
}
