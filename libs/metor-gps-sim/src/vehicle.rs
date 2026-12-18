//! Vehicle position, attitude, and constant-velocity/rate kinematic extrapolation.

use metor_sdr::timebase::WallTime;

use crate::{Quaternion, Vec3};

/// Instantaneous vehicle position and attitude in ECEF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleState {
    /// Earth-fixed position (m).
    pub pos_ecef: Vec3,
    /// Rotation from vehicle body frame to ECEF.
    pub body_to_ecef: Quaternion,
}

impl VehicleState {
    /// Creates a [`VehicleState`] from an ECEF position (m) and body-to-ECEF attitude.
    #[must_use]
    pub const fn new(pos_ecef: Vec3, body_to_ecef: Quaternion) -> Self {
        Self {
            pos_ecef,
            body_to_ecef,
        }
    }

    /// Creates a [`VehicleState`] at `pos_ecef` with identity attitude.
    #[must_use]
    pub fn stationary(pos_ecef: Vec3) -> Self {
        Self {
            pos_ecef,
            body_to_ecef: Quaternion::identity(),
        }
    }

    /// Returns `true` if all components are finite and the attitude quaternion has non-zero norm.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let quat_parts = self.body_to_ecef.0.into_buf();
        let quat_norm_sq: f64 = quat_parts.iter().map(|c| c * c).sum();
        self.pos_ecef
            .into_buf()
            .into_iter()
            .chain(quat_parts)
            .all(f64::is_finite)
            && quat_norm_sq.is_normal()
    }
}

/// Vehicle pose together with linear velocity and body angular rate at a wall-clock instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Host wall-clock timestamp when this state was sampled.
    pub time: WallTime,
    /// Position and attitude at [`Self::time`].
    pub state: VehicleState,
    /// Earth-fixed linear velocity (m/s).
    pub vel_ecef: Vec3,
    /// Body angular velocity relative to ECEF, expressed in body axes (rad/s).
    pub rate_body: Vec3,
}

impl Motion {
    /// Returns `true` if every vector/quaternion element is finite and the attitude quaternion
    /// has a normal (non-zero, finite) squared norm.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.state.is_valid()
            && [self.vel_ecef, self.rate_body]
                .into_iter()
                .flat_map(Vec3::into_buf)
                .all(f64::is_finite)
    }

    /// Extrapolates the vehicle's [`VehicleState`] to `time` assuming constant velocity and
    /// constant body angular rate.
    #[must_use]
    pub fn state_at(&self, time: WallTime) -> VehicleState {
        // Compute integer nanosecond difference in i128 to prevent overflow before converting.
        let delta_nanos = i128::from(time.as_nanos()) - i128::from(self.time.as_nanos());
        let seconds = delta_nanos as f64 * 1e-9;
        VehicleState {
            pos_ecef: self.state.pos_ecef + self.vel_ecef * seconds,
            body_to_ecef: self.state.body_to_ecef * rotate_by_rate(self.rate_body, seconds),
        }
    }
}

/// Incremental rotation quaternion for turning at `rate_rad_s` (rad/s) over `seconds`.
fn rotate_by_rate(rate_rad_s: Vec3, seconds: f64) -> Quaternion {
    let speed: f64 = rate_rad_s.norm().into_buf();
    if !speed.is_normal() {
        return Quaternion::identity();
    }
    Quaternion::from_axis_angle(rate_rad_s.normalize(), speed * seconds)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_2, PI};

    use approx::assert_abs_diff_eq;

    use super::*;

    const START: WallTime = WallTime::from_nanos(1_700_000_000_000_000_000);

    fn x() -> Vec3 {
        Vec3::from_buf([1.0, 0.0, 0.0])
    }

    fn y() -> Vec3 {
        Vec3::from_buf([0.0, 1.0, 0.0])
    }

    fn z() -> Vec3 {
        Vec3::from_buf([0.0, 0.0, 1.0])
    }

    fn after(seconds: f64) -> WallTime {
        START.saturating_add_nanos((seconds * 1e9) as i64)
    }

    fn motion(vel_ecef: Vec3, rate_body: Vec3) -> Motion {
        let state = VehicleState::new(
            Vec3::from_buf([6.4e6, 0.0, 0.0]),
            Quaternion::from_axis_angle(x(), FRAC_PI_2),
        );
        Motion {
            time: START,
            state,
            vel_ecef,
            rate_body,
        }
    }

    fn assert_close(a: Vec3, b: Vec3, epsilon: f64) {
        for (a, b) in a.into_buf().into_iter().zip(b.into_buf()) {
            assert_abs_diff_eq!(a, b, epsilon = epsilon);
        }
    }

    #[test]
    fn test_a_still_vehicle_stays_put() {
        let still = motion(Vec3::zeros(), Vec3::zeros());
        for seconds in [-0.03, 0.0, 0.03, 3600.0] {
            let state = still.state_at(after(seconds));
            assert_close(state.pos_ecef, still.state.pos_ecef, 0.0);
            assert_eq!(state.body_to_ecef, still.state.body_to_ecef);
        }
    }

    #[test]
    fn test_a_straight_line_is_followed_both_ways() {
        let moving = motion(Vec3::from_buf([0.0, 300.0, -7_600.0]), Vec3::zeros());
        for seconds in [-0.03, 0.03] {
            let exact = Vec3::from_buf([6.4e6, 300.0 * seconds, -7_600.0 * seconds]);
            assert_close(moving.state_at(after(seconds)).pos_ecef, exact, 1e-4);
        }
    }

    /// The body is rolled onto its side, so turning about its z takes its x
    /// toward its own y, which points along the Earth's z.
    #[test]
    fn test_the_body_turns_on_its_own_axes() {
        let turning = motion(Vec3::zeros(), z() * PI);
        let forward = turning.state_at(after(0.5)).body_to_ecef * x();
        assert_close(forward, z(), 1e-9);
        let back = turning.state_at(after(-0.5)).body_to_ecef * x();
        assert_close(back, z() * -1.0, 1e-9);
    }

    /// Around a 600 m circle at 60 m/s, predicting only a straight line.
    #[test]
    fn test_a_turning_aircraft_is_followed_for_30_ms() {
        let (radius, rate) = (600.0, 0.1);
        let exact = |t: f64| {
            let (sin, cos) = (rate * t).sin_cos();
            VehicleState::new(
                x() * (radius * cos) + y() * (radius * sin),
                Quaternion::from_axis_angle(z(), rate * t),
            )
        };
        let aircraft = Motion {
            time: START,
            state: exact(0.0),
            vel_ecef: y() * (radius * rate),
            rate_body: z() * rate,
        };
        let (ahead, exact) = (aircraft.state_at(after(0.03)), exact(0.03));
        assert_close(ahead.pos_ecef, exact.pos_ecef, 3e-3);
        assert_close(ahead.body_to_ecef * x(), exact.body_to_ecef * x(), 1e-9);
    }

    #[test]
    fn test_zero_quaternion_is_not_valid_motion() {
        let mut bad = motion(Vec3::zeros(), Vec3::zeros());
        bad.state.body_to_ecef = Quaternion::new(0.0, 0.0, 0.0, 0.0);
        assert!(!bad.is_valid());
    }
}
