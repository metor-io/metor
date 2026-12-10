//! How strong a signal the radio sends.

/// The most the radio gives (dBm) at full scale and full gain.
const FULL_SCALE: f64 = 20.0;
/// The radio's full gain (dB).
const FULL_GAIN: f64 = 89.75;
/// The engine's noise, against full scale (dB).
const NOISE: f64 = -21.3;
/// The least attenuation (dB) that protects a receiver from full power.
pub const LEAST_ATTENUATION: f64 = 30.0;
/// The most a receiver may be sent (dBm).
pub const GREATEST_LEVEL: f64 = -80.0;

/// What is between the radio and the receiver, and what should reach it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerPlan {
    /// The attenuators fitted (dB).
    pub attenuation: f64,
    /// The noise wanted at the receiver (dBm).
    pub level: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum PowerError {
    #[error("the attenuation must be at least {LEAST_ATTENUATION} dB, not {0}")]
    Attenuation(f64),
    #[error("the level must be at most {GREATEST_LEVEL} dBm, not {0}")]
    Level(f64),
    #[error("the radio would need a gain of {0} dB, and has 0 to {FULL_GAIN}")]
    Gain(f64),
}

impl PowerPlan {
    /// The radio's gain (dB).
    pub fn gain(&self) -> Result<f64, PowerError> {
        if !(self.attenuation.is_finite() && self.attenuation >= LEAST_ATTENUATION) {
            return Err(PowerError::Attenuation(self.attenuation));
        }
        if !(self.level.is_finite() && self.level <= GREATEST_LEVEL) {
            return Err(PowerError::Level(self.level));
        }
        let gain = self.level + self.attenuation + FULL_GAIN - FULL_SCALE - NOISE;
        if !(0.0..=FULL_GAIN).contains(&gain) {
            return Err(PowerError::Gain(gain));
        }
        Ok(gain)
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::noise::DEVIATION;

    fn gain(attenuation: f64, level: f64) -> Result<f64, PowerError> {
        PowerPlan { attenuation, level }.gain()
    }

    #[test]
    fn test_noise_matches_the_engine() {
        let amplitude = f64::from(DEVIATION) * 2f64.sqrt();
        let against_full_scale = 20.0 * (amplitude / 32_768.0).log10();
        assert_abs_diff_eq!(NOISE, against_full_scale, epsilon = 0.05);
    }

    #[test]
    fn test_gain_makes_up_the_attenuation() {
        assert_abs_diff_eq!(gain(30.0, -85.0).unwrap(), 36.05, epsilon = 1e-9);
        assert_abs_diff_eq!(gain(60.0, -85.0).unwrap(), 66.05, epsilon = 1e-9);
        assert!(gain(LEAST_ATTENUATION, GREATEST_LEVEL).is_ok());
    }

    #[test]
    fn test_unsafe_plans_are_refused() {
        for attenuation in [29.9, 0.0, -30.0, f64::NAN, f64::INFINITY] {
            let error = gain(attenuation, -85.0).unwrap_err();
            assert!(matches!(error, PowerError::Attenuation(_)), "{error}");
        }
        for level in [-79.9, 0.0, f64::NAN, f64::NEG_INFINITY] {
            let error = gain(30.0, level).unwrap_err();
            assert!(matches!(error, PowerError::Level(_)), "{error}");
        }
    }

    #[test]
    fn test_gain_the_radio_lacks_is_refused() {
        assert!(matches!(gain(90.0, -85.0), Err(PowerError::Gain(_))));
        assert!(matches!(gain(30.0, -130.0), Err(PowerError::Gain(_))));
    }
}
