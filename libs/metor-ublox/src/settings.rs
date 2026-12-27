//! Configuration parameters and UBX setup messages for u-blox 9th-generation
//! receivers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ubx::{Message, MessageId};

/// Minimum allowed navigation measurement period in milliseconds (25 Hz).
const MIN_PERIOD_MS: u16 = 40;
/// Default navigation measurement period in milliseconds (1 Hz).
const DEFAULT_PERIOD_MS: u16 = 1_000;

/// Error returned when [`UbloxParams`] fails validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SettingsError {
    /// `period_ms` was below the receiver's minimum supported interval.
    #[error("`period_ms` is {period_ms}, under {min_ms}")]
    PeriodTooShort {
        /// Supplied measurement period in milliseconds.
        period_ms: u16,
        /// Minimum allowed measurement period in milliseconds.
        min_ms: u16,
    },
}

/// Configuration parameters for the `ublox` receiver driver sequence.
#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UbloxParams {
    /// Time between navigation fixes in milliseconds (at least 40 ms).
    #[serde(default = "default_period")]
    #[schemars(range(min = 40))]
    pub period_ms: u16,
    /// Receiver dynamic platform model (`None` selects [`DynamicModel::Portable`]).
    #[serde(default)]
    pub dynamic_model: Option<DynamicModel>,
    /// Issue a GNSS-only cold start on connect to clear stale ephemeris,
    /// almanac, position, and time (required when simulated time jumps).
    #[serde(default)]
    pub cold_start: bool,
    /// Enable only GPS and QZSS constellations (required when only GPS is
    /// simulated).
    #[serde(default)]
    pub gps_only: bool,
}

impl Default for UbloxParams {
    fn default() -> Self {
        Self {
            period_ms: DEFAULT_PERIOD_MS,
            dynamic_model: None,
            cold_start: false,
            gps_only: false,
        }
    }
}

impl UbloxParams {
    /// Validates these driver parameters.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError::PeriodTooShort`] if `period_ms < 40`.
    pub const fn validate(&self) -> Result<(), SettingsError> {
        if self.period_ms < MIN_PERIOD_MS {
            return Err(SettingsError::PeriodTooShort {
                period_ms: self.period_ms,
                min_ms: MIN_PERIOD_MS,
            });
        }
        Ok(())
    }

    fn encode_constellations(&self) -> Vec<u8> {
        let others = u16::from(!self.gps_only);
        let other_keys = [SBAS, GALILEO, BEIDOU, GLONASS].map(|key| (key, others));
        encode_valset([(GPS, 1), (QZSS, 1)].into_iter().chain(other_keys))
    }

    fn encode_outputs(&self) -> Vec<u8> {
        let model = u16::from(self.dynamic_model.unwrap_or_default().code());
        let mut values = vec![(PERIOD, self.period_ms), (DYNAMIC_MODEL, model)];
        for (keys, value) in [(UBX_OUT, 1), (NMEA_OUT, 0), (PVT_OUT, 1), (SAT_OUT, 1)] {
            values.extend(keys.map(|key| (key, value)));
        }
        encode_valset(values)
    }
}

fn default_period() -> u16 {
    DEFAULT_PERIOD_MS
}

/// Receiver dynamic platform model (`CFG-NAVSPG-DYNMODEL`).
#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DynamicModel {
    /// General-purpose portable application.
    #[default]
    Portable,
    /// Stationary receiver (zero velocity prior).
    Stationary,
    /// Airborne platform with < 1g acceleration.
    #[serde(rename = "airborne_1g")]
    Airborne1g,
    /// Airborne platform with < 2g acceleration.
    #[serde(rename = "airborne_2g")]
    Airborne2g,
    /// Airborne platform with < 4g acceleration.
    #[serde(rename = "airborne_4g")]
    Airborne4g,
}

impl DynamicModel {
    const fn code(self) -> u8 {
        match self {
            Self::Portable => 0,
            Self::Stationary => 2,
            Self::Airborne1g => 6,
            Self::Airborne2g => 7,
            Self::Airborne4g => 8,
        }
    }
}

/// A u-blox `CFG-VALSET` configuration key encoding its value size in bits 28..31.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key(u32);

/// `CFG-SIGNAL-*_ENA` keys (u-blox 9 interface description).
const GPS: Key = Key(0x1031_001f);
const SBAS: Key = Key(0x1031_0020);
const GALILEO: Key = Key(0x1031_0021);
const BEIDOU: Key = Key(0x1031_0022);
const QZSS: Key = Key(0x1031_0024);
const GLONASS: Key = Key(0x1031_0025);

/// `CFG-{USB,UART1}OUTPROT-{UBX,NMEA}` keys.
const UBX_OUT: [Key; 2] = [Key(0x1078_0001), Key(0x1074_0001)];
const NMEA_OUT: [Key; 2] = [Key(0x1078_0002), Key(0x1074_0002)];
/// `CFG-MSGOUT-UBX_NAV_{PVT,SAT}_{USB,UART1}` keys (fixes per message).
const PVT_OUT: [Key; 2] = [Key(0x2091_0009), Key(0x2091_0007)];
const SAT_OUT: [Key; 2] = [Key(0x2091_0018), Key(0x2091_0016)];

/// `CFG-RATE-MEAS` (ms) and `CFG-NAVSPG-DYNMODEL`.
const PERIOD: Key = Key(0x3021_0001);
const DYNAMIC_MODEL: Key = Key(0x2011_0021);

