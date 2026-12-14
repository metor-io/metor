//! How the driver sets the receiver up.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::ubx::{self, CFG_RST, CFG_VALSET};

/// The shortest time between fixes (ms).
const SHORTEST_PERIOD: u16 = 40;

#[derive(Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct UbloxParams {
    /// The time between fixes (ms), at least 40.
    #[serde(default = "default_period")]
    pub period_ms: u16,
    /// How the vehicle is expected to move, or none for `portable`.
    #[serde(default)]
    pub dynamic_model: Option<DynamicModel>,
    /// Have the receiver forget where and when it is when it is connected, as
    /// it must when simulated time jumps.
    #[serde(default)]
    pub cold_start: bool,
    /// Hear only GPS and QZSS, as it must when only GPS is simulated.
    #[serde(default)]
    pub gps_only: bool,
}

fn default_period() -> u16 {
    1_000
}

#[derive(Deserialize, JsonSchema, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DynamicModel {
    #[default]
    Portable,
    Stationary,
    #[serde(rename = "airborne_1g")]
    Airborne1g,
    #[serde(rename = "airborne_2g")]
    Airborne2g,
    #[serde(rename = "airborne_4g")]
    Airborne4g,
}

impl DynamicModel {
    fn code(self) -> u8 {
        match self {
            Self::Portable => 0,
            Self::Stationary => 2,
            Self::Airborne1g => 6,
            Self::Airborne2g => 7,
            Self::Airborne4g => 8,
        }
    }
}

/// A setting's key, which also says how long its value is.
#[derive(Clone, Copy, Debug)]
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
    /// (1=L, 2=1B, 3=2B, 4=4B, 5=8B).
    fn len(self) -> usize {
        match (self.0 >> 28) & 7 {
            3 => 2,
            4 => 4,
            5 => 8,
            _ => 1,
        }
    }
}

/// The messages that set a receiver up.
#[derive(Debug)]
pub(crate) struct Settings {
    /// Each is answered before the next is sent.
    pub answered: Vec<Vec<u8>>,
    /// Sent last, and not answered.
    pub restart: Option<Vec<u8>>,
}

impl Settings {
    pub fn new(params: &UbloxParams) -> Result<Self, String> {
        if params.period_ms < SHORTEST_PERIOD {
            let period = params.period_ms;
            return Err(format!("`period_ms` is {period}, under {SHORTEST_PERIOD}"));
        }
        Ok(Self {
            answered: vec![constellations(params), outputs(params)],
            restart: params.cold_start.then(cold_start),
        })
    }

    /// The longest of the messages.
    pub fn longest(&self) -> usize {
        let all = self.answered.iter().chain(&self.restart);
        all.map(Vec::len).max().unwrap_or(0)
    }
}

fn constellations(params: &UbloxParams) -> Vec<u8> {
    let others = u16::from(!params.gps_only);
    let off = [SBAS, GALILEO, BEIDOU, GLONASS].map(|key| (key, others));
    set([(GPS, 1), (QZSS, 1)].into_iter().chain(off))
}

fn outputs(params: &UbloxParams) -> Vec<u8> {
    let model = u16::from(params.dynamic_model.unwrap_or_default().code());
    let mut values = vec![(PERIOD, params.period_ms), (DYNAMIC_MODEL, model)];
    for (keys, value) in [(UBX_OUT, 1), (NMEA_OUT, 0), (PVT_OUT, 1), (SAT_OUT, 1)] {
        values.extend(keys.map(|key| (key, value)));
    }
    set(values)
}

/// Sets values until the receiver is next reset.
fn set(values: impl IntoIterator<Item = (Key, u16)>) -> Vec<u8> {
    const VERSION: u8 = 0;
    const RAM: u8 = 1;
    let mut payload = vec![VERSION, RAM, 0, 0];
    for (key, value) in values {
        payload.extend(key.0.to_le_bytes());
        payload.extend(&u64::from(value).to_le_bytes()[..key.len()]);
    }
    ubx::encode(CFG_VALSET, &payload)
}

/// Controlled GNSS-only cold start (`resetMode = 2`) so RAM-layer `CFG-VALSET`
/// settings survive while BBR ephemeris, almanac, position, and time are cleared.
fn cold_start() -> Vec<u8> {
    const EVERYTHING: [u8; 2] = [0xff, 0xff];
    const GNSS_ONLY: u8 = 2;
    let [low, high] = EVERYTHING;
    ubx::encode(CFG_RST, &[low, high, GNSS_ONLY, 0])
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
        let message = set([(GPS, 1), (PERIOD, 1_000), (DYNAMIC_MODEL, 8)]);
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
        let settings = Settings::new(&params()).unwrap();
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
        let settings = Settings::new(&params).unwrap();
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
        assert!(Settings::new(&params).is_err());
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
        assert!(outputs(&params).windows(5).any(|w| w == portable));
    }
}
