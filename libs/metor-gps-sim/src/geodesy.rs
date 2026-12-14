//! Positions on the Earth, and directions from them.

use std::f64::consts::FRAC_PI_2;

use crate::consts::{WGS84_A, WGS84_E2};
use crate::{Quat, V3};

/// The Earth's mean radius (m).
pub(crate) const MEAN_RADIUS: f64 = 6_371_000.0;
/// Enough steps for latitude to converge to a double's precision.
const LATITUDE_STEPS: usize = 8;

/// A WGS84 position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geodetic {
    /// Radians.
    pub latitude: f64,
    /// Radians.
    pub longitude: f64,
    /// Meters above the ellipsoid.
    pub altitude: f64,
}

/// The direction to a point in the sky, in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LookAngles {
    /// Clockwise from north, from 0 to 2π.
    pub azimuth: f64,
    pub elevation: f64,
}

impl Geodetic {
    pub fn from_degrees(latitude_deg: f64, longitude_deg: f64, altitude: f64) -> Self {
        Self {
            latitude: latitude_deg.to_radians(),
            longitude: longitude_deg.to_radians(),
            altitude,
        }
    }

    /// The elevation (rad) of the Earth's edge, which is below the horizontal.
    pub fn earths_edge(&self) -> f64 {
        let altitude = self.altitude.max(0.0);
        -(MEAN_RADIUS / (MEAN_RADIUS + altitude)).acos()
    }

    pub fn from_ecef(pos: &V3) -> Self {
        let [x, y, z] = pos.into_buf();
        let p = x.hypot(y);
        let start = z.atan2(p * (1.0 - WGS84_E2));
        let latitude = (0..LATITUDE_STEPS).fold(start, |lat, _| {
            let sin = lat.sin();
            (z + WGS84_E2 * normal_radius(sin) * sin).atan2(p)
        });
        let (sin, cos) = latitude.sin_cos();
        Self {
            latitude,
            longitude: y.atan2(x),
            altitude: p * cos + z * sin - WGS84_A * (1.0 - WGS84_E2 * sin * sin).sqrt(),
        }
    }

    /// The rotation to the Earth-fixed frame from east, north, and up.
    pub fn enu_to_ecef(&self) -> Quat {
        let z = V3::from_buf([0.0, 0.0, 1.0]);
        let x = V3::from_buf([1.0, 0.0, 0.0]);
        Quat::from_axis_angle(z, self.longitude + FRAC_PI_2)
            * Quat::from_axis_angle(x, FRAC_PI_2 - self.latitude)
    }

    pub fn to_ecef(self) -> V3 {
        let (sin_lat, cos_lat) = self.latitude.sin_cos();
        let (sin_lon, cos_lon) = self.longitude.sin_cos();
        let n = normal_radius(sin_lat);
        let p = (n + self.altitude) * cos_lat;
        V3::from_buf([
            p * cos_lon,
            p * sin_lon,
            (n * (1.0 - WGS84_E2) + self.altitude) * sin_lat,
        ])
    }
}

/// The ellipsoid's radius of curvature east to west (m).
fn normal_radius(sin_latitude: f64) -> f64 {
    WGS84_A / (1.0 - WGS84_E2 * sin_latitude * sin_latitude).sqrt()
}

impl LookAngles {
    /// The direction of `line`, an Earth-fixed vector, seen from `from`.
    pub fn of(line: &V3, from: &Geodetic) -> Self {
        let [x, y, z] = line.into_buf();
        let (sin_lat, cos_lat) = from.latitude.sin_cos();
        let (sin_lon, cos_lon) = from.longitude.sin_cos();
        let outward = x * cos_lon + y * sin_lon;
        let east = y * cos_lon - x * sin_lon;
        let north = z * cos_lat - outward * sin_lat;
        let up = z * sin_lat + outward * cos_lat;
        Self {
            azimuth: east.atan2(north).rem_euclid(std::f64::consts::TAU),
            elevation: up.atan2(east.hypot(north)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use approx::assert_abs_diff_eq;

    use super::*;

    const EQUATOR: Geodetic = Geodetic {
        latitude: 0.0,
        longitude: 0.0,
        altitude: 0.0,
    };

    #[test]
    fn test_ecef_round_trip() {
        for latitude in [-FRAC_PI_2, -0.7, 0.0, 1e-9, 0.7, 1.5, FRAC_PI_2] {
            for longitude in [-3.0, 0.0, 2.4] {
                for altitude in [-100.0, 0.0, 10e3, 400e3, 20e6] {
                    let start = Geodetic {
                        latitude,
                        longitude,
                        altitude,
                    };
                    let ecef = start.to_ecef();
                    let back = Geodetic::from_ecef(&ecef);
                    let error: f64 = (back.to_ecef() - ecef).norm().into_buf();
                    assert!(error < 1e-6, "{start:?}: {error}");
                    assert_abs_diff_eq!(back.altitude, altitude, epsilon = 1e-6);
                }
            }
        }
    }

    #[test]
    fn test_known_positions() {
        assert_eq!(EQUATOR.to_ecef().into_buf(), [WGS84_A, 0.0, 0.0]);
        let pole = Geodetic {
            latitude: FRAC_PI_2,
            ..EQUATOR
        };
        let [_, _, z] = pole.to_ecef().into_buf();
        assert_abs_diff_eq!(z, 6_356_752.314_245, epsilon = 1e-6);
    }

    #[test]
    fn test_earths_edge_falls_with_altitude() {
        let edge = |altitude| {
            Geodetic {
                altitude,
                ..EQUATOR
            }
            .earths_edge()
            .to_degrees()
        };
        assert_abs_diff_eq!(edge(0.0), 0.0);
        assert_abs_diff_eq!(edge(-100.0), 0.0);
        assert_abs_diff_eq!(edge(400e3), -19.79, epsilon = 0.01);
    }

    #[test]
    fn test_enu_agrees_with_look_angles() {
        let site = Geodetic {
            latitude: 0.6,
            longitude: -2.0,
            altitude: 0.0,
        };
        let look = |enu| LookAngles::of(&(site.enu_to_ecef() * V3::from_buf(enu)), &site);
        assert_abs_diff_eq!(look([1.0, 0.0, 0.0]).azimuth, FRAC_PI_2, epsilon = 1e-9);
        assert_abs_diff_eq!(look([1.0, 1.0, 0.0]).azimuth, PI / 4.0, epsilon = 1e-9);
        assert_abs_diff_eq!(look([0.0, 0.0, 1.0]).elevation, FRAC_PI_2, epsilon = 1e-7);
    }

    #[test]
    fn test_look_angles() {
        let look = |line| LookAngles::of(&V3::from_buf(line), &EQUATOR);
        assert_abs_diff_eq!(look([1.0, 0.0, 0.0]).elevation, FRAC_PI_2);
        assert_abs_diff_eq!(look([-1.0, 0.0, 0.0]).elevation, -FRAC_PI_2);
        assert_abs_diff_eq!(look([0.0, 0.0, 1.0]).azimuth, 0.0);
        assert_abs_diff_eq!(look([0.0, 1.0, 0.0]).azimuth, FRAC_PI_2);
        assert_abs_diff_eq!(look([0.0, -1.0, 0.0]).azimuth, 1.5 * PI);
    }
}
