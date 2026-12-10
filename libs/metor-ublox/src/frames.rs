//! The frames the driver writes.

use metor_fsw_3::{Fields, Frame, FrameMap, Timestamp};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::nav::{Pvt, Satellite};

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
    /// The receiver's estimate of its horizontal error.
    #[fsw(unit = "m")]
    pub horizontal_error: f64,
    #[fsw(unit = "m")]
    pub vertical_error: f64,
    #[fsw(unit = "m/s")]
    pub speed_error: f64,
    /// Position dilution of precision.
    pub pdop: f64,
    /// Satellites used.
    pub satellites: u64,
}

impl GnssFix {
    pub(crate) fn new(timestamp: Timestamp, pvt: &Pvt) -> Self {
        Self {
            timestamp,
            valid: pvt.valid.into(),
            tow: pvt.tow,
            latitude: pvt.latitude,
            longitude: pvt.longitude,
            height: pvt.height,
            vel_ned: pvt.vel_ned,
            horizontal_error: pvt.horizontal_error,
            vertical_error: pvt.vertical_error,
            speed_error: pvt.speed_error,
            pdop: pvt.pdop,
            satellites: pvt.satellites.into(),
        }
    }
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
    #[fsw(unit = "deg")]
    pub azimuth: f64,
    #[fsw(unit = "deg")]
    pub elevation: f64,
    /// `1` if it is used in the fix.
    pub used: u64,
}

impl From<Satellite> for GnssSatellite {
    fn from(satellite: Satellite) -> Self {
        Self {
            cn0: satellite.cn0.into(),
            azimuth: satellite.azimuth.into(),
            elevation: satellite.elevation.into(),
            used: satellite.used.into(),
        }
    }
}
