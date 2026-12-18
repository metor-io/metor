//! Sends samples to a software-defined radio, and keeps the RF safe while it
//! does. Nothing here is about what the samples are.
//!
//! Core abstractions:
//! - [`Iq16`] — 16-bit interleaved complex baseband samples.
//! - [`PowerPlan`] / [`Db`] / [`Dbm`] / [`Dbfs`] — validated RF power capping.
//! - [`Transmitter`], [`Monitor`], [`Receiver`] — hardware-agnostic radio traits.
//! - [`Timebase`], [`HostTime`], [`RadioTime`], [`WallTime`], [`SteadyTime`] — nanosecond clock linking.
//! - [`Sender`] and [`BlockScheduler`] — deterministic RF safety state machine and lookahead scheduler.
//! - [`RfThread`] and [`RxThread`] — real-time background TX/RX threads.

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links,
    clippy::undocumented_unsafe_blocks
)]

use std::time::Duration;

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

pub use ahead::{BlockScheduler, Mark};
pub use iq::Iq16;
pub use power::{Db, Dbfs, Dbm, PowerError, PowerPlan};
pub use radio::{Monitor, RadioError, RadioEvent, Receiver, RxRead, Transmitter};
pub use realtime::{MemoryLock, RealtimePriority};
pub use rf_thread::{QueuedBlock, RfReport, RfThread, RfThreadError};
pub use rx_thread::{HeardBlock, RxCounts, RxThread, RxThreadError};
pub use sender::{
    Block, Fault, MuteReason, NextBlock, RfState, RunId, SendOutcome, Sender, SenderInput,
    SenderStatus, Session,
};
pub use timebase::{ClockReading, ClockStep, HostTime, RadioTime, SteadyTime, Timebase, WallTime};

/// Sample rate in samples per second (Hz).
pub const SAMPLE_RATE_HZ: usize = 4_000_000;
/// Samples in one 1 ms block.
pub const BLOCK_SAMPLES: usize = SAMPLE_RATE_HZ / 1_000;
/// Exact duration of one sample in integer nanoseconds (250 ns at 4 Msps).
pub const SAMPLE_NANOS: i64 = 1_000_000_000 / SAMPLE_RATE_HZ as i64;
/// Exact duration of one block in integer nanoseconds (1 ms).
pub const BLOCK_NANOS: i64 = 1_000_000;
/// Duration of one block.
pub const BLOCK_DURATION: Duration = Duration::from_millis(1);

const _: () = assert!(
    SAMPLE_NANOS * SAMPLE_RATE_HZ as i64 == 1_000_000_000,
    "sample period must be an exact integer number of nanoseconds"
);
const _: () = assert!(
    BLOCK_SAMPLES as i64 * SAMPLE_NANOS == BLOCK_NANOS,
    "block duration must equal BLOCK_SAMPLES * SAMPLE_NANOS"
);
