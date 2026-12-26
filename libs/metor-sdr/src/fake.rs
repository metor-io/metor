//! In-memory fake radio and scripted receiver for deterministic testing.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::radio::{Monitor, RadioError, RadioEvent, Receiver, RxRead, Transmitter};
use crate::timebase::{HostTime, RadioTime, SteadyTime};
use crate::{BLOCK_NANOS, BLOCK_SAMPLES, Iq16};

/// Lead time (ns) after start when a paced fake radio's stream begins.
const PACE_LEAD_NANOS: i64 = 100_000_000;
/// Simulated hardware TX queue depth (ns) for a paced fake radio.
const PACE_QUEUE_NANOS: i64 = 64_000_000;

/// Recorded commands and fault-injection flags for [`FakeRadio`].
#[derive(Clone, Debug, Default)]
pub struct FakeLog {
    /// If set, paces `send` calls to approximate real-time hardware flow control.
    pub pace: Option<Pace>,
    /// Most recent gain written via [`Transmitter::set_gain`].
    pub gain: Option<f64>,
    /// Number of [`Transmitter::start`] calls that succeeded.
    pub starts: usize,
    /// Number of [`Transmitter::stop`] calls.
    pub stops: usize,
    /// Last IQ slice submitted to [`Transmitter::send`].
    pub last: Vec<Iq16>,
    /// Next asynchronous event returned by [`Monitor::recv_event`].
    pub event: Option<RadioEvent>,
    /// Inject driver error on [`Transmitter::send`].
    pub send_fails: bool,
    /// Inject driver error on [`Transmitter::start`].
    pub start_fails: bool,
    /// Inject driver error on [`Transmitter::stop`].
    pub stop_fails: bool,
    /// Inject driver error on [`Transmitter::set_gain`].
    pub gain_fails: bool,
}

impl FakeLog {
    fn check(fails: bool) -> Result<(), RadioError> {
        if fails {
            Err(RadioError::Driver(7))
        } else {
            Ok(())
        }
    }
}

/// Real-time pacing state for [`FakeRadio::paced`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pace {
    /// Monotonic start time of the current stream.
    pub start: SteadyTime,
    /// Blocks sent so far in the current stream.
    pub sent: u64,
}

/// Thread-safe stand-in implementing [`Transmitter`] and [`Monitor`] for tests.
#[derive(Clone, Default)]
pub struct FakeRadio(Arc<Mutex<FakeLog>>);

impl fmt::Debug for FakeRadio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FakeRadio").field(&*self.log()).finish()
    }
}

impl FakeRadio {
    /// Creates a fake radio that paces [`Transmitter::send`] like real hardware.
    #[must_use]
    pub fn paced() -> Self {
        let fake = Self::default();
        fake.log().pace = Some(Pace::default());
        fake
    }

    /// Locks the underlying [`FakeLog`], recovering from mutex poison if needed.
    pub fn log(&self) -> MutexGuard<'_, FakeLog> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns `true` unless the gain has been explicitly driven to `0.0` dB.
    #[must_use]
    pub fn is_loud(&self) -> bool {
        self.log().gain != Some(0.0)
    }

    /// Returns `true` if every sample in the last transmitted slice was [`Iq16::ZERO`].
    #[must_use]
    pub fn sends_zeros(&self) -> bool {
        self.log().last.iter().all(|s| *s == Iq16::ZERO)
    }
}

impl Transmitter for FakeRadio {
    fn start(&mut self) -> Result<RadioTime, RadioError> {
        let mut log = self.log();
        FakeLog::check(log.start_fails)?;
        log.starts += 1;
        let Some(pace) = &mut log.pace else {
            return Ok(RadioTime::from_nanos(0));
        };
        let start = HostTime::now().steady.saturating_add_nanos(PACE_LEAD_NANOS);
        *pace = Pace { start, sent: 0 };
        Ok(RadioTime::from_nanos(start.as_nanos()))
    }

    fn stop(&mut self) -> Result<(), RadioError> {
        let mut log = self.log();
        log.stops += 1;
        FakeLog::check(log.stop_fails)
    }

    fn send(&mut self, samples: &[Iq16]) -> Result<(), RadioError> {
        let pace = {
            let mut log = self.log();
            FakeLog::check(log.send_fails)?;
            log.last = samples.to_vec();
            log.pace.as_mut().map(|pace| {
                pace.sent += 1;
                *pace
            })
        };
        if let Some(pace) = pace {
            let offset = (pace.sent - 1) as i64 * BLOCK_NANOS - PACE_QUEUE_NANOS;
            let room = pace.start.saturating_add_nanos(offset);
            let wait = room.signed_duration_since(HostTime::now().steady);
            if wait > 0 {
                thread::sleep(Duration::from_nanos(wait as u64));
            }
        }
        Ok(())
    }

    fn set_gain(&mut self, gain_db: f64) -> Result<(), RadioError> {
        let mut log = self.log();
        FakeLog::check(log.gain_fails)?;
        log.gain = Some(gain_db);
        Ok(())
    }
}

impl Monitor for FakeRadio {
    fn radio_time(&mut self) -> Result<RadioTime, RadioError> {
        Ok(RadioTime::from_nanos(HostTime::now().steady.as_nanos()))
    }

    fn recv_event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError> {
        let event = self.log().event.take();
        if event.is_none() {
            thread::sleep(timeout);
        }
        Ok(event)
    }
}

/// Deterministic [`Receiver`] playing back a scripted sequence of [`RxRead`] outcomes.
#[derive(Clone, Debug, Default)]
pub struct ScriptedReceiver {
    /// Queued outcomes returned on successive [`Receiver::read`] calls.
    pub reads: VecDeque<Result<RxRead, RadioError>>,
    read_index: i16,
}

impl ScriptedReceiver {
    /// Creates a script yielding `count` contiguous 1 ms blocks starting at radio time `0`.
    #[must_use]
    pub fn from_blocks(count: usize) -> Self {
        let make_read = |block: usize| {
            Ok(RxRead::Samples {
                count: BLOCK_SAMPLES,
                start_time: RadioTime::from_nanos(block as i64 * BLOCK_NANOS),
            })
        };
        Self {
            reads: (0..count).map(make_read).collect(),
            read_index: 0,
        }
    }

    /// Returns the deterministic sample marker filled into read `read_index`.
    #[must_use]
    pub const fn sample(read_index: i16) -> Iq16 {
        Iq16::new(read_index, -read_index)
    }
}

impl Receiver for ScriptedReceiver {
    fn start(&mut self) -> Result<(), RadioError> {
        Ok(())
    }

    fn read(&mut self, samples: &mut [Iq16]) -> Result<RxRead, RadioError> {
        let Some(outcome) = self.reads.pop_front() else {
            thread::sleep(Duration::from_millis(1));
            return Ok(RxRead::Nothing);
        };
        if let Ok(RxRead::Samples { count, .. }) = outcome {
            samples[..count].fill(Self::sample(self.read_index));
        }
        self.read_index = self.read_index.wrapping_add(1);
        outcome
    }
}
