//! How strong a signal the radio sends.

/// The most the radio gives (dBm) at full scale and full gain.
const FULL_SCALE: f64 = 20.0;
/// The radio's full gain (dB).
const FULL_GAIN: f64 = 89.75;
/// How far (dB) a block may be above the signal's level.
const HEADROOM: f64 = 3.0;
/// The least attenuation (dB) that protects a receiver from full power.
pub const LEAST_ATTENUATION: f64 = 30.0;
/// The most a receiver may be sent (dBm).
pub const GREATEST_LEVEL: f64 = -80.0;

/// What is between the radio and the receiver, and what should reach it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerPlan {
    /// The attenuators fitted (dB).
    pub attenuation: f64,
    /// The signal wanted at the receiver (dBm).
    pub level: f64,
    /// The signal's mean power against full scale (dBFS).
    pub signal: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum PowerError {
    #[error("the attenuation must be at least {LEAST_ATTENUATION} dB, not {0}")]
    Attenuation(f64),
    #[error("the level must be at most {GREATEST_LEVEL} dBm, not {0}")]
    Level(f64),
    #[error("the signal must be below full scale, not {0} dBFS")]
    Signal(f64),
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
        if !(self.signal.is_finite() && self.signal < -HEADROOM) {
            return Err(PowerError::Signal(self.signal));
        }
        let gain = self.level + self.attenuation + FULL_GAIN - FULL_SCALE - self.signal;
        if !(0.0..=FULL_GAIN).contains(&gain) {
            return Err(PowerError::Gain(gain));
        }
        Ok(gain)
    }

    /// The most a block's mean power may be (dBFS).
    pub fn loudest(&self) -> f64 {
        self.signal + HEADROOM
    }
}

/// The mean power of `iq` against full scale (dBFS).
pub fn dbfs(iq: &[crate::Iq16]) -> f64 {
    let sum: f64 = iq
        .iter()
        .map(|s| f64::from(s.i).powi(2) + f64::from(s.q).powi(2))
        .sum();
    let mean = sum / iq.len().max(1) as f64;
    10.0 * (mean / 32_768f64.powi(2)).log10()
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::Iq16;

    /// The GPS engine's noise.
    const NOISE: f64 = -21.3;

    fn gain(attenuation: f64, level: f64) -> Result<f64, PowerError> {
        let signal = NOISE;
        PowerPlan {
            attenuation,
            level,
            signal,
        }
        .gain()
    }

    #[test]
    fn test_gain_makes_up_the_attenuation() {
        assert_abs_diff_eq!(gain(30.0, -85.0).unwrap(), 36.05, epsilon = 1e-9);
        assert_abs_diff_eq!(gain(60.0, -85.0).unwrap(), 66.05, epsilon = 1e-9);
        assert!(gain(LEAST_ATTENUATION, GREATEST_LEVEL).is_ok());
    }

    #[test]
    fn test_a_quieter_signal_needs_more_gain() {
        let plan = |signal| PowerPlan {
            attenuation: 30.0,
            level: -85.0,
            signal,
        };
        let louder = plan(-20.0).gain().unwrap();
        assert_abs_diff_eq!(plan(-30.0).gain().unwrap(), louder + 10.0, epsilon = 1e-9);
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
        for signal in [-2.9, 0.0, f64::NAN, f64::NEG_INFINITY] {
            let plan = PowerPlan {
                attenuation: 30.0,
                level: -85.0,
                signal,
            };
            assert!(matches!(plan.gain(), Err(PowerError::Signal(_))));
        }
    }

    #[test]
    fn test_gain_the_radio_lacks_is_refused() {
        assert!(matches!(gain(90.0, -85.0), Err(PowerError::Gain(_))));
        assert!(matches!(gain(30.0, -130.0), Err(PowerError::Gain(_))));
    }

    #[test]
    fn test_power_is_measured_against_full_scale() {
        let full = [Iq16 { i: 32_767, q: 0 }; 4];
        assert_abs_diff_eq!(dbfs(&full), 0.0, epsilon = 0.01);
        let tenth = [Iq16 { i: 3_277, q: 0 }; 4];
        assert_abs_diff_eq!(dbfs(&tenth), -20.0, epsilon = 0.01);
        assert_eq!(dbfs(&[Iq16::default(); 4]), f64::NEG_INFINITY);
        assert_eq!(dbfs(&[]), f64::NEG_INFINITY);
    }
}
