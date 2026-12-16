//! The vehicle that carries the antenna.

use crate::{Quat, V3};
use metor_sdr::timebase::WallTime;

/// The vehicle at one time.
#[derive(Clone, Copy, Debug)]
pub struct VehicleState {
    /// Earth-fixed position (m).
    pub pos_ecef: V3,
    pub body_to_ecef: Quat,
}

/// The vehicle at one time, and how it is moving.
#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub time: WallTime,
    pub state: VehicleState,
    /// Earth-fixed velocity (m/s).
    pub vel_ecef: V3,
    /// How fast the body turns in the Earth-fixed frame, on its own axes
    /// (rad/s).
    pub rate_body: V3,
}

impl Motion {
    pub fn is_finite(&self) -> bool {
        let vectors = [self.state.pos_ecef, self.vel_ecef, self.rate_body];
        let parts = self.state.body_to_ecef.0.into_buf();
        let quat_norm_sq: f64 = parts.iter().map(|c| c * c).sum();
        let mut values = vectors.into_iter().flat_map(V3::into_buf).chain(parts);
        values.all(f64::is_finite) && quat_norm_sq.is_normal()
    }

    /// The vehicle at `time`, if its velocity and rate hold.
    pub fn at(&self, time: WallTime) -> VehicleState {
        let seconds = (time.0 - self.time.0) as f64 * 1e-9;
        VehicleState {
            pos_ecef: self.state.pos_ecef + self.vel_ecef * seconds,
            body_to_ecef: self.state.body_to_ecef * turn(self.rate_body, seconds),
        }
    }
}

/// The rotation after turning at `rate` (rad/s) for this long.
fn turn(rate: V3, seconds: f64) -> Quat {
    let speed: f64 = rate.norm().into_buf();
    if !speed.is_normal() {
        return Quat::identity();
    }
    Quat::from_axis_angle(rate.normalize(), speed * seconds)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_2, PI};

    use approx::assert_abs_diff_eq;

    use super::*;

    const START: WallTime = WallTime(1_700_000_000_000_000_000);
    fn x() -> V3 {
        V3::from_buf([1.0, 0.0, 0.0])
    }

    fn y() -> V3 {
        V3::from_buf([0.0, 1.0, 0.0])
    }

    fn z() -> V3 {
        V3::from_buf([0.0, 0.0, 1.0])
    }

    fn after(seconds: f64) -> WallTime {
        WallTime(START.0 + (seconds * 1e9) as i64)
    }

    fn motion(vel_ecef: V3, rate_body: V3) -> Motion {
        let state = VehicleState {
            pos_ecef: V3::from_buf([6.4e6, 0.0, 0.0]),
            body_to_ecef: Quat::from_axis_angle(x(), FRAC_PI_2),
        };
        Motion {
            time: START,
            state,
            vel_ecef,
            rate_body,
        }
    }

    fn assert_close(a: V3, b: V3, epsilon: f64) {
        for (a, b) in a.into_buf().into_iter().zip(b.into_buf()) {
            assert_abs_diff_eq!(a, b, epsilon = epsilon);
        }
    }

    #[test]
    fn test_a_still_vehicle_stays_put() {
        let still = motion(V3::zeros(), V3::zeros());
        for seconds in [-0.03, 0.0, 0.03, 3600.0] {
            let state = still.at(after(seconds));
            assert_close(state.pos_ecef, still.state.pos_ecef, 0.0);
            assert_eq!(state.body_to_ecef, still.state.body_to_ecef);
        }
    }

    #[test]
    fn test_a_straight_line_is_followed_both_ways() {
        let moving = motion(V3::from_buf([0.0, 300.0, -7_600.0]), V3::zeros());
        for seconds in [-0.03, 0.03] {
            let exact = V3::from_buf([6.4e6, 300.0 * seconds, -7_600.0 * seconds]);
            assert_close(moving.at(after(seconds)).pos_ecef, exact, 1e-4);
        }
    }

    /// The body is rolled onto its side, so turning about its z takes its x
    /// toward its own y, which points along the Earth's z.
    #[test]
    fn test_the_body_turns_on_its_own_axes() {
        let turning = motion(V3::zeros(), z() * PI);
        let forward = turning.at(after(0.5)).body_to_ecef * x();
        assert_close(forward, z(), 1e-9);
        let back = turning.at(after(-0.5)).body_to_ecef * x();
        assert_close(back, z() * -1.0, 1e-9);
    }

    /// Around a 600 m circle at 60 m/s, predicting only a straight line.
    #[test]
    fn test_a_turning_aircraft_is_followed_for_30_ms() {
        let (radius, rate) = (600.0, 0.1);
        let exact = |t: f64| {
            let (sin, cos) = (rate * t).sin_cos();
            VehicleState {
                pos_ecef: x() * (radius * cos) + y() * (radius * sin),
                body_to_ecef: Quat::from_axis_angle(z(), rate * t),
            }
        };
        let aircraft = Motion {
            time: START,
            state: exact(0.0),
            vel_ecef: y() * (radius * rate),
            rate_body: z() * rate,
        };
        let (ahead, exact) = (aircraft.at(after(0.03)), exact(0.03));
        assert_close(ahead.pos_ecef, exact.pos_ecef, 3e-3);
        assert_close(ahead.body_to_ecef * x(), exact.body_to_ecef * x(), 1e-9);
    }

    #[test]
    fn test_zero_quaternion_is_not_valid_motion() {
        let mut bad = motion(V3::zeros(), V3::zeros());
        bad.state.body_to_ecef = Quat::new(0.0, 0.0, 0.0, 0.0);
        assert!(!bad.is_finite());
    }
}
