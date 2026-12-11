//! The `gps_sim` system's params.

use std::str::FromStr;

use hifitime::{Epoch, TimeUnits};
use metor_gps_sim::broadcast::Klobuchar;
use metor_gps_sim::{Broadcast, Engine, EngineConfig, GainPattern, Prn, V3, VehicleState};
use schemars::JsonSchema;
use serde::Deserialize;

/// How long (days) synthetic orbits last.
const SYNTHETIC_DAYS: i64 = 2;

#[derive(Deserialize, JsonSchema, Clone, Debug)]
pub struct GpsSimParams {
    /// GPS time when the signal begins, on a whole millisecond, such as
    /// `2026-12-10T12:00:00 GPST`. Without a time scale it is UTC.
    pub start: String,
    /// A satellite's C/N0 at 0 dBi (dB-Hz).
    #[serde(default = "default_cn0")]
    pub cn0: f64,
    /// How far above the Earth's edge a satellite must be (degrees).
    #[serde(default = "default_mask")]
    pub elevation_mask_deg: f64,
    /// The noise's seed.
    #[serde(default)]
    pub seed: u64,
    /// The receiver's antenna, or none for one at the vehicle's origin that
    /// hears every direction alike.
    #[serde(default)]
    pub antenna: Option<Antenna>,
    /// A RINEX navigation file that covers the start, or none for synthetic
    /// orbits.
    #[serde(default)]
    pub rinex: Option<String>,
    /// The ionosphere that goes with synthetic orbits, or none for none.
    #[serde(default)]
    pub ionosphere: Option<Ionosphere>,
}

/// In the vehicle's body frame.
#[derive(Deserialize, JsonSchema, Clone, Debug)]
pub struct Antenna {
    /// From the vehicle's origin (m).
    #[serde(default)]
    pub lever_arm: [f64; 3],
    pub boresight: [f64; 3],
    /// Pairs of an angle off boresight (degrees) and the gain there (dBi),
    /// starting at zero. There is no signal past the last.
    pub gain: Vec<[f64; 2]>,
}

/// The Klobuchar model's terms.
#[derive(Deserialize, JsonSchema, Clone, Debug)]
pub struct Ionosphere {
    pub alpha: [f64; 4],
    pub beta: [f64; 4],
}

fn default_cn0() -> f64 {
    45.0
}

fn default_mask() -> f64 {
    5.0
}

/// The signal the params ask for.
pub(crate) struct Plan {
    pub engine: EngineConfig,
    pub broadcast: Broadcast,
    /// GPS time when the signal begins.
    pub start: hifitime::Epoch,
}

impl Plan {
    /// An engine with the vehicle at `state`.
    pub fn engine(&self, state: &VehicleState) -> Result<Engine, String> {
        Engine::new(&self.engine, &self.broadcast, self.start, state)
            .map_err(|error| error.to_string())
    }
}

impl GpsSimParams {
    /// The signal these ask for, or what is wrong with them.
    pub(crate) fn plan(&self) -> Result<Plan, String> {
        let start = start(&self.start)?;
        Ok(Plan {
            engine: self.engine_config()?,
            broadcast: self.broadcast(start)?,
            start,
        })
    }

    /// The engine `gps_sim` would make with these, with the vehicle at
    /// `state`.
    pub fn engine(&self, state: &VehicleState) -> Result<Engine, String> {
        self.plan()?.engine(state)
    }

    fn engine_config(&self) -> Result<EngineConfig, String> {
        let defaults = EngineConfig::default();
        for (name, value) in [
            ("cn0", self.cn0),
            ("elevation_mask_deg", self.elevation_mask_deg),
        ] {
            if !value.is_finite() {
                return Err(format!("`{name}` is {value}"));
            }
        }
        let antenna = self.antenna.as_ref().map(Antenna::build).transpose()?;
        Ok(EngineConfig {
            elevation_mask: self.elevation_mask_deg.to_radians(),
            antenna: antenna.unwrap_or(defaults.antenna.clone()),
            cn0: self.cn0,
            noise: Some(self.seed),
            ..defaults
        })
    }

