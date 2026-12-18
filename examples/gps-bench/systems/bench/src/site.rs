//! The stationary `site` FSW system.

use std::error::Error;
use std::fmt;

use metor_fsw_3::{MakeError, Output, ParamError, Timestamp, system};
use metor_gps_sim::{Geodetic, Quaternion, Vec3};
use metor_gps_sim_contracts::GpsTruth;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// WGS84 polar radius in meters; heights at or below `-WGS84_POLAR_RADIUS_M`
/// lie at or past Earth's center.
const WGS84_POLAR_RADIUS_M: f64 = 6_356_752.314_245;

/// Error returned by [`SiteParams::validate`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum SiteParamsError {
    /// Geodetic coordinates were out of bounds or non-finite.
    InvalidSite(SiteParams),
}

impl fmt::Display for SiteParamsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSite(params) => write!(f, "there is no such site as {params:?}"),
        }
    }
}

impl Error for SiteParamsError {}

/// Geodetic location of a stationary test site on the WGS84 ellipsoid.
#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
pub struct SiteParams {
    /// Geodetic latitude in degrees (`-90..=90`).
    pub latitude_deg: f64,
    /// Geodetic longitude in degrees (`-180..=180`).
    pub longitude_deg: f64,
    /// Height above the WGS84 ellipsoid in meters.
    #[serde(rename = "height")]
    pub height_m: f64,
}

impl SiteParams {
    /// Validates these site coordinates and converts them to [`Geodetic`].
    ///
    /// # Errors
    ///
    /// Returns [`SiteParamsError::InvalidSite`] if latitude, longitude, or
    /// ellipsoidal height is out of range or non-finite.
    pub fn validate(&self) -> Result<Geodetic, SiteParamsError> {
        let on_earth = (-90.0..=90.0).contains(&self.latitude_deg)
            && (-180.0..=180.0).contains(&self.longitude_deg)
            && self.height_m.is_finite()
            && self.height_m > -WGS84_POLAR_RADIUS_M;
        if !on_earth {
            return Err(SiteParamsError::InvalidSite(*self));
        }
        Ok(Geodetic::from_degrees(
            self.latitude_deg,
            self.longitude_deg,
            self.height_m,
        ))
    }
}

#[derive(Debug)]
pub(crate) struct Site {
    pos_ecef: Vec3,
    q_ecef_b: Quaternion,
}

impl Site {
    pub(crate) fn new(params: SiteParams) -> Result<Self, MakeError> {
        let place = params
            .validate()
            .map_err(|error| ParamError::Decode(error.to_string()))?;
        Ok(Self {
            pos_ecef: place.to_ecef(),
            q_ecef_b: place.enu_to_ecef(),
        })
    }
}

#[system]
/// Publishes ground truth for a stationary vehicle whose body axes align with
/// local East, North, and Up.
pub(crate) fn site(#[state] state: &mut Site, now: Timestamp, truth: &mut Output<GpsTruth>) {
    let _ = truth.write(&GpsTruth {
        timestamp: now,
        pos_ecef: state.pos_ecef,
        vel_ecef: Vec3::zeros(),
        q_ecef_b: state.q_ecef_b,
        omega_b: Vec3::zeros(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_site_converts_to_geodetic() {
        let params = SiteParams {
            latitude_deg: 35.0,
            longitude_deg: -106.0,
            height_m: 1_600.0,
        };
        let geo = params.validate().unwrap();
        assert!((geo.latitude_rad.to_degrees() - 35.0).abs() < 1e-12);
        assert!((geo.longitude_rad.to_degrees() + 106.0).abs() < 1e-12);
        assert_eq!(geo.altitude_m, 1_600.0);
    }

    #[test]
    fn test_invalid_sites_are_refused() {
        for bad in [
            SiteParams {
                latitude_deg: 91.0,
                longitude_deg: 0.0,
                height_m: 0.0,
            },
            SiteParams {
                latitude_deg: 0.0,
                longitude_deg: -181.0,
                height_m: 0.0,
            },
            SiteParams {
                latitude_deg: 0.0,
                longitude_deg: 0.0,
                height_m: -WGS84_POLAR_RADIUS_M,
            },
            SiteParams {
                latitude_deg: f64::NAN,
                longitude_deg: 0.0,
                height_m: 0.0,
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
