//! WGS84 geodetic coordinates, ECEF conversions, and local sky look angles.

use std::f64::consts::FRAC_PI_2;

use crate::consts::{WGS84_ECCENTRICITY_SQ, WGS84_SEMI_MAJOR_AXIS_M};
use crate::{Quaternion, Vec3};

/// Earth's mean spherical radius (m), used for horizon limb elevation and Chapman integration.
pub(crate) const EARTH_MEAN_RADIUS_M: f64 = 6_371_000.0;
/// Iterations of Bowring/fixed-point latitude convergence (reaches `f64` precision).
const LATITUDE_STEPS: usize = 8;

/// A WGS84 geodetic position.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Geodetic {
    /// Geodetic latitude in radians (`-π/2..=π/2`).
    pub latitude_rad: f64,
    /// Geodetic longitude in radians (`-π..=π`).
    pub longitude_rad: f64,
    /// Height above the WGS84 ellipsoid in meters.
    pub altitude_m: f64,
}

/// Topocentric look angles to a point in the sky, in radians.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LookAngles {
    /// Azimuth clockwise from local north, in radians (`0..2π`).
    pub azimuth_rad: f64,
    /// Elevation above the local horizontal plane, in radians (`-π/2..=π/2`).
    pub elevation_rad: f64,
}

impl Geodetic {
    /// Constructs a geodetic position from radians and meters above the WGS84 ellipsoid.
    #[must_use]
    pub const fn from_radians(latitude_rad: f64, longitude_rad: f64, altitude_m: f64) -> Self {
        Self {
            latitude_rad,
            longitude_rad,
            altitude_m,
        }
    }

    /// Constructs a geodetic position from degrees and meters above the WGS84 ellipsoid.
    #[must_use]
    pub fn from_degrees(latitude_deg: f64, longitude_deg: f64, altitude_m: f64) -> Self {
        Self {
            latitude_rad: latitude_deg.to_radians(),
            longitude_rad: longitude_deg.to_radians(),
            altitude_m,
        }
    }

    /// Converts an Earth-Centered, Earth-Fixed (ECEF) position in meters to WGS84 geodetic.
    #[must_use]
    pub fn from_ecef(position_ecef: Vec3) -> Self {
        let [x, y, z] = position_ecef.into_buf();
        let p = x.hypot(y);
        let start = z.atan2(p * (1.0 - WGS84_ECCENTRICITY_SQ));
        let latitude_rad = (0..LATITUDE_STEPS).fold(start, |lat, _| {
            let sin = lat.sin();
            (z + WGS84_ECCENTRICITY_SQ * normal_radius_m(sin) * sin).atan2(p)
        });
        let (sin, cos) = latitude_rad.sin_cos();
        Self {
            latitude_rad,
            longitude_rad: y.atan2(x),
            altitude_m: p * cos + z * sin
                - WGS84_SEMI_MAJOR_AXIS_M * (1.0 - WGS84_ECCENTRICITY_SQ * sin * sin).sqrt(),
        }
    }

    /// Converts this geodetic position to an ECEF position vector in meters.
    #[must_use]
    pub fn to_ecef(self) -> Vec3 {
        let (sin_lat, cos_lat) = self.latitude_rad.sin_cos();
        let (sin_lon, cos_lon) = self.longitude_rad.sin_cos();
        let n = normal_radius_m(sin_lat);
        let p = (n + self.altitude_m) * cos_lat;
        Vec3::from_buf([
            p * cos_lon,
            p * sin_lon,
            (n * (1.0 - WGS84_ECCENTRICITY_SQ) + self.altitude_m) * sin_lat,
        ])
    }

    /// Returns the rotation quaternion from local East-North-Up (ENU) to ECEF at this site.
    #[must_use]
    pub fn enu_to_ecef(self) -> Quaternion {
        let z = Vec3::from_buf([0.0, 0.0, 1.0]);
        let x = Vec3::from_buf([1.0, 0.0, 0.0]);
        Quaternion::from_axis_angle(z, self.longitude_rad + FRAC_PI_2)
            * Quaternion::from_axis_angle(x, FRAC_PI_2 - self.latitude_rad)
    }

    /// Returns the geometric elevation angle (rad) of Earth's limb, which is negative above
    /// the surface and `0.0` at or below sea level.
    #[must_use]
    pub fn horizon_elevation_rad(self) -> f64 {
        let altitude = self.altitude_m.max(0.0);
        -(EARTH_MEAN_RADIUS_M / (EARTH_MEAN_RADIUS_M + altitude)).acos()
    }

