//! Shared fsw3 contract frames produced and consumed by the `gps_sim` system:
//! [`GpsTruth`], [`GpsSimStatus`], [`GpsSky`], and [`Satellite`].
//!
//! Simulated baseband IQ samples are published separately as `metor_sdr_contracts::IqBlock`.

#![warn(missing_debug_implementations, rustdoc::broken_intra_doc_links)]

use metor_fsw_3::{Fields, Frame, FrameMap, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// A 3-element `f64` vector.
pub type Vec3 = nox::Vector<f64, 3, nox::ArrayRepr>;
/// A unit rotation quaternion of `f64`.
pub type Quaternion = nox::Quaternion<f64, nox::ArrayRepr>;

/// Ground-truth vehicle kinematics consumed by the GPS simulator.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[frame(name = "gps_truth")]
pub struct GpsTruth {
    /// Sample timestamp (µs).
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Earth-fixed (ECEF) position (m).
    pub pos_ecef: Vec3,
    /// Earth-fixed (ECEF) linear velocity (m/s).
    pub vel_ecef: Vec3,
    /// Vehicle attitude quaternion mapping body frame to ECEF (ECEF ← body).
    pub q_ecef_b: Quaternion,
    /// Body angular velocity relative to ECEF expressed in body axes (rad/s).
    pub omega_b: Vec3,
}

/// Telemetry status frame published by the `gps_sim` system.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[frame(name = "gps_sim_status")]
pub struct GpsSimStatus {
    /// Frame timestamp (µs).
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Cumulative duration of baseband IQ signal synthesized (s).
    #[fsw(unit = "s")]
    pub made: f64,
    /// Cumulative duration of synthesized signal whose truth input was stale (s).
    #[fsw(unit = "s")]
    pub stale: f64,
    /// Number of satellites currently visible to the simulated antenna.
    pub satellites: u64,
}

/// Simulated satellites currently in view, keyed by GPS PRN (`1..=32`).
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
#[repr(C)]
#[frame(name = "gps_sky", max_len = 4 * 1024)]
pub struct GpsSky {
    /// Frame timestamp (µs).
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Map of GPS PRN (`1..=32`) to simulated [`Satellite`] telemetry.
    pub satellites: FrameMap<u8, Satellite>,
}

/// Simulated visibility and link telemetry for a single GPS satellite.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Satellite {
    /// Topocentric azimuth clockwise from north (degrees).
    #[fsw(unit = "deg")]
    pub azimuth: f64,
    /// Topocentric elevation above the local horizontal (degrees).
    #[fsw(unit = "deg")]
    pub elevation: f64,
    /// Effective carrier-to-noise density ratio (dB-Hz).
    #[fsw(unit = "dB-Hz")]
    pub cn0: f64,
    /// Vacuum geometric range from antenna to satellite (m).
    #[fsw(unit = "m")]
    pub range: f64,
}
