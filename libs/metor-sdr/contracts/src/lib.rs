//! The frames a software-defined radio shares with other systems: [`IqBlock`],
//! [`RadioState`], and [`RfEnable`].

#![warn(missing_debug_implementations, rustdoc::broken_intra_doc_links)]

use metor_fsw_3::{Frame, FrameBytes, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// Bytes in a block's samples: a millisecond at 4 MHz, as `i16` I and Q.
pub const BLOCK_BYTES: usize = 16_000;

/// Why the radio's RF output is muted, encoded in [`RadioState::muted`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u64)]
#[non_exhaustive]
pub enum MuteCode {
    /// RF is active (not muted).
    None = 0,
    /// Operator has not armed RF or arming lease expired.
    NotArmed = 1,
    /// Incoming signal block was marked invalid.
    InvalidSignal = 2,
    /// Radio clock has not been linked to the host clock yet.
    NoClock = 3,
    /// Radio is not currently streaming.
    NoStream = 4,
    /// A fault latched RF off until the operator re-arms.
    Fault = 5,
}

impl From<MuteCode> for u64 {
    fn from(code: MuteCode) -> Self {
        code as u64
    }
}

impl TryFrom<u64> for MuteCode {
    type Error = u64;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::NotArmed),
            2 => Ok(Self::InvalidSignal),
            3 => Ok(Self::NoClock),
            4 => Ok(Self::NoStream),
            5 => Ok(Self::Fault),
            other => Err(other),
        }
    }
}

/// A millisecond of complex baseband samples.
#[derive(
    Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq, Eq,
)]
#[repr(C)]
#[frame(name = "iq_block")]
#[fsw(depth = 8)]
pub struct IqBlock {
    /// Frame timestamp (µs).
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// The radio stream this block belongs to, counted from 1.
    pub run: u64,
    /// Sample index within the run of this block's first sample.
    pub first: u64,
    /// `1` if the block is valid to transmit, `0` otherwise.
    pub valid: u64,
    /// Interleaved `i16` I and Q samples in native byte order.
    pub samples: FrameBytes<BLOCK_BYTES>,
}

impl IqBlock {
    /// Returns `true` if this block is marked valid to transmit.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.valid != 0
    }
}

/// Where the radio's stream is, and whether its RF is on.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[frame(name = "radio_state")]
pub struct RadioState {
    /// Frame timestamp (µs).
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Current stream ID, counted from 1, or `0` if not streaming.
    pub run: u64,
    /// Sample index within `run` that leaves the antenna at `leaves`.
    pub mark: u64,
    /// Host wall-clock timestamp (µs) when sample `mark` leaves the antenna.
    pub leaves: Timestamp,
    /// Signal currently buffered ahead of departure (ms).
    #[fsw(unit = "ms")]
    pub waiting: f64,
    /// `1` while RF output is active, `0` while muted.
    pub rf_on: u64,
    /// Encoded [`MuteCode`] explaining why RF is off (`0` when on).
    pub muted: u64,
    /// Current radio TX gain (dB).
    #[fsw(unit = "dB")]
    pub gain: f64,
    /// Cumulative radio TX underrun count.
    pub underruns: u64,
    /// Cumulative count of blocks missing when due while armed.
    pub starved: u64,
    /// Cumulative duration of signal transmitted (s).
    #[fsw(unit = "s")]
    pub sent: f64,
    /// Cumulative duration of signal received when `receive` is enabled (s).
    #[fsw(unit = "s")]
    pub received: f64,
    /// Cumulative count of receive loss or drop events.
    pub unheard: u64,
}

impl RadioState {
    /// Returns `true` while RF output is active.
    #[must_use]
    pub const fn is_rf_on(&self) -> bool {
        self.rf_on != 0
    }

    /// Decodes [`Self::muted`] into a typed [`MuteCode`], if recognized.
    #[must_use]
    pub fn mute_code(&self) -> Option<MuteCode> {
        MuteCode::try_from(self.muted).ok()
    }
}

/// Operator arming heartbeat indicating RF should remain enabled.
#[derive(
    Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq, Eq,
)]
#[repr(C)]
#[frame(name = "rf_enable")]
pub struct RfEnable {
    /// Frame timestamp (µs).
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Arming session identifier: wall timestamp (µs) when the operator armed RF.
    pub session: i64,
}
