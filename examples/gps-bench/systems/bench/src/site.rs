//! The `site` system.

use std::f64::consts::FRAC_PI_2;

use metor_fsw_3::{MakeError, Output, ParamError, Timestamp, system};
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{Quat, V3};
use metor_gps_sim_contracts::GpsTruth;
use schemars::JsonSchema;
use serde::Deserialize;

/// Where the site is, on the WGS84 ellipsoid.
#[derive(Deserialize, JsonSchema, Clone, Debug)]
pub struct SiteParams {
    pub latitude_deg: f64,
    pub longitude_deg: f64,
    /// Above the ellipsoid (m).
    pub height: f64,
}

pub struct Site {
    pos_ecef: V3,
    q_ecef_b: Quat,
}

impl Site {
    pub(crate) fn new(params: SiteParams) -> Result<Self, MakeError> {
        let place = Geodetic {
            latitude: params.latitude_deg.to_radians(),
            longitude: params.longitude_deg.to_radians(),
            altitude: params.height,
        };
        let on_earth = place.latitude.abs() <= FRAC_PI_2
            && place.longitude.is_finite()
            && place.altitude.is_finite();
        if !on_earth {
            let why = format!("there is no such site as {params:?}");
            return Err(ParamError::Decode(why).into());
        }
        Ok(Self {
            pos_ecef: place.to_ecef(),
            q_ecef_b: place.enu_to_ecef(),
        })
    }
}

#[system]
/// A vehicle that does not move. Its body's axes are east, north, and up.
pub fn site(#[state] s: &mut Site, now: Timestamp, truth: &mut Output<GpsTruth>) {
    let _ = truth.write(&GpsTruth {
        timestamp: now,
        pos_ecef: s.pos_ecef,
        vel_ecef: V3::zeros(),
        q_ecef_b: s.q_ecef_b,
        omega_b: V3::zeros(),
    });
}
