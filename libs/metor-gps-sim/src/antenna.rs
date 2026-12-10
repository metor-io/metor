//! The receiver's antenna.

use std::f64::consts::PI;

use crate::V3;
use crate::vehicle::VehicleState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AntennaError {
    #[error("the boresight has no direction")]
    NoBoresight,
    #[error("a gain pattern needs angles that start at zero and increase to at most π")]
    Angles,
    #[error("a gain pattern has a gain that is not finite")]
    Gain,
}

/// Where an antenna is, and how well it hears each direction.
#[derive(Clone, Debug)]
pub struct Antenna {
    /// From the vehicle's origin, in its body frame (m).
    lever_arm: V3,
    /// A unit vector in the body frame.
    boresight: V3,
    gain: GainPattern,
}

impl Antenna {
    pub fn new(lever_arm: V3, boresight: V3, gain: GainPattern) -> Result<Self, AntennaError> {
        let length: f64 = boresight.norm().into_buf();
        if !length.is_normal() {
            return Err(AntennaError::NoBoresight);
        }
        Ok(Self {
            lever_arm,
            boresight: boresight.normalize(),
            gain,
        })
    }

    /// An antenna at the vehicle's origin that hears every direction alike.
    pub fn isotropic() -> Self {
        Self {
            lever_arm: V3::from_buf([0.0; 3]),
            boresight: V3::from_buf([0.0, 0.0, 1.0]),
            gain: GainPattern(vec![(0.0, 0.0), (PI, 0.0)]),
        }
    }

    /// The antenna when the vehicle is at `state`.
    pub(crate) fn pose(&self, state: &VehicleState) -> Pose {
        let turn = |v: V3| state.body_to_ecef * v;
        Pose {
            pos: state.pos_ecef + turn(self.lever_arm),
            boresight: turn(self.boresight),
        }
    }

    /// The gain (dBi) along `line`, or none if it is blocked.
    pub(crate) fn gain(&self, pose: &Pose, line: &V3) -> Option<f64> {
        let length: f64 = line.norm().into_buf();
        let along: f64 = pose.boresight.dot(line).into_buf();
        self.gain.at((along / length).clamp(-1.0, 1.0).acos())
    }
}

/// An antenna at one time, in the Earth-fixed frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pose {
    pub pos: V3,
    boresight: V3,
}

/// Gain (dBi) by angle (rad) off boresight. There is no signal past the last
/// angle.
#[derive(Clone, Debug)]
pub struct GainPattern(Vec<(f64, f64)>);

impl GainPattern {
    pub fn new(points: Vec<(f64, f64)>) -> Result<Self, AntennaError> {
        let starts_at_zero = points.first().is_some_and(|(angle, _)| *angle == 0.0);
        let ends_by_pi = points.last().is_some_and(|(angle, _)| *angle <= PI);
        let increases = points.is_sorted_by(|(a, _), (b, _)| a < b);
        if !(starts_at_zero && ends_by_pi && increases) {
            return Err(AntennaError::Angles);
        }
        if points.iter().any(|(_, gain)| !gain.is_finite()) {
            return Err(AntennaError::Gain);
        }
        Ok(Self(points))
    }

