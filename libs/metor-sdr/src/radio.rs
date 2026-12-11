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
