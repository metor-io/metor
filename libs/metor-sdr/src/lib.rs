//! Sends samples to a software-defined radio, and keeps the RF safe while it
//! does. Nothing here is about what the samples are.

pub mod ahead;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod iq;
pub mod power;
pub mod radio;
pub mod realtime;
pub mod rf_thread;
pub mod rx_thread;
pub mod sender;
pub mod timebase;

pub use iq::Iq16;

/// Samples a second.
pub const SAMPLE_RATE: usize = 4_000_000;
/// Samples in a block: a millisecond.
pub const BLOCK_SAMPLES: usize = SAMPLE_RATE / 1_000;
/// How long a block lasts (ns).
pub const BLOCK_NANOS: i64 = 1_000_000;
