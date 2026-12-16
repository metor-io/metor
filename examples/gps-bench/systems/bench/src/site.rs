//! The `site` system.

use metor_fsw_3::{MakeError, Output, ParamError, Timestamp, system};
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{Quat, V3};
use metor_gps_sim_contracts::GpsTruth;
use schemars::JsonSchema;
use serde::Deserialize;

/// WGS84 polar radius (m); heights at or below `-POLAR_RADIUS` pass the Earth's center.
const POLAR_RADIUS: f64 = 6_356_752.314_245;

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
        let on_earth = (-90.0..=90.0).contains(&params.latitude_deg)
            && (-180.0..=180.0).contains(&params.longitude_deg)
            && params.height.is_finite()
            && params.height > -POLAR_RADIUS;
        if !on_earth {
            let why = format!("there is no such site as {params:?}");
            return Err(ParamError::Decode(why).into());
        }
        let place = Geodetic::from_degrees(params.latitude_deg, params.longitude_deg, params.height);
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
