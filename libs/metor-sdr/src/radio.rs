//! Hardware-agnostic traits for transmitting, monitoring, and receiving IQ streams.

use std::time::Duration;

use crate::Iq16;
use crate::timebase::RadioTime;

/// A radio hardware or driver operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum RadioError {
    /// The radio stopped accepting samples within the send timeout.
    #[error("the radio stopped taking samples")]
    Timeout,
    /// The underlying driver returned a non-zero status code.
    #[error("the radio's driver gave error {0}")]
    Driver(i32),
}

/// An asynchronous stream health event reported by the radio.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RadioEvent {
    /// The radio ran out of TX samples.
    Underrun,
    /// TX samples arrived after their scheduled transmission time.
    Late,
}

/// The transmit half of a software-defined radio.
pub trait Transmitter: Send {
    /// Begins a stream, ending any previous stream. Returns the hardware timestamp
    /// when the first transmitted sample will leave the antenna.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if the radio cannot start streaming.
    fn start(&mut self) -> Result<RadioTime, RadioError>;

    /// Ends the active stream cleanly so queued samples play out without underrunning.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if the end-of-burst marker cannot be sent.
    fn stop(&mut self) -> Result<(), RadioError>;

    /// Queues `samples` for transmission, blocking while the hardware queue is full.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if the radio times out or reports a driver error.
    fn send(&mut self, samples: &[Iq16]) -> Result<(), RadioError>;

    /// Sets the transmitter gain in decibels (`gain_db`).
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if the driver rejects the gain setting.
    fn set_gain(&mut self, gain_db: f64) -> Result<(), RadioError>;
}

/// The monitoring half of a software-defined radio, owned by a dedicated watch thread.
pub trait Monitor: Send {
    /// Reads the radio's current hardware clock timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if the hardware clock cannot be queried.
    fn radio_time(&mut self) -> Result<RadioTime, RadioError>;

    /// Waits up to `timeout` for the next asynchronous [`RadioEvent`].
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if event retrieval fails.
    fn recv_event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError>;
}

/// Outcome of a single receive operation on a [`Receiver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RxRead {
    /// Received `count` samples starting at hardware timestamp `start_time`.
    Samples {
        /// Number of valid samples written into the caller's slice.
        count: usize,
        /// Hardware clock timestamp of the first received sample.
        start_time: RadioTime,
    },
    /// Samples were lost due to an RX overflow before being read.
    Lost,
    /// No samples arrived before the read timeout elapsed.
    Nothing,
}

/// The receive half of a software-defined radio.
pub trait Receiver: Send {
    /// Starts continuous RX streaming. Once started, [`Self::read`] must be polled promptly.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if RX streaming cannot be started.
    fn start(&mut self) -> Result<(), RadioError>;

    /// Reads up to `samples.len()` received samples into `samples`.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError`] if the hardware reports a fatal receive error.
    fn read(&mut self, samples: &mut [Iq16]) -> Result<RxRead, RadioError>;
}
