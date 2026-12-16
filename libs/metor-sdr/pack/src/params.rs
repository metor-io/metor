//! The `radio` system's params.

use metor_sdr::power::PowerPlan;
use schemars::JsonSchema;
use serde::Deserialize;

/// The frequencies (Hz) a B200 can be tuned to.
const TUNABLE: std::ops::RangeInclusive<f64> = 70e6..=6e9;
/// The receive gain range (dB) of a B200.
const RECEIVE_GAIN: std::ops::RangeInclusive<f64> = 0.0..=76.0;

#[derive(Deserialize, JsonSchema, Clone, Debug)]
pub struct RadioParams {
    /// The signal's centre (Hz).
    pub frequency_hz: f64,
    /// The attenuators fitted between the radio and the receiver (dB). At
    /// least 30.
    pub attenuation_db: f64,
    /// The signal to send the receiver (dBm). At most -80.
    #[serde(default = "default_level")]
    pub level_dbm: f64,
    /// The mean power of the blocks the radio is sent (dBFS), as their maker
    /// states it. A block more than 3 dB above it is refused.
    pub signal_dbfs: f64,
    /// The radio's serial number, or none for any.
    #[serde(default)]
    pub serial: Option<String>,
    /// UHD's library, or none for `METOR_UHD_LIB` or the system's.
    #[serde(default)]
    pub uhd_library: Option<String>,
    /// Whether to hear the radio's `RX2` port, armed or not, and write what it
    /// hears to `received`.
    #[serde(default)]
    pub receive: bool,
    /// The gain to hear with (dB).
    #[serde(default = "default_receive_gain")]
    pub receive_gain_db: f64,
}

fn default_level() -> f64 {
    -85.0
}

/// Puts -85 dBm about 35 dB below full scale on a B200.
fn default_receive_gain() -> f64 {
    60.0
}

impl RadioParams {
    /// The power plan these ask for, or what is wrong with them.
    pub(crate) fn plan(&self) -> Result<PowerPlan, String> {
        if !TUNABLE.contains(&self.frequency_hz) {
            let (low, high) = (TUNABLE.start(), TUNABLE.end());
            let frequency = self.frequency_hz;
            return Err(format!(
                "`frequency_hz` must be {low} to {high}, not {frequency}"
            ));
        }
        if !RECEIVE_GAIN.contains(&self.receive_gain_db) {
            let (low, high) = (RECEIVE_GAIN.start(), RECEIVE_GAIN.end());
            let gain = self.receive_gain_db;
            return Err(format!(
                "`receive_gain_db` must be {low} to {high}, not {gain}"
            ));
        }
        let plan = PowerPlan {
            attenuation: self.attenuation_db,
            level: self.level_dbm,
            signal: self.signal_dbfs,
        };
        plan.gain().map_err(|error| error.to_string())?;
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{Value, from_value, json};

    use super::*;

    fn plan(changes: Value) -> Result<PowerPlan, String> {
        let mut params = json!({
            "frequency_hz": 1575.42e6,
            "attenuation_db": 30.0,
            "signal_dbfs": -21.3,
        });
        for (key, value) in changes.as_object().unwrap() {
            params[key] = value.clone();
        }
        from_value::<RadioParams>(params).unwrap().plan()
    }

    fn assert_refused(changes: Value, why: &str) {
        let error = plan(changes).err().unwrap();
        assert!(error.contains(why), "{error}");
    }

    #[test]
    fn test_defaults() {
        let plan = plan(json!({})).unwrap();
        assert_eq!(plan.level, -85.0);
        assert!((plan.gain().unwrap() - 36.05).abs() < 1e-9);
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
        assert!(frequency.plan().unwrap_err().contains("frequency_hz"));
        let signal = RadioParams {
            signal_dbfs: f64::NAN,
            ..params
        };
        assert!(signal.plan().unwrap_err().contains("signal"));
    }

    #[test]
    fn test_a_frequency_the_radio_cannot_reach_is_refused() {
        for frequency in [0.0, 50e6, 7e9] {
            assert_refused(json!({"frequency_hz": frequency}), "frequency_hz");
        }
        assert!(plan(json!({"frequency_hz": 70e6})).is_ok());
    }

    #[test]
    fn test_bad_receive_gain_is_refused() {
        for gain in [-1.0, 76.1, 100.0] {
            assert_refused(json!({"receive_gain_db": gain}), "receive_gain_db");
        }
        assert!(plan(json!({"receive_gain_db": 0.0})).is_ok());
        assert!(plan(json!({"receive_gain_db": 76.0})).is_ok());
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
