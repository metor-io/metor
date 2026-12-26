//! RF power capping and gain calculation.

use std::fmt;

/// Maximum transmitter output power at full digital scale and full gain (dBm).
const FULL_SCALE_DBM: f64 = 20.0;
/// Maximum transmitter gain (dB).
const FULL_GAIN_DB: f64 = 89.75;
/// Headroom allowed above nominal block power before muting (dB).
const HEADROOM_DB: f64 = 3.0;
/// Minimum inline attenuation required to protect a receiver from full TX power (dB).
pub const MIN_ATTENUATION_DB: f64 = 30.0;
/// Maximum allowed signal power at the receiver input (dBm).
pub const MAX_LEVEL_DBM: f64 = -80.0;

/// Relative power ratio or attenuation/gain in decibels (dB).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Db(pub f64);

impl Db {
    /// Returns the raw value in dB.
    #[must_use]
    pub const fn as_f64(self) -> f64 {
        self.0
    }
}

impl fmt::Display for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} dB", self.0)
    }
}

/// Absolute RF power level in dBm (decibels relative to 1 mW).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Dbm(pub f64);

impl Dbm {
    /// Returns the raw value in dBm.
    #[must_use]
    pub const fn as_f64(self) -> f64 {
        self.0
    }
}

impl fmt::Display for Dbm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} dBm", self.0)
    }
}

/// Digital baseband power level relative to full scale (dBFS).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Dbfs(pub f64);

impl Dbfs {
    /// Returns the raw value in dBFS.
    #[must_use]
    pub const fn as_f64(self) -> f64 {
        self.0
    }
}

impl fmt::Display for Dbfs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} dBFS", self.0)
    }
}

/// A validated RF link budget describing attenuation, target receiver level, and digital signal level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerPlan {
    attenuation: Db,
    level: Dbm,
    signal: Dbfs,
    gain: Db,
}

/// Why a [`PowerPlan`] is unsafe or outside the radio's gain range.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum PowerError {
    #[error("the attenuation must be at least {MIN_ATTENUATION_DB} dB, not {0} dB")]
    InsufficientAttenuation(f64),
    #[error("the level must be at most {MAX_LEVEL_DBM} dBm, not {0} dBm")]
    LevelTooHigh(f64),
    #[error("the signal must be at least {HEADROOM_DB} dB below full scale, not {0} dBFS")]
    SignalTooLoud(f64),
    #[error("the radio would need a gain of {0} dB, and has 0 to {FULL_GAIN_DB} dB")]
    GainOutOfRange(f64),
}

impl PowerPlan {
    /// Validates and constructs a power plan.
    ///
    /// # Errors
    ///
    /// Returns [`PowerError`] if `attenuation` is below [`MIN_ATTENUATION_DB`],
    /// `level` exceeds [`MAX_LEVEL_DBM`], `signal` does not leave at least 3 dB of
    /// headroom below full scale, or the required radio gain falls outside `0..=89.75 dB`.
    pub fn new(attenuation: Db, level: Dbm, signal: Dbfs) -> Result<Self, PowerError> {
        if !(attenuation.0.is_finite() && attenuation.0 >= MIN_ATTENUATION_DB) {
            return Err(PowerError::InsufficientAttenuation(attenuation.0));
        }
        if !(level.0.is_finite() && level.0 <= MAX_LEVEL_DBM) {
            return Err(PowerError::LevelTooHigh(level.0));
        }
        if !(signal.0.is_finite() && signal.0 < -HEADROOM_DB) {
            return Err(PowerError::SignalTooLoud(signal.0));
        }
        let gain_db = level.0 + attenuation.0 + FULL_GAIN_DB - FULL_SCALE_DBM - signal.0;
        if !(0.0..=FULL_GAIN_DB).contains(&gain_db) {
            return Err(PowerError::GainOutOfRange(gain_db));
        }
        Ok(Self {
            attenuation,
            level,
            signal,
            gain: Db(gain_db),
        })
    }

    /// Configured inline attenuation.
    #[must_use]
    pub const fn attenuation(&self) -> Db {
        self.attenuation
    }

    /// Target power level at the receiver input.
    #[must_use]
    pub const fn level(&self) -> Dbm {
        self.level
    }

    /// Nominal digital signal power relative to full scale.
    #[must_use]
    pub const fn signal(&self) -> Dbfs {
        self.signal
    }

    /// Computed transmitter gain required to achieve [`Self::level`].
    #[must_use]
    pub const fn gain(&self) -> Db {
        self.gain
    }

    /// Maximum mean power allowed for any single transmitted IQ block.
    #[must_use]
    pub const fn max_block_power(&self) -> Dbfs {
        Dbfs(self.signal.0 + HEADROOM_DB)
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;

    /// The GPS engine's nominal noise power (dBFS).
    const NOISE: Dbfs = Dbfs(-21.3);

    fn gain(attenuation: f64, level: f64) -> Result<f64, PowerError> {
        PowerPlan::new(Db(attenuation), Dbm(level), NOISE).map(|plan| plan.gain().as_f64())
    }

    #[test]
    fn test_gain_makes_up_the_attenuation() {
        assert_abs_diff_eq!(gain(30.0, -85.0).unwrap(), 36.05, epsilon = 1e-9);
        assert_abs_diff_eq!(gain(60.0, -85.0).unwrap(), 66.05, epsilon = 1e-9);
        assert!(gain(MIN_ATTENUATION_DB, MAX_LEVEL_DBM).is_ok());
    }

    #[test]
    fn test_a_quieter_signal_needs_more_gain() {
        let plan = |signal| PowerPlan::new(Db(30.0), Dbm(-85.0), Dbfs(signal)).unwrap();
        let louder = plan(-20.0).gain().as_f64();
        assert_abs_diff_eq!(plan(-30.0).gain().as_f64(), louder + 10.0, epsilon = 1e-9);
    }

    #[test]
    fn test_unsafe_plans_are_refused() {
        for attenuation in [29.9, 0.0, -30.0, f64::NAN, f64::INFINITY] {
            let error = gain(attenuation, -85.0).unwrap_err();
            assert!(
                matches!(error, PowerError::InsufficientAttenuation(_)),
                "{error}"
            );
        }
        for level in [-79.9, 0.0, f64::NAN, f64::NEG_INFINITY] {
            let error = gain(30.0, level).unwrap_err();
            assert!(matches!(error, PowerError::LevelTooHigh(_)), "{error}");
        }
        for signal in [-2.9, 0.0, f64::NAN, f64::NEG_INFINITY] {
            let error = PowerPlan::new(Db(30.0), Dbm(-85.0), Dbfs(signal)).unwrap_err();
            assert!(matches!(error, PowerError::SignalTooLoud(_)), "{error}");
        }
    }

    #[test]
    fn test_gain_the_radio_lacks_is_refused() {
        assert!(matches!(
            gain(90.0, -85.0),
            Err(PowerError::GainOutOfRange(_))
        ));
        assert!(matches!(
            gain(30.0, -130.0),
            Err(PowerError::GainOutOfRange(_))
        ));
    }
}
