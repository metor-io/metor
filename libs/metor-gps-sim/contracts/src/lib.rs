//! The frames the GPS simulator shares with other targets.

use metor_fsw_3::{Fields, Frame, FrameMap, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

pub type V3 = nox::Vector<f64, 3, nox::ArrayRepr>;
pub type Quat = nox::Quaternion<f64, nox::ArrayRepr>;

/// The vehicle's true state.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "gps_truth")]
pub struct GpsTruth {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Earth-fixed position (m).
    pub pos_ecef: V3,
    /// Earth-fixed velocity (m/s).
    pub vel_ecef: V3,
    /// Attitude, ECEF←body.
    pub q_ecef_b: Quat,
    /// How fast the body turns in the Earth-fixed frame, on its own axes
    /// (rad/s).
    pub omega_b: V3,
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

/// What the simulator is doing.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "gps_sim_status")]
pub struct GpsSimStatus {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `1` while the RF is on.
    pub rf_on: u64,
    /// Why the RF is off: `0` it is on, `1` not armed, `2` no vehicle state,
    /// `3` no radio clock, `4` no stream, `5` a fault.
    pub muted: u64,
    /// The radio's gain (dB).
    #[fsw(unit = "dB")]
    pub gain: f64,
    pub underruns: u64,
    /// How much signal has been sent.
    #[fsw(unit = "s")]
    pub sent: f64,
    /// How many satellites are heard.
    pub satellites: u64,
}

/// The satellites heard, by PRN.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[repr(C)]
#[frame(name = "gps_sky", max_len = 4 * 1024)]
pub struct GpsSky {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    pub satellites: FrameMap<u8, Satellite>,
}

#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct Satellite {
    #[fsw(unit = "deg")]
    pub azimuth: f64,
    #[fsw(unit = "deg")]
    pub elevation: f64,
    #[fsw(unit = "dB-Hz")]
    pub cn0: f64,
    #[fsw(unit = "m")]
    pub range: f64,
}
