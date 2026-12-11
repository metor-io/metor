//! The frames a software-defined radio shares with other systems.

use metor_fsw_3::{Frame, FrameBytes, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// Bytes in a block's samples: a millisecond at 4 MHz, as `i16` I and Q.
pub const BLOCK_BYTES: usize = 16_000;

/// A millisecond of samples.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "iq_block")]
#[fsw(depth = 8)]
pub struct IqBlock {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// The radio's stream it is for.
    pub run: u64,
    /// The number in the run of its first sample.
    pub first: u64,
    /// `1` if it may be sent.
    pub valid: u64,
    /// I and Q in turn, as `i16`, in the machine's byte order.
    pub samples: FrameBytes<BLOCK_BYTES>,
}

/// Where the radio's stream is, and whether its RF is on.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "radio_state")]
pub struct RadioState {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// The stream, counted from 1, or `0` for none.
    pub run: u64,
    /// This sample of the run leaves at `leaves`.
    pub mark: u64,
    pub leaves: Timestamp,
    /// How much signal is waiting to leave.
    #[fsw(unit = "ms")]
    pub waiting: f64,
    /// `1` while the RF is on.
    pub rf_on: u64,
    /// Why the RF is off: `0` it is on, `1` not armed, `2` the signal is not
    /// valid, `3` no radio clock, `4` no stream, `5` a fault.
    pub muted: u64,
    /// The radio's gain.
    #[fsw(unit = "dB")]
    pub gain: f64,
    pub underruns: u64,
    /// Blocks that were not there when they had to be sent, while armed.
    pub starved: u64,
    /// How much signal has been sent.
    #[fsw(unit = "s")]
    pub sent: f64,
    /// How much has been heard, with `receive`.
    #[fsw(unit = "s")]
    pub received: f64,
    /// Times samples heard were lost before they reached the target.
    pub unheard: u64,
}

/// The operator still wants the RF on.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "rf_enable")]
pub struct RfEnable {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// When the operator armed it (µs).
    pub session: i64,
}