impl Key {
    /// Value size in bytes, encoded in bits 28..31 per u-blox `CFG-VALSET`
    /// (`1` = 1-bit flag, `2` = 1B, `3` = 2B, `4` = 4B, `5` = 8B).
    const fn value_len(self) -> usize {
        match (self.0 >> 28) & 7 {
            3 => 2,
            4 => 4,
            5 => 8,
            _ => 1,
        }
    }
}

/// Pre-encoded UBX setup messages transmitted when a receiver connects.
#[derive(Debug)]
pub(crate) struct Settings {
    /// `CFG-VALSET` messages requiring an ACK before proceeding.
    pub(crate) answered: Vec<Vec<u8>>,
    /// Optional final `CFG-RST` cold-start message (not acknowledged).
    pub(crate) restart: Option<Vec<u8>>,
}

impl Settings {
    pub(crate) fn from_params(params: &UbloxParams) -> Result<Self, SettingsError> {
        params.validate()?;
        Ok(Self {
            answered: vec![params.encode_constellations(), params.encode_outputs()],
            restart: params.cold_start.then(encode_cold_start),
        })
    }

    /// Length in bytes of the longest encoded setup message.
    #[must_use]
    pub(crate) fn max_message_len(&self) -> usize {
        self.answered
            .iter()
            .chain(&self.restart)
            .map(Vec::len)
            .max()
            .unwrap_or(0)
    }
}

/// Encodes a RAM-layer `UBX-CFG-VALSET` message.
fn encode_valset(values: impl IntoIterator<Item = (Key, u16)>) -> Vec<u8> {
    const VERSION: u8 = 0;
    const RAM_LAYER: u8 = 1;
    let mut payload = vec![VERSION, RAM_LAYER, 0, 0];
    for (key, value) in values {
        payload.extend(key.0.to_le_bytes());
        payload.extend(&u64::from(value).to_le_bytes()[..key.value_len()]);
    }
    Message::new(MessageId::CFG_VALSET, &payload)
        .encode()
        .expect("CFG-VALSET payload fits in u16")
}

/// Controlled GNSS-only cold start (`resetMode = 2`) so RAM-layer `CFG-VALSET`
/// settings survive while BBR ephemeris, almanac, position, and time are cleared.
fn encode_cold_start() -> Vec<u8> {
    const CLEAR_ALL_BBR: [u8; 2] = [0xff, 0xff];
    const RESET_GNSS_ONLY: u8 = 2;
    let [low, high] = CLEAR_ALL_BBR;
    Message::new(MessageId::CFG_RST, &[low, high, RESET_GNSS_ONLY, 0])
        .encode()
        .expect("CFG-RST payload fits in u16")
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{from_value, json};

    use super::*;

    fn params() -> UbloxParams {
        from_value(json!({})).unwrap()
    }

    #[test]
    fn test_values_are_as_long_as_their_keys_say() {
        let message = encode_valset([(GPS, 1), (PERIOD, 1_000), (DYNAMIC_MODEL, 8)]);
        let payload = &message[6..message.len() - 2];
        let wanted = [
            &[0, 1, 0, 0][..],
            &[0x1f, 0x00, 0x31, 0x10, 1],
            &[0x01, 0x00, 0x21, 0x30, 0xe8, 0x03],
            &[0x21, 0x00, 0x11, 0x20, 8],
        ]
        .concat();
        assert_eq!(payload, wanted);
    }

    #[test]
    fn test_a_receiver_of_the_real_sky_keeps_what_it_knows() {
        let settings = Settings::from_params(&params()).unwrap();
        assert_eq!(settings.restart, None);
        let galileo = [0x21, 0x00, 0x31, 0x10, 1];
        assert!(settings.answered[0].windows(5).any(|w| w == galileo));
    }

    #[test]
    fn test_a_receiver_of_simulated_gps_hears_only_that() {
        let params = UbloxParams {
            cold_start: true,
            gps_only: true,
            ..params()
        };
        let settings = Settings::from_params(&params).unwrap();
        let restart = settings.restart.unwrap();
        assert_eq!(restart[..10], [0xb5, 0x62, 6, 4, 4, 0, 0xff, 0xff, 2, 0]);
        for key in [0x20, 0x21, 0x22, 0x25] {
            let off = [key, 0x00, 0x31, 0x10, 0];
            assert!(settings.answered[0].windows(5).any(|w| w == off));
        }
    }

    #[test]
    fn test_too_fast_is_refused() {
        let params = UbloxParams {
            period_ms: 39,
            ..params()
        };
        assert_eq!(
            Settings::from_params(&params).unwrap_err(),
            SettingsError::PeriodTooShort {
                period_ms: 39,
                min_ms: MIN_PERIOD_MS,
            }
        );
    }

    #[test]
    fn test_models_are_named() {
        let params: UbloxParams = from_value(json!({"dynamic_model": "airborne_4g"})).unwrap();
        assert_eq!(params.dynamic_model, Some(DynamicModel::Airborne4g));
    }

    /// As the Python config gives what is left out.
    #[test]
    fn test_no_model_is_portable() {
        let params: UbloxParams = from_value(json!({"dynamic_model": null})).unwrap();
        let portable = [0x21, 0x00, 0x11, 0x20, 0];
        assert!(params.encode_outputs().windows(5).any(|w| w == portable));
    }
}
