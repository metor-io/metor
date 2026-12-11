//! The frames the driver writes, from what the receiver says.

use metor_fsw_3::Timestamp;
use metor_gnss_contracts::{GnssFix, GnssSatellite};

use crate::nav::{Pvt, Satellite};

pub(crate) fn fix(timestamp: Timestamp, pvt: &Pvt) -> GnssFix {
    GnssFix {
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

pub(crate) fn satellite(satellite: Satellite) -> GnssSatellite {
    GnssSatellite {
        cn0: satellite.cn0.into(),
        azimuth: satellite.azimuth.into(),
        elevation: satellite.elevation.into(),
        used: satellite.used.into(),
    }
}
