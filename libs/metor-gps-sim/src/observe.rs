//! Light-time iteration and signal delay decomposition from satellite to receiver.

use crate::broadcast::Klobuchar;
use crate::consts::{EARTH_ROTATION_RATE_RAD_S, SPEED_OF_LIGHT_MPS};
use crate::geodesy::{Geodetic, LookAngles};
use crate::{Ephemeris, Epoch, Vec3};

/// Initial vacuum travel-time guess (s) for GPS MEO orbits.
const TYPICAL_TRAVEL_S: f64 = 0.075;
/// Fixed-point light-time iterations (each shrinks error by $v_{sat}/c \approx 10^{-5}$).
const TRAVEL_STEPS: usize = 3;

/// Component breakdown of a GPS L1 signal's propagation delay (s).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Delays {
    /// Vacuum geometric travel time (s).
    pub travel_s: f64,
    /// Satellite clock advance relative to GPS time (s).
    pub clock_offset_s: f64,
    /// Tropospheric propagation delay (s).
    pub troposphere_s: f64,
    /// Ionospheric group delay (s); advances carrier phase by the same magnitude.
    pub ionosphere_s: f64,
    /// Injected fault delay (s).
    pub error_s: f64,
}

impl Delays {
    /// Linearly interpolates between `self` (`t = 0.0`) and `other` (`t = 1.0`).
    #[must_use]
    pub fn lerp(&self, other: &Self, t: f64) -> Self {
        let blend = |from: f64, to: f64| from + (to - from) * t;
        Self {
            travel_s: blend(self.travel_s, other.travel_s),
            clock_offset_s: blend(self.clock_offset_s, other.clock_offset_s),
            troposphere_s: blend(self.troposphere_s, other.troposphere_s),
            ionosphere_s: blend(self.ionosphere_s, other.ionosphere_s),
            error_s: blend(self.error_s, other.error_s),
        }
    }

    /// Total apparent C/A code delay (s) seen by a receiver with a synchronized clock.
    #[must_use]
    pub fn code_delay_s(&self) -> f64 {
        self.travel_s - self.clock_offset_s + self.troposphere_s + self.ionosphere_s + self.error_s
    }

    /// Total apparent L1 carrier delay (s); the ionosphere advances carrier phase.
    #[must_use]
    pub fn carrier_delay_s(&self) -> f64 {
        self.travel_s - self.clock_offset_s + self.troposphere_s - self.ionosphere_s + self.error_s
    }
}

/// Solved straight-line light path from satellite to receiver.
#[derive(Clone, Copy, Debug)]
struct LightPath {
    travel_s: f64,
    clock_offset_s: f64,
    /// Receiver-to-satellite vector in ECEF at signal arrival (m).
    line_of_sight_ecef: Vec3,
}

/// A satellite's signal geometry and delays as received at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observation {
    /// Propagation and clock delay components (s).
    pub delays: Delays,
    /// Topocentric azimuth and elevation from the receiver (rad).
    pub look_angles: LookAngles,
    /// Receiver-to-satellite line-of-sight vector in ECEF at arrival (m).
    pub line_of_sight_ecef: Vec3,
}

impl Ephemeris {
    /// Computes the received [`Observation`] of this satellite at `receiver_ecef` and `epoch`.
    #[must_use]
    pub fn observe(&self, klobuchar: &Klobuchar, receiver_ecef: Vec3, epoch: Epoch) -> Observation {
        let path = solve_light_path(self, receiver_ecef, epoch);
        let site = Geodetic::from_ecef(receiver_ecef);
        let look_angles = site.look_angles_along(path.line_of_sight_ecef);
        let delays = Delays {
            travel_s: path.travel_s,
            clock_offset_s: path.clock_offset_s,
            troposphere_s: site.tropospheric_delay_s(look_angles),
            ionosphere_s: klobuchar.ionospheric_delay_s(site, look_angles, epoch),
            error_s: 0.0,
        };
        Observation {
            delays,
            look_angles,
            line_of_sight_ecef: path.line_of_sight_ecef,
        }
    }
}

