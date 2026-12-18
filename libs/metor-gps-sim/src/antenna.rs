//! Receiver antenna mounting geometry and off-boresight gain pattern.

use std::f64::consts::PI;

use crate::Vec3;
use crate::vehicle::VehicleState;

/// Validation error for [`GainPattern::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum GainPatternError {
    /// Angles must be strictly increasing, start at `0.0` rad, and not exceed `π` rad.
    #[error("a gain pattern needs angles that start at zero and increase to at most π")]
    InvalidAngles,
    /// One or more gain entries are `NaN` or infinite.
    #[error("a gain pattern has a gain that is not finite")]
    NonFiniteGain,
}

/// Validation error for [`Antenna::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum AntennaError {
    /// Boresight vector is zero, subnormal, or non-finite.
    #[error("the boresight has no direction")]
    InvalidBoresight,
    /// Lever arm vector contains `NaN` or infinite components.
    #[error("the lever arm is not finite")]
    NonFiniteLeverArm,
    /// The supplied gain pattern was invalid.
    #[error(transparent)]
    GainPattern(#[from] GainPatternError),
}

/// One sample of an axisymmetric antenna gain pattern.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainPoint {
    /// Off-boresight angle in radians (`0.0..=π`).
    pub off_boresight_rad: f64,
    /// Antenna gain at this angle in dBi.
    pub gain_dbi: f64,
}

impl GainPoint {
    /// Creates a gain sample with `off_boresight_rad` in radians and `gain_dbi` in dBi.
    #[must_use]
    pub const fn new(off_boresight_rad: f64, gain_dbi: f64) -> Self {
        Self {
            off_boresight_rad,
            gain_dbi,
        }
    }

    /// Creates a gain sample from degrees off boresight and dBi.
    #[must_use]
    pub fn from_degrees(off_boresight_deg: f64, gain_dbi: f64) -> Self {
        Self {
            off_boresight_rad: off_boresight_deg.to_radians(),
            gain_dbi,
        }
    }
}

/// Receiver antenna position, orientation, and gain pattern in the vehicle body frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Antenna {
    /// Offset from vehicle origin in body frame (m).
    lever_arm: Vec3,
    /// Unit boresight vector in body frame.
    boresight: Vec3,
    gain: GainPattern,
}

impl Default for Antenna {
    fn default() -> Self {
        Self::isotropic()
    }
}

impl Antenna {
    /// Validates and constructs an [`Antenna`] in the vehicle body frame.
    ///
    /// # Errors
    ///
    /// Returns [`AntennaError::NonFiniteLeverArm`] if `lever_arm` contains non-finite values,
    /// or [`AntennaError::InvalidBoresight`] if `boresight` is zero or non-finite.
    pub fn new(lever_arm: Vec3, boresight: Vec3, gain: GainPattern) -> Result<Self, AntennaError> {
        if !lever_arm.into_buf().iter().all(|v| v.is_finite()) {
            return Err(AntennaError::NonFiniteLeverArm);
        }
        let length: f64 = boresight.norm().into_buf();
        if !length.is_normal() {
            return Err(AntennaError::InvalidBoresight);
        }
        Ok(Self {
            lever_arm,
            boresight: boresight.normalize(),
            gain,
        })
    }

    /// Returns an isotropic 0 dBi antenna located at the vehicle origin.
    #[must_use]
    pub fn isotropic() -> Self {
        Self {
            lever_arm: Vec3::from_buf([0.0; 3]),
            boresight: Vec3::from_buf([0.0, 0.0, 1.0]),
            gain: GainPattern(vec![
                GainPoint::new(0.0, 0.0),
                GainPoint::new(PI, 0.0),
            ]),
        }
    }

    /// Antenna lever arm in the vehicle body frame (m).
    #[must_use]
    pub const fn lever_arm(&self) -> Vec3 {
        self.lever_arm
    }

