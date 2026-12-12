//! What a radio must do to send the signal.

use std::time::Duration;

use crate::Iq16;
use crate::timebase::RadioTime;

/// A radio failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RadioError {
    #[error("the radio stopped taking samples")]
    Timeout,
    #[error("the radio's driver gave error {0}")]
    Driver(i32),
}

/// A gap in what the radio sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioEvent {
    /// The radio ran out of samples.
    Underrun,
    /// Samples arrived after the time to send them.
    Late,
}

/// The half of a radio that sends.
pub trait Transmitter: Send {
    /// Begins a stream, ending any before it. Returns when the first sample
    /// sent will leave.
    fn start(&mut self) -> Result<RadioTime, RadioError>;

    /// Ends the stream, if there is one, so that what is queued plays out
    /// and stops, and does not run dry.
    fn stop(&mut self) -> Result<(), RadioError>;

    /// Queues samples, waiting while the queue is full.
    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError>;

    fn set_gain(&mut self, db: f64) -> Result<(), RadioError>;
}

/// The half of a radio that watches, which another thread may hold.
pub trait Monitor: Send {
    fn now(&mut self) -> Result<RadioTime, RadioError>;

    /// The next event, waiting up to `timeout`.
    fn event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError>;
}

/// What a read gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Samples, the first of them heard at `at` by the radio's clock.
    Samples { count: usize, at: RadioTime },
    /// Samples were lost, as they were not read in time.
    Lost,
    /// Nothing came in time.
    Nothing,
}

/// The half of a radio that hears.
pub trait Receiver: Send {
    /// Starts hearing. It must be read often from then on.
    fn start(&mut self) -> Result<(), RadioError>;

    fn read(&mut self, iq: &mut [Iq16]) -> Result<Heard, RadioError>;
}
