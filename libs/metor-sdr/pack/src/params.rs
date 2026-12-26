//! Configuration parameters for the `radio` system.

use std::fmt;

use metor_sdr::power::{Db, Dbfs, Dbm, PowerError, PowerPlan};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Frequencies (Hz) a USRP B200 can tune to.
const TUNABLE_HZ: std::ops::RangeInclusive<f64> = 70e6..=6e9;
/// Receive gain range (dB) of a USRP B200.
const RECEIVE_GAIN_DB: std::ops::RangeInclusive<f64> = 0.0..=76.0;

/// Validation error for [`RadioParams`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum RadioParamsError {
    /// `frequency_hz` is non-finite or outside the tunable B200 range (`70 MHz..=6 GHz`).
    FrequencyOutOfRange(f64),
    /// `receive_gain_db` is non-finite or outside the B200 RX gain range (`0..=76 dB`).
    ReceiveGainOutOfRange(f64),
    /// The power budget failed [`PowerPlan`] safety validation.
    Power(PowerError),
}

impl From<PowerError> for RadioParamsError {
    fn from(error: PowerError) -> Self {
        Self::Power(error)
    }
}

impl fmt::Display for RadioParamsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrequencyOutOfRange(hz) => write!(
                f,
                "`frequency_hz` must be {} to {}, not {hz}",
                TUNABLE_HZ.start(),
                TUNABLE_HZ.end()
            ),
            Self::ReceiveGainOutOfRange(db) => write!(
                f,
                "`receive_gain_db` must be {} to {}, not {db}",
                RECEIVE_GAIN_DB.start(),
                RECEIVE_GAIN_DB.end()
            ),
            Self::Power(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for RadioParamsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Power(error) => Some(error),
            Self::FrequencyOutOfRange(_) | Self::ReceiveGainOutOfRange(_) => None,
        }
    }
}

/// Parameters configuring the `radio` fsw3 system.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct RadioParams {
    /// Carrier center frequency (Hz).
    pub frequency_hz: f64,
    /// Fixed inline attenuation fitted between radio and receiver (dB, at least 30).
    pub attenuation_db: f64,
    /// Target RF power level at the receiver input (dBm, at most -80).
    #[serde(default = "default_level_dbm")]
    pub level_dbm: f64,
    /// Nominal mean power of incoming IQ blocks (dBFS); blocks >3 dB above are rejected.
    pub signal_dbfs: f64,
    /// Optional USRP serial number (`None` selects any available B200).
    #[serde(default)]
    pub serial: Option<String>,
    /// Optional path to `libuhd.so` (`None` uses `METOR_UHD_LIB` or the system library).
    #[serde(default)]
    pub uhd_library: Option<String>,
    /// Whether to receive from the `RX2` port and publish received blocks on `received`.
    #[serde(default)]
    pub receive: bool,
    /// Receive gain on `RX2` (dB, `0..=76`).
    #[serde(default = "default_receive_gain_db")]
    pub receive_gain_db: f64,
}

fn default_level_dbm() -> f64 {
    -85.0
}

/// Puts -85 dBm roughly 35 dB below full scale on a B200.
fn default_receive_gain_db() -> f64 {
    60.0
}

impl RadioParams {
    /// Validates parameters and builds the corresponding [`PowerPlan`].
    ///
    /// # Errors
    ///
    /// Returns [`RadioParamsError`] if frequency, receive gain, or power budget values are invalid.
    pub fn validate(&self) -> Result<PowerPlan, RadioParamsError> {
        if !TUNABLE_HZ.contains(&self.frequency_hz) {
            return Err(RadioParamsError::FrequencyOutOfRange(self.frequency_hz));
        }
        if !RECEIVE_GAIN_DB.contains(&self.receive_gain_db) {
            return Err(RadioParamsError::ReceiveGainOutOfRange(
                self.receive_gain_db,
            ));
        }
        Ok(PowerPlan::new(
            Db(self.attenuation_db),
            Dbm(self.level_dbm),
            Dbfs(self.signal_dbfs),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{Value, from_value, json};

    use super::*;

    fn validate(changes: Value) -> Result<PowerPlan, RadioParamsError> {
        let mut params = json!({
            "frequency_hz": 1575.42e6,
            "attenuation_db": 30.0,
            "signal_dbfs": -21.3,
        });
        for (key, value) in changes.as_object().unwrap() {
            params[key] = value.clone();
        }
        from_value::<RadioParams>(params).unwrap().validate()
    }

    fn assert_refused(changes: Value, why: &str) {
        let error = validate(changes).err().unwrap().to_string();
        assert!(error.contains(why), "{error}");
    }

    #[test]
    fn test_defaults() {
        let plan = validate(json!({})).unwrap();
        assert_eq!(plan.level().as_f64(), -85.0);
        assert!((plan.gain().as_f64() - 36.05).abs() < 1e-9);
    }

    #[test]
    fn test_unsafe_power_is_refused() {
        assert_refused(json!({"attenuation_db": 0.0}), "attenuation");
        assert_refused(json!({"level_dbm": -60.0}), "level");
        assert_refused(json!({"signal_dbfs": 0.0}), "signal");
    }

    #[test]
    fn test_numbers_json_cannot_hold_are_refused() {
        let params = RadioParams {
            frequency_hz: 1575.42e6,
            attenuation_db: 30.0,
            level_dbm: -85.0,
            signal_dbfs: -21.3,
            serial: None,
            uhd_library: None,
            receive: false,
            receive_gain_db: 60.0,
        };
        let frequency = RadioParams {
            frequency_hz: f64::NAN,
            ..params.clone()
        };
        assert!(matches!(
            frequency.validate(),
            Err(RadioParamsError::FrequencyOutOfRange(_))
        ));
        let signal = RadioParams {
            signal_dbfs: f64::NAN,
            ..params
        };
        assert!(matches!(
            signal.validate(),
            Err(RadioParamsError::Power(PowerError::SignalTooLoud(_)))
        ));
    }

    #[test]
    fn test_a_frequency_the_radio_cannot_reach_is_refused() {
        for frequency in [0.0, 50e6, 7e9] {
            assert_refused(json!({"frequency_hz": frequency}), "frequency_hz");
        }
        assert!(validate(json!({"frequency_hz": 70e6})).is_ok());
    }

    #[test]
    fn test_bad_receive_gain_is_refused() {
        for gain in [-1.0, 76.1, 100.0] {
            assert_refused(json!({"receive_gain_db": gain}), "receive_gain_db");
        }
        assert!(validate(json!({"receive_gain_db": 0.0})).is_ok());
        assert!(validate(json!({"receive_gain_db": 76.0})).is_ok());
    }

    #[test]
    fn test_the_power_must_be_given() {
        for missing in ["attenuation_db", "signal_dbfs", "frequency_hz"] {
            let mut params = json!({
                "frequency_hz": 1575.42e6,
                "attenuation_db": 30.0,
                "signal_dbfs": -21.3,
            });
            params.as_object_mut().unwrap().remove(missing);
            assert!(from_value::<RadioParams>(params).is_err(), "{missing}");
        }
    }
}