    /// Unit boresight vector in the vehicle body frame.
    #[must_use]
    pub const fn boresight(&self) -> Vec3 {
        self.boresight
    }

    /// Reference to the antenna's [`GainPattern`].
    #[must_use]
    pub const fn gain_pattern(&self) -> &GainPattern {
        &self.gain
    }

    /// Transforms this antenna into the Earth-fixed frame for `state`.
    pub(crate) fn pose(&self, state: &VehicleState) -> AntennaPose {
        let rotate = |v: Vec3| state.body_to_ecef * v;
        AntennaPose {
            position_ecef: state.pos_ecef + rotate(self.lever_arm),
            boresight_ecef: rotate(self.boresight),
        }
    }

    /// Returns the antenna gain (dBi) along `line_of_sight_ecef`, or `None` if blocked past
    /// the pattern's cutoff angle.
    pub(crate) fn gain_along(&self, pose: &AntennaPose, line_of_sight_ecef: Vec3) -> Option<f64> {
        let length: f64 = line_of_sight_ecef.norm().into_buf();
        let along: f64 = pose.boresight_ecef.dot(&line_of_sight_ecef).into_buf();
        self.gain
            .gain_at((along / length).clamp(-1.0, 1.0).acos())
    }
}

/// Antenna position and unit boresight vector in ECEF at one instant.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AntennaPose {
    pub position_ecef: Vec3,
    boresight_ecef: Vec3,
}

/// Piecewise-linear antenna gain (dBi) by off-boresight angle (rad).
///
/// Signals beyond the final tabulated angle are completely occluded (`None`).
#[derive(Clone, Debug, PartialEq)]
pub struct GainPattern(Vec<GainPoint>);

impl GainPattern {
    /// Validates and constructs a [`GainPattern`] from off-boresight [`GainPoint`] samples.
    ///
    /// # Errors
    ///
    /// Returns [`GainPatternError::InvalidAngles`] if `points` is empty, does not start at
    /// `0.0` rad, exceeds `π` rad, or is not strictly increasing in angle. Returns
    /// [`GainPatternError::NonFiniteGain`] if any gain value is non-finite.
    pub fn new(points: impl IntoIterator<Item = GainPoint>) -> Result<Self, GainPatternError> {
        let points: Vec<GainPoint> = points.into_iter().collect();
        let starts_at_zero = points
            .first()
            .is_some_and(|p| p.off_boresight_rad == 0.0);
        let ends_by_pi = points
            .last()
            .is_some_and(|p| p.off_boresight_rad <= PI);
        let strictly_increasing = points
            .is_sorted_by(|a, b| a.off_boresight_rad < b.off_boresight_rad);
        if !(starts_at_zero && ends_by_pi && strictly_increasing) {
            return Err(GainPatternError::InvalidAngles);
        }
        if points.iter().any(|p| !p.gain_dbi.is_finite()) {
            return Err(GainPatternError::NonFiniteGain);
        }
        Ok(Self(points))
    }

    /// Returns the tabulated [`GainPoint`] samples in ascending angle order.
    #[must_use]
    pub fn points(&self) -> &[GainPoint] {
        &self.0
    }

