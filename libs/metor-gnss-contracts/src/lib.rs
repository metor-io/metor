//! Frames emitted by GNSS receivers so downstream consumers are independent
//! of the underlying receiver implementation.
//!
//! Receivers publish [`GnssFix`] for navigation solutions and [`GnssSky`] for
//! tracked [`GnssSatellite`] telemetry.

#![warn(missing_debug_implementations, rustdoc::broken_intra_doc_links)]

use metor_fsw_3::{Fields, Frame, FrameMap, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// Navigation solution produced by a GNSS receiver, whether or not a 3D fix is
/// currently available.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[frame(name = "gnss_fix")]
pub struct GnssFix {
    /// Host timestamp when the fix was recorded.
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `1` if this frame represents a valid 3D fix, `0` otherwise.
    pub valid: u64,
    /// GPS time of week in seconds.
    #[fsw(unit = "s")]
    pub tow: f64,
    /// Geodetic latitude in degrees north of the equator.
    #[fsw(unit = "deg")]
    pub latitude: f64,
    /// Geodetic longitude in degrees east of the prime meridian.
    #[fsw(unit = "deg")]
    pub longitude: f64,
    /// Height above the WGS84 ellipsoid in meters.
    #[fsw(unit = "m")]
    pub height: f64,
    /// Velocity in the local North-East-Down frame in meters per second.
    #[fsw(unit = "m/s")]
    pub vel_ned: [f64; 3],
    /// Receiver's horizontal position error estimate (1-sigma / 2D DRMS) in meters.
    #[fsw(unit = "m")]
    pub horizontal_error: f64,
    /// Receiver's vertical position error estimate (1-sigma) in meters.
    #[fsw(unit = "m")]
    pub vertical_error: f64,
    /// Receiver's speed error estimate in meters per second, or `NaN` if unsupported.
    #[fsw(unit = "m/s")]
    pub speed_error: f64,
    /// Position dilution of precision (dimensionless).
    pub pdop: f64,
    /// Number of satellites used in the navigation solution.
    pub satellites: u64,
}

impl GnssFix {
    /// Returns `true` if this frame represents a valid 3D navigation fix.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.valid != 0
    }

    /// Returns the speed error estimate in meters per second, if reported and
    /// finite.
    #[must_use]
    pub fn speed_error_mps(&self) -> Option<f64> {
        self.speed_error.is_finite().then_some(self.speed_error)
    }
}

/// Snapshot of satellites currently tracked by a GNSS receiver.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
#[repr(C)]
#[frame(name = "gnss_sky", max_len = 4 * 1024)]
pub struct GnssSky {
    /// Host timestamp when the sky snapshot was recorded.
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Number of tracked satellites belonging to non-GPS constellations.
    pub others: u64,
    /// Tracked GPS satellites keyed by PRN (`1..=32`).
    pub gps: FrameMap<u8, GnssSatellite>,
}

/// Tracking state of a single satellite reported in [`GnssSky`].
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct GnssSatellite {
    /// Carrier-to-noise density ratio in dB-Hz.
    #[fsw(unit = "dB-Hz")]
    pub cn0: f64,
    /// Azimuth clockwise from north in degrees, or `NaN` if not reported.
    #[fsw(unit = "deg")]
    pub azimuth: f64,
    /// Elevation above the horizon in degrees, or `NaN` if not reported.
    #[fsw(unit = "deg")]
    pub elevation: f64,
    /// `1` if this satellite is used in the navigation solution, `0` otherwise.
    pub used: u64,
}

impl GnssSatellite {
    /// Returns `true` if this satellite is used in the navigation solution.
    #[must_use]
    pub const fn is_used(&self) -> bool {
        self.used != 0
    }

    /// Returns the azimuth in degrees clockwise from north, if reported and
    /// finite.
    #[must_use]
    pub fn azimuth_deg(&self) -> Option<f64> {
        self.azimuth.is_finite().then_some(self.azimuth)
    }

    /// Returns the elevation in degrees above the horizon, if reported and
    /// finite.
    #[must_use]
    pub fn elevation_deg(&self) -> Option<f64> {
        self.elevation.is_finite().then_some(self.elevation)
    }
}