fn solve_light_path(eph: &Ephemeris, receiver_ecef: Vec3, epoch: Epoch) -> LightPath {
    let evaluate = |travel_s: f64| {
        let sat = eph.state_before(epoch, travel_s);
        let line_of_sight_ecef =
            rotate_z_ecef(sat.position_ecef, EARTH_ROTATION_RATE_RAD_S * travel_s) - receiver_ecef;
        let range_m: f64 = line_of_sight_ecef.norm().into_buf();
        LightPath {
            travel_s: range_m / SPEED_OF_LIGHT_MPS,
            clock_offset_s: sat.clock_offset_s,
            line_of_sight_ecef,
        }
    };
    (1..TRAVEL_STEPS).fold(evaluate(TYPICAL_TRAVEL_S), |path, _| {
        evaluate(path.travel_s)
    })
}

/// Rotates an ECEF vector about the Z axis by Earth's rotation `angle_rad` during light travel
/// (Sagnac correction).
fn rotate_z_ecef(pos: Vec3, angle_rad: f64) -> Vec3 {
    let [x, y, z] = pos.into_buf();
    let (sin, cos) = angle_rad.sin_cos();
    Vec3::from_buf([x * cos + y * sin, y * cos - x * sin, z])
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::reference;

    #[test]
    fn test_pseudoranges_match_gps_sdr_sim() {
        let (broadcast, reference) = (reference::broadcast(), reference::load());
        assert!(reference.ranges.len() > 8);
        for theirs in &reference.ranges {
            let eph = broadcast.ephemerides.iter().find(|e| e.prn == theirs.prn);
            let Observation {
                delays,
                look_angles,
                ..
            } = eph
                .unwrap()
                .observe(&broadcast.klobuchar, reference.site, reference.time);
            let meters = |delay| delay * SPEED_OF_LIGHT_MPS;
            let (travel, iono) = (meters(delays.travel_s), meters(delays.ionosphere_s));
            // gps-sdr-sim has no troposphere.
            let pseudorange = meters(delays.code_delay_s() - delays.troposphere_s);
            assert_abs_diff_eq!(travel, theirs.range, epsilon = 1e-2);
            assert_abs_diff_eq!(iono, theirs.ionosphere, epsilon = 1e-2);
            assert_abs_diff_eq!(pseudorange, theirs.pseudorange, epsilon = 1e-2);
            assert_abs_diff_eq!(look_angles.azimuth_rad, theirs.azimuth, epsilon = 1e-6);
            assert_abs_diff_eq!(look_angles.elevation_rad, theirs.elevation, epsilon = 1e-6);
        }
    }

    #[test]
    fn test_ionosphere_splits_code_and_carrier() {
        let delays = Delays {
            travel_s: 0.07,
            clock_offset_s: 1e-4,
            troposphere_s: 8e-9,
            ionosphere_s: 2e-8,
            error_s: 0.0,
        };
        assert_abs_diff_eq!(
            delays.code_delay_s() - delays.carrier_delay_s(),
            4e-8,
            epsilon = 1e-16
        );
        assert_abs_diff_eq!(delays.code_delay_s(), 0.069_900_028, epsilon = 1e-16);
    }

    #[test]
    fn test_travel_time_is_self_consistent() {
        let (broadcast, reference) = (reference::broadcast(), reference::load());
        for eph in &broadcast.ephemerides {
            let path = solve_light_path(eph, reference.site, reference.time);
            let sat = eph
                .state_before(reference.time, path.travel_s)
                .position_ecef;
            let line =
                rotate_z_ecef(sat, EARTH_ROTATION_RATE_RAD_S * path.travel_s) - reference.site;
            let range: f64 = line.norm().into_buf();
            assert_abs_diff_eq!(range, path.travel_s * SPEED_OF_LIGHT_MPS, epsilon = 1e-6);
        }
    }
}
