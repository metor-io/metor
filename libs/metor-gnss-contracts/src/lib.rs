//! The frames a GNSS receiver writes, so that what reads a fix need not know
//! which receiver made it.

use metor_fsw_3::{Fields, Frame, FrameMap, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// What the receiver makes of its position, whether or not it has a fix.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "gnss_fix")]
pub struct GnssFix {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `1` if this is a fix in three dimensions.
    pub valid: u64,
    /// GPS time of week.
    #[fsw(unit = "s")]
    pub tow: f64,
    #[fsw(unit = "deg")]
    pub latitude: f64,
    #[fsw(unit = "deg")]
    pub longitude: f64,
    /// Above the WGS84 ellipsoid.
    #[fsw(unit = "m")]
    pub height: f64,
    /// North, east, and down.
    #[fsw(unit = "m/s")]
    pub vel_ned: [f64; 3],
    /// The receiver's estimate of its horizontal error (1-sigma / 2D DRMS).
    #[fsw(unit = "m")]
    pub horizontal_error: f64,
    /// The receiver's estimate of its vertical error (1-sigma).
    #[fsw(unit = "m")]
    pub vertical_error: f64,
    /// The receiver's estimate of its speed error, or `NaN` if unsupported.
    #[fsw(unit = "m/s")]
    pub speed_error: f64,
    /// Position dilution of precision.
    pub pdop: f64,
    /// Satellites used.
    pub satellites: u64,
}

/// The satellites the receiver hears.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[repr(C)]
#[frame(name = "gnss_sky", max_len = 4 * 1024)]
pub struct GnssSky {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// How many are heard that are not GPS.
    pub others: u64,
    /// The GPS satellites, by PRN.
    pub gps: FrameMap<u8, GnssSatellite>,
}

#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct GnssSatellite {
    #[fsw(unit = "dB-Hz")]
    pub cn0: f64,
    /// Clockwise from north, or `NaN` if the receiver does not report angles.
    #[fsw(unit = "deg")]
    pub azimuth: f64,
    /// Above the horizon, or `NaN` if the receiver does not report angles.
    #[fsw(unit = "deg")]
    pub elevation: f64,
    /// `1` if it is used in the fix.
    pub used: u64,
}