    /// Interpolates the gain (dBi) at `off_boresight_rad`, returning `None` past the cutoff.
    #[must_use]
    pub fn gain_at(&self, off_boresight_rad: f64) -> Option<f64> {
        let next = self
            .0
            .iter()
            .position(|p| off_boresight_rad <= p.off_boresight_rad)?;
        let p1 = self.0[next];
        let p0 = self.0[next.saturating_sub(1)];
        let t = if p1.off_boresight_rad > p0.off_boresight_rad {
            (off_boresight_rad - p0.off_boresight_rad)
                / (p1.off_boresight_rad - p0.off_boresight_rad)
        } else {
            0.0
        };
        Some(p0.gain_dbi + (p1.gain_dbi - p0.gain_dbi) * t)
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::Quaternion;

    fn v3(v: [f64; 3]) -> Vec3 {
        Vec3::from_buf(v)
    }

    fn hemisphere() -> GainPattern {
        GainPattern::new([GainPoint::new(0.0, 4.0), GainPoint::new(FRAC_PI_2, -6.0)]).unwrap()
    }

    fn turned(axis: [f64; 3], angle: f64) -> VehicleState {
        VehicleState::new(
            v3([10.0, 20.0, 30.0]),
            Quaternion::from_axis_angle(v3(axis), angle),
        )
    }

    #[test]
    fn test_lever_arm_turns_with_the_vehicle() {
        let antenna = Antenna::new(v3([1.0, 2.0, 3.0]), v3([0.0, 0.0, 1.0]), hemisphere()).unwrap();
        let cases = [
            ([1.0, 0.0, 0.0], [11.0, 17.0, 32.0]),
            ([0.0, 1.0, 0.0], [13.0, 22.0, 29.0]),
            ([0.0, 0.0, 1.0], [8.0, 21.0, 33.0]),
        ];
        for (axis, expected) in cases {
            let pos = antenna.pose(&turned(axis, FRAC_PI_2)).position_ecef.into_buf();
            for (found, expected) in pos.into_iter().zip(expected) {
                assert_abs_diff_eq!(found, expected, epsilon = 1e-12);
            }
        }
    }

    #[test]
    fn test_boresight_turns_with_the_vehicle() {
        let antenna = Antenna::new(v3([0.0; 3]), v3([0.0, 0.0, 5.0]), hemisphere()).unwrap();
        let gain = |axis, angle, line| {
            antenna.gain_along(&antenna.pose(&turned(axis, angle)), v3(line))
        };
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
        assert_eq!(gain.gain_at(0.0), Some(4.0));
        assert_abs_diff_eq!(gain.gain_at(FRAC_PI_2 / 2.0).unwrap(), -1.0);
        assert_eq!(gain.gain_at(FRAC_PI_2), Some(-6.0));
    }

    #[test]
    fn test_gain_stops_at_the_last_angle() {
        assert!(hemisphere().gain_at(89f64.to_radians()).is_some());
        assert_eq!(hemisphere().gain_at(91f64.to_radians()), None);
        assert_eq!(
            GainPattern::new([GainPoint::new(0.0, 1.0)])
                .unwrap()
                .gain_at(0.1),
            None
        );
    }

    #[test]
    fn test_isotropic_hears_everything() {
        let antenna = Antenna::isotropic();
        let pose = antenna.pose(&turned([1.0, 2.0, 3.0], 0.7));
        for line in [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]] {
            assert_eq!(antenna.gain_along(&pose, v3(line)), Some(0.0));
        }
    }

    #[test]
    fn test_bad_antennas_are_refused() {
        let antenna = Antenna::new(v3([0.0; 3]), v3([0.0; 3]), hemisphere());
        assert_eq!(antenna.err(), Some(AntennaError::InvalidBoresight));
        let bad_arm = Antenna::new(v3([f64::NAN, 0.0, 0.0]), v3([0.0, 0.0, 1.0]), hemisphere());
        assert_eq!(bad_arm.err(), Some(AntennaError::NonFiniteLeverArm));

        let error = |points: &[(f64, f64)]| {
            GainPattern::new(points.iter().map(|&(a, g)| GainPoint::new(a, g))).err()
        };
        assert_eq!(error(&[]), Some(GainPatternError::InvalidAngles));
        assert_eq!(error(&[(0.1, 0.0)]), Some(GainPatternError::InvalidAngles));
        assert_eq!(
            error(&[(0.0, 0.0), (0.0, 1.0)]),
            Some(GainPatternError::InvalidAngles)
        );
        assert_eq!(
            error(&[(0.0, 0.0), (4.0, 1.0)]),
            Some(GainPatternError::InvalidAngles)
        );
        assert_eq!(
            error(&[(0.0, f64::NAN)]),
            Some(GainPatternError::NonFiniteGain)
        );
    }
}
