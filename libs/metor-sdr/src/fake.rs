//! A stand-in radio for tests.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use crate::radio::{Heard, Monitor, RadioError, RadioEvent, Receiver, Transmitter};
use crate::timebase::{HostTime, RadioTime};
use crate::{BLOCK_NANOS, BLOCK_SAMPLES, Iq16};

/// How long (ns) after it is started a paced radio's stream begins.
const LEAD: i64 = 100_000_000;
/// How much (ns) a paced radio queues.
const QUEUE: i64 = 16_000_000;

/// What the radio has been told, and how it should fail.
#[derive(Default)]
pub struct Log {
    /// Whether it takes samples only as fast as a real radio, and when its
    /// stream began, by the host's steady clock.
    pub pace: Option<Pace>,
    pub gain: Option<f64>,
    pub starts: usize,
    pub stops: usize,
    pub last: Vec<Iq16>,
    pub event: Option<RadioEvent>,
    pub send_fails: bool,
    pub start_fails: bool,
    pub stop_fails: bool,
    pub gain_fails: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pace {
    pub start: i64,
    pub sent: i64,
}

#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<Log>>);

impl Fake {
    /// A radio that takes samples as fast as a real one would.
    pub fn paced() -> Self {
        let fake = Self::default();
        fake.log().pace = Some(Pace::default());
        fake
    }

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
        let Some(pace) = &mut log.pace else {
            return Ok(RadioTime(0));
        };
        *pace = Pace {
            start: HostTime::now().steady + LEAD,
            sent: 0,
        };
        Ok(RadioTime(pace.start))
    }

    fn stop(&mut self) -> Result<(), RadioError> {
        let mut log = self.log();
        log.stops += 1;
        result(log.stop_fails)
    }

    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError> {
        let pace = {
            let mut log = self.log();
            result(log.send_fails)?;
            log.last = iq.to_vec();
            log.pace.as_mut().map(|pace| {
                pace.sent += 1;
                *pace
            })
        };
        if let Some(pace) = pace {
            let room = pace.start + (pace.sent - 1) * BLOCK_NANOS - QUEUE;
            let wait = room - HostTime::now().steady;
            thread::sleep(Duration::from_nanos(wait.max(0) as u64));
        }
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

/// A receiver that hears what it is given, a read at a time, and then
/// nothing. The samples of each read are its number in the script.
#[derive(Clone, Default)]
pub struct Script {
    pub reads: VecDeque<Result<Heard, RadioError>>,
    read: i16,
}

impl Script {
    /// Blocks heard one after another, from the radio's time 0.
    pub fn blocks(count: usize) -> Self {
        let at = |block: usize| RadioTime(block as i64 * BLOCK_NANOS);
        let read = |block| {
            Ok(Heard::Samples {
                count: BLOCK_SAMPLES,
                at: at(block),
            })
        };
        Self {
            reads: (0..count).map(read).collect(),
            read: 0,
        }
    }

    /// The samples of the `read`th read.
    pub fn sample(read: i16) -> Iq16 {
        Iq16 { i: read, q: -read }
    }
}

impl Receiver for Script {
    fn start(&mut self) -> Result<(), RadioError> {
        Ok(())
    }

    fn read(&mut self, iq: &mut [Iq16]) -> Result<Heard, RadioError> {
        let Some(heard) = self.reads.pop_front() else {
            thread::sleep(Duration::from_millis(1));
            return Ok(Heard::Nothing);
        };
        if let Ok(Heard::Samples { count, .. }) = heard {
            iq[..count].fill(Self::sample(self.read));
        }
        self.read = self.read.wrapping_add(1);
        heard
    }
}