    fn broadcast(&self, start: Epoch) -> Result<Broadcast, String> {
        let broadcast = match &self.rinex {
            Some(path) => read_rinex(path)?,
            None => Broadcast::synthetic(start..start + SYNTHETIC_DAYS.days(), self.klobuchar()),
        };
        let mut prns = Prn::all();
        if !prns.any(|prn| broadcast.nearest(prn, start).is_some()) {
            return Err(format!("no satellite has an ephemeris for {start}"));
        }
        Ok(broadcast)
    }

    fn klobuchar(&self) -> Klobuchar {
        let (alpha, beta) = match &self.ionosphere {
            Some(terms) => (terms.alpha, terms.beta),
            None => ([0.0; 4], [0.0; 4]),
        };
        Klobuchar { alpha, beta }
    }
}

impl Antenna {
    fn build(&self) -> Result<metor_gps_sim::Antenna, String> {
        let radians = |&[angle, gain]: &[f64; 2]| (angle.to_radians(), gain);
        let build = || {
            let gain = GainPattern::new(self.gain.iter().map(radians).collect())?;
            let [lever_arm, boresight] = [self.lever_arm, self.boresight].map(V3::from_buf);
            metor_gps_sim::Antenna::new(lever_arm, boresight, gain)
        };
        build().map_err(|error| format!("`antenna`: {error}"))
    }
}

fn start(text: &str) -> Result<Epoch, String> {
    let start = Epoch::from_str(text).map_err(|error| format!("`start`: {error}"))?;
    if start.to_gpst_duration().total_nanoseconds() % 1_000_000 != 0 {
        return Err(format!("`start`: {text} is not on a millisecond"));
    }
    Ok(start)
}

fn read_rinex(path: &str) -> Result<Broadcast, String> {
    let error = |error: &dyn std::fmt::Display| format!("`{path}`: {error}");
    let text = std::fs::read_to_string(path).map_err(|e| error(&e))?;
    Broadcast::from_rinex(&text).map_err(|e| error(&e))
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{Value, from_value, json};

    use super::*;

    fn plan(changes: Value) -> Result<Plan, String> {
        let mut params = json!({"start": "2026-12-10T12:00:00 GPST"});
        for (key, value) in changes.as_object().unwrap() {
            params[key] = value.clone();
        }
        from_value::<GpsSimParams>(params).unwrap().plan()
    }

    fn assert_refused(changes: Value, why: &str) {
        let error = plan(changes).err().unwrap();
        assert!(error.contains(why), "{error}");
    }

    #[test]
    fn test_defaults() {
        let plan = plan(json!({})).unwrap();
        assert_eq!(plan.engine.noise, Some(0));
        assert_eq!(plan.engine.cn0, 45.0);
        assert_eq!(plan.broadcast.klobuchar.alpha, [0.0; 4]);
    }

    #[test]
    fn test_a_start_in_utc_is_leap_seconds_later() {
        let gps = plan(json!({})).unwrap().start;
        let utc = plan(json!({"start": "2026-12-10T12:00:00"})).unwrap().start;
        assert_eq!((utc - gps).to_seconds(), 18.0);
    }

    #[test]
    fn test_the_start_must_be_given() {
        assert!(from_value::<GpsSimParams>(json!({})).is_err());
    }

    #[test]
    fn test_bad_starts_are_refused() {
        assert_refused(json!({"start": "noon"}), "start");
        let start = "2026-12-10T12:00:00.0005 GPST";
        assert_refused(json!({"start": start}), "millisecond");
    }

    #[test]
    fn test_rinex_must_exist_and_cover_the_start() {
        assert_refused(json!({"rinex": "/no/such/file"}), "/no/such/file");
        let rinex = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/data/brdc0010.22n");
        assert_refused(json!({"rinex": rinex}), "no satellite");
        let start = "2022-01-01T01:00:00 GPST";
        assert!(plan(json!({"rinex": rinex, "start": start})).is_ok());
    }

    #[test]
    fn test_antennas_are_checked() {
        let up = [0.0, 0.0, 1.0];
        let antenna = json!({"boresight": up, "gain": [[0.0, 5.0], [90.0, -5.0]]});
        assert!(plan(json!({"antenna": antenna})).is_ok());
        let antenna = json!({"boresight": up, "gain": []});
        assert_refused(json!({"antenna": antenna}), "antenna");
    }
}