    /// Returns the topocentric [`LookAngles`] along a relative ECEF displacement vector
    /// (`target_ecef - observer_ecef`) seen from this site.
    #[must_use]
    pub fn look_angles_along(self, offset_ecef: Vec3) -> LookAngles {
        let [x, y, z] = offset_ecef.into_buf();
        let (sin_lat, cos_lat) = self.latitude_rad.sin_cos();
        let (sin_lon, cos_lon) = self.longitude_rad.sin_cos();
        let outward = x * cos_lon + y * sin_lon;
        let east = y * cos_lon - x * sin_lon;
        let north = z * cos_lat - outward * sin_lat;
        let up = z * sin_lat + outward * cos_lat;
        LookAngles {
            azimuth_rad: east.atan2(north).rem_euclid(std::f64::consts::TAU),
            elevation_rad: up.atan2(east.hypot(north)),
        }
    }

    /// Returns the topocentric [`LookAngles`] to an absolute ECEF target position seen from
    /// this site.
    #[must_use]
    pub fn look_angles_to(self, target_ecef: Vec3) -> LookAngles {
        self.look_angles_along(target_ecef - self.to_ecef())
    }
}

/// Prime vertical radius of curvature (m) of the WGS84 ellipsoid at `sin_latitude`.
fn normal_radius_m(sin_latitude: f64) -> f64 {
    WGS84_SEMI_MAJOR_AXIS_M / (1.0 - WGS84_ECCENTRICITY_SQ * sin_latitude * sin_latitude).sqrt()
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use approx::assert_abs_diff_eq;

    use super::*;

    const EQUATOR: Geodetic = Geodetic::from_radians(0.0, 0.0, 0.0);

    #[test]
    fn test_ecef_round_trip() {
        for latitude_rad in [-FRAC_PI_2, -0.7, 0.0, 1e-9, 0.7, 1.5, FRAC_PI_2] {
            for longitude_rad in [-3.0, 0.0, 2.4] {
                for altitude_m in [-100.0, 0.0, 10e3, 400e3, 20e6] {
                    let start = Geodetic::from_radians(latitude_rad, longitude_rad, altitude_m);
                    let ecef = start.to_ecef();
                    let back = Geodetic::from_ecef(ecef);
                    let error: f64 = (back.to_ecef() - ecef).norm().into_buf();
                    assert!(error < 1e-6, "{start:?}: {error}");
                    assert_abs_diff_eq!(back.altitude_m, altitude_m, epsilon = 1e-6);
                }
            }
        }
    }

    #[test]
    fn test_known_positions() {
        assert_eq!(
            EQUATOR.to_ecef().into_buf(),
            [WGS84_SEMI_MAJOR_AXIS_M, 0.0, 0.0]
        );
        let pole = Geodetic {
            latitude_rad: FRAC_PI_2,
            ..EQUATOR
        };
        let [_, _, z] = pole.to_ecef().into_buf();
        assert_abs_diff_eq!(z, 6_356_752.314_245, epsilon = 1e-6);
    }

    #[test]
    fn test_horizon_elevation_falls_with_altitude() {
        let edge = |altitude_m| {
            Geodetic {
                altitude_m,
                ..EQUATOR
            }
            .horizon_elevation_rad()
            .to_degrees()
        };
        assert_abs_diff_eq!(edge(0.0), 0.0);
        assert_abs_diff_eq!(edge(-100.0), 0.0);
        assert_abs_diff_eq!(edge(400e3), -19.79, epsilon = 0.01);
    }

    #[test]
    fn test_enu_agrees_with_look_angles() {
        let site = Geodetic::from_radians(0.6, -2.0, 0.0);
        let look = |enu| site.look_angles_along(site.enu_to_ecef() * Vec3::from_buf(enu));
        assert_abs_diff_eq!(look([1.0, 0.0, 0.0]).azimuth_rad, FRAC_PI_2, epsilon = 1e-9);
        assert_abs_diff_eq!(look([1.0, 1.0, 0.0]).azimuth_rad, PI / 4.0, epsilon = 1e-9);
        assert_abs_diff_eq!(
            look([0.0, 0.0, 1.0]).elevation_rad,
            FRAC_PI_2,
            epsilon = 1e-7
        );
    }

    #[test]
    fn test_look_angles() {
        let look = |line| EQUATOR.look_angles_along(Vec3::from_buf(line));
        assert_abs_diff_eq!(look([1.0, 0.0, 0.0]).elevation_rad, FRAC_PI_2);
        assert_abs_diff_eq!(look([-1.0, 0.0, 0.0]).elevation_rad, -FRAC_PI_2);
        assert_abs_diff_eq!(look([0.0, 0.0, 1.0]).azimuth_rad, 0.0);
        assert_abs_diff_eq!(look([0.0, 1.0, 0.0]).azimuth_rad, FRAC_PI_2);
        assert_abs_diff_eq!(look([0.0, -1.0, 0.0]).azimuth_rad, 1.5 * PI);
    }
}