    fn at(&self, angle: f64) -> Option<f64> {
        let next = self.0.iter().position(|(a, _)| angle <= *a)?;
        let (a1, gain1) = self.0[next];
        let (a0, gain0) = self.0[next.saturating_sub(1)];
        let part = if a1 > a0 {
            (angle - a0) / (a1 - a0)
        } else {
            0.0
        };
        Some(gain0 + (gain1 - gain0) * part)
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::Quat;

    fn v3(v: [f64; 3]) -> V3 {
        V3::from_buf(v)
    }

    fn hemisphere() -> GainPattern {
        GainPattern::new(vec![(0.0, 4.0), (FRAC_PI_2, -6.0)]).unwrap()
    }

    fn turned(axis: [f64; 3], angle: f64) -> VehicleState {
        VehicleState {
            pos_ecef: v3([10.0, 20.0, 30.0]),
            body_to_ecef: Quat::from_axis_angle(v3(axis), angle),
        }
    }

    #[test]
    fn test_lever_arm_turns_with_the_vehicle() {
        let antenna = Antenna::new(v3([1.0, 2.0, 3.0]), v3([0.0, 0.0, 1.0]), hemisphere());
        let antenna = antenna.unwrap();
        let cases = [
            ([1.0, 0.0, 0.0], [11.0, 17.0, 32.0]),
            ([0.0, 1.0, 0.0], [13.0, 22.0, 29.0]),
            ([0.0, 0.0, 1.0], [8.0, 21.0, 33.0]),
        ];
        for (axis, expected) in cases {
            let pos = antenna.pose(&turned(axis, FRAC_PI_2)).pos.into_buf();
            for (found, expected) in pos.into_iter().zip(expected) {
                assert_abs_diff_eq!(found, expected, epsilon = 1e-12);
            }
        }
    }

    #[test]
    fn test_boresight_turns_with_the_vehicle() {
        let antenna = Antenna::new(v3([0.0; 3]), v3([0.0, 0.0, 5.0]), hemisphere()).unwrap();
        let gain = |axis, angle, line| antenna.gain(&antenna.pose(&turned(axis, angle)), &v3(line));
        let up = [0.0, 0.0, 2e7];
        assert_abs_diff_eq!(gain([1.0, 0.0, 0.0], 0.0, up).unwrap(), 4.0);
        assert_eq!(gain([1.0, 0.0, 0.0], PI, up), None);
        // A quarter turn about x tips the top of the vehicle toward -y.
        let side = gain([1.0, 0.0, 0.0], FRAC_PI_2, [0.0, -2e7, 0.0]).unwrap();
        assert_abs_diff_eq!(side, 4.0, epsilon = 1e-6);
        assert_eq!(gain([1.0, 0.0, 0.0], FRAC_PI_2, [0.0, 2e7, 0.0]), None);
    }

    #[test]
    fn test_gain_is_interpolated() {
        let gain = hemisphere();
        assert_eq!(gain.at(0.0), Some(4.0));
        assert_abs_diff_eq!(gain.at(FRAC_PI_2 / 2.0).unwrap(), -1.0);
        assert_eq!(gain.at(FRAC_PI_2), Some(-6.0));
    }

    #[test]
    fn test_gain_stops_at_the_last_angle() {
        assert!(hemisphere().at(89f64.to_radians()).is_some());
        assert_eq!(hemisphere().at(91f64.to_radians()), None);
        assert_eq!(GainPattern::new(vec![(0.0, 1.0)]).unwrap().at(0.1), None);
    }

    #[test]
    fn test_isotropic_hears_everything() {
        let antenna = Antenna::isotropic();
        let pose = antenna.pose(&turned([1.0, 2.0, 3.0], 0.7));
        for line in [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]] {
            assert_eq!(antenna.gain(&pose, &v3(line)), Some(0.0));
        }
    }

    #[test]
    fn test_bad_antennas_are_refused() {
        let antenna = Antenna::new(v3([0.0; 3]), v3([0.0; 3]), hemisphere());
        assert_eq!(antenna.err(), Some(AntennaError::NoBoresight));

        let error = |points: &[(f64, f64)]| GainPattern::new(points.to_vec()).err();
        assert_eq!(error(&[]), Some(AntennaError::Angles));
        assert_eq!(error(&[(0.1, 0.0)]), Some(AntennaError::Angles));
        assert_eq!(error(&[(0.0, 0.0), (0.0, 1.0)]), Some(AntennaError::Angles));
        assert_eq!(error(&[(0.0, 0.0), (4.0, 1.0)]), Some(AntennaError::Angles));
        assert_eq!(error(&[(0.0, f64::NAN)]), Some(AntennaError::Gain));
    }
}
