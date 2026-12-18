//! Configuration parameters and validation for the `gps_sim` system.

use std::fmt;
use std::io;
use std::str::FromStr;

use hifitime::{Epoch, TimeUnits};
use metor_gps_sim::{
    Antenna, AntennaError, Broadcast, Engine, EngineConfig, EngineError, GainPattern,
    GainPatternError, GainPoint, Klobuchar, Prn, RinexError, Vec3, VehicleState,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Duration (days) of synthetic ephemerides generated from `start`.
const SYNTHETIC_DAYS: i64 = 2;

/// Error returned when validating [`GpsSimParams`] or constructing an [`Engine`].
#[derive(Debug)]
#[non_exhaustive]
pub enum GpsSimParamsError {
    /// `start` could not be parsed as an ISO/hifitime epoch string.
    InvalidStart(String),
    /// `start` precedes the GPS epoch (`1980-01-06T00:00:00 GPST`).
    BeforeGpsEpoch(String),
    /// `start` does not lie on an exact whole millisecond of GPST.
    OffMillisecond(String),
    /// `cn0` is non-finite or outside `[-100, 100]` dB-Hz.
    InvalidCn0(f64),
    /// `elevation_mask_deg` is non-finite or outside `[0, 90)` degrees.
    InvalidElevationMask(f64),
    /// Both `rinex` and `ionosphere` were configured simultaneously.
    ConflictingIonosphere,
    /// `ionosphere` contains a non-finite Klobuchar coefficient.
    NonFiniteIonosphere,
    /// Failed to read the configured RINEX navigation file.
    ReadRinex {
        /// Configured filesystem path.
        path: String,
        /// Underlying filesystem I/O error.
        source: io::Error,
    },
    /// Failed to parse the configured RINEX navigation file.
    ParseRinex {
        /// Configured filesystem path.
        path: String,
        /// Underlying RINEX parser error.
        source: RinexError,
    },
    /// No healthy satellite has an ephemeris covering `start`.
    NoEphemerisForStart(Epoch),
    /// Antenna geometry or boresight validation failed.
    Antenna(AntennaError),
    /// Antenna gain pattern validation failed.
    GainPattern(GainPatternError),
    /// Core signal engine initialization failed.
    Engine(EngineError),
}

impl From<AntennaError> for GpsSimParamsError {
    fn from(error: AntennaError) -> Self {
        Self::Antenna(error)
    }
}

impl From<GainPatternError> for GpsSimParamsError {
    fn from(error: GainPatternError) -> Self {
        Self::GainPattern(error)
    }
}

impl From<EngineError> for GpsSimParamsError {
    fn from(error: EngineError) -> Self {
        Self::Engine(error)
    }
}

impl fmt::Display for GpsSimParamsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStart(reason) => write!(f, "`start`: {reason}"),
            Self::BeforeGpsEpoch(text) => write!(f, "`start`: {text} is before the GPS epoch"),
            Self::OffMillisecond(text) => write!(f, "`start`: {text} is not on a millisecond"),
            Self::InvalidCn0(cn0) => write!(f, "`cn0` must be -100 to 100 dB-Hz, not {cn0}"),
            Self::InvalidElevationMask(deg) => {
                write!(f, "`elevation_mask_deg` must be 0 to under 90, not {deg}")
            }
            Self::ConflictingIonosphere => {
                write!(f, "`ionosphere` cannot be set together with `rinex`")
            }
            Self::NonFiniteIonosphere => write!(f, "`ionosphere` has a non-finite term"),
            Self::ReadRinex { path, source } => write!(f, "`{path}`: {source}"),
            Self::ParseRinex { path, source } => write!(f, "`{path}`: {source}"),
            Self::NoEphemerisForStart(start) => {
                write!(f, "no satellite has an ephemeris for {start}")
            }
            Self::Antenna(error) => write!(f, "`antenna`: {error}"),
            Self::GainPattern(error) => write!(f, "`antenna`: {error}"),
            Self::Engine(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for GpsSimParamsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ReadRinex { source, .. } => Some(source),
            Self::ParseRinex { source, .. } => Some(source),
            Self::Antenna(error) => Some(error),
            Self::GainPattern(error) => Some(error),
            Self::Engine(error) => Some(error),
            _ => None,
        }
    }
}

/// Configuration parameters for the `gps_sim` fsw3 system.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct GpsSimParams {
    /// Simulation start epoch on a whole millisecond (e.g. `2026-12-10T12:00:00 GPST`).
    /// Without a time scale suffix, interpreted as UTC.
    pub start: String,
    /// Nominal satellite $C/N_0$ at 0 dBi antenna gain (dB-Hz).
    #[serde(default = "default_cn0_db_hz")]
    pub cn0: f64,
    /// Minimum elevation above Earth's limb required for visibility (degrees).
    #[serde(default = "default_elevation_mask_deg")]
    pub elevation_mask_deg: f64,
    /// Deterministic RNG seed for Gaussian thermal noise.
    #[serde(default)]
    pub seed: u64,
    /// Receiver antenna geometry and pattern (`None` selects an isotropic origin antenna).
    #[serde(default)]
    pub antenna: Option<AntennaParams>,
    /// Filesystem path to a RINEX 2/3 navigation file (`None` generates synthetic orbits).
    #[serde(default, rename = "rinex")]
    pub rinex_path: Option<String>,
    /// Optional Klobuchar ionosphere coefficients for synthetic orbits (`None` disables delay).
    #[serde(default)]
    pub ionosphere: Option<IonosphereParams>,
}

/// Receiver antenna configuration in the vehicle body frame.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct AntennaParams {
    /// Offset from vehicle origin in body frame (m).
    #[serde(default)]
    pub lever_arm: [f64; 3],
    /// Boresight direction vector in body frame (normalized on construction).
    pub boresight: [f64; 3],
    /// Tabulated `[angle_deg, gain_dbi]` points starting at `0.0` deg; occluded past last angle.
    pub gain: Vec<[f64; 2]>,
}

/// Klobuchar ionospheric model polynomial coefficients.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, Default, PartialEq)]
pub struct IonosphereParams {
    /// Amplitude polynomial terms (s, s/semicircle, ...).
    pub alpha: [f64; 4],
    /// Period polynomial terms (s, s/semicircle, ...).
    pub beta: [f64; 4],
}

fn default_cn0_db_hz() -> f64 {
    45.0
}

fn default_elevation_mask_deg() -> f64 {
    5.0
}

/// Validated engine configuration and ephemerides waiting for the vehicle's initial state.
#[derive(Debug)]
pub(crate) struct EnginePlan {
    pub(crate) config: EngineConfig,
    pub(crate) broadcast: Broadcast,
    /// GPS time when the signal starts.
    pub(crate) start: Epoch,
}

impl EnginePlan {
    /// Builds an [`Engine`] starting at `state`.
    pub(crate) fn build_engine(&self, state: &VehicleState) -> Result<Engine, EngineError> {
        Engine::new(
            self.config.clone(),
            self.broadcast.clone(),
            self.start,
            state,
        )
    }
}

impl GpsSimParams {
    /// Validates all parameters and prepares an [`EnginePlan`].
    pub(crate) fn plan(&self) -> Result<EnginePlan, GpsSimParamsError> {
        let start = parse_start_epoch(&self.start)?;
        Ok(EnginePlan {
            config: self.engine_config()?,
            broadcast: self.build_broadcast(start)?,
            start,
        })
    }

    /// Validates these parameters and constructs an [`Engine`] at `state`.
    ///
    /// # Errors
    ///
    /// Returns [`GpsSimParamsError`] if any parameter is invalid, the RINEX file cannot be
    /// read/parsed, or no satellites are visible at `state`.
    pub fn build_engine(&self, state: &VehicleState) -> Result<Engine, GpsSimParamsError> {
        let plan = self.plan()?;
        Ok(Engine::new(plan.config, plan.broadcast, plan.start, state)?)
    }

    fn engine_config(&self) -> Result<EngineConfig, GpsSimParamsError> {
        let defaults = EngineConfig::default();
        if !(self.cn0.is_finite() && (-100.0..=100.0).contains(&self.cn0)) {
            return Err(GpsSimParamsError::InvalidCn0(self.cn0));
        }
        if !(self.elevation_mask_deg.is_finite()
            && (0.0..90.0).contains(&self.elevation_mask_deg))
        {
            return Err(GpsSimParamsError::InvalidElevationMask(
                self.elevation_mask_deg,
            ));
        }
        let antenna = self
            .antenna
            .as_ref()
            .map(AntennaParams::build)
            .transpose()?;
        Ok(EngineConfig {
            elevation_mask_rad: self.elevation_mask_deg.to_radians(),
            antenna: antenna.unwrap_or(defaults.antenna),
            nominal_cn0_db_hz: self.cn0,
            noise_seed: Some(self.seed),
            iono_page_interval: defaults.iono_page_interval,
        })
    }

    fn build_broadcast(&self, start: Epoch) -> Result<Broadcast, GpsSimParamsError> {
        if self.rinex_path.is_some() && self.ionosphere.is_some() {
            return Err(GpsSimParamsError::ConflictingIonosphere);
        }
        let broadcast = match &self.rinex_path {
            Some(path) => read_rinex(path)?,
            None => Broadcast::synthetic(
                start..start + SYNTHETIC_DAYS.days(),
                self.build_klobuchar()?,
            ),
        };
        if !Prn::all().any(|prn| broadcast.nearest_ephemeris(prn, start).is_some()) {
            return Err(GpsSimParamsError::NoEphemerisForStart(start));
        }
        Ok(broadcast)
    }

    fn build_klobuchar(&self) -> Result<Klobuchar, GpsSimParamsError> {
        let Some(terms) = &self.ionosphere else {
            return Ok(Klobuchar::default());
        };
        if !terms.alpha.iter().chain(&terms.beta).all(|v| v.is_finite()) {
            return Err(GpsSimParamsError::NonFiniteIonosphere);
        }
        Ok(Klobuchar {
            alpha: terms.alpha,
            beta: terms.beta,
        })
    }
}

impl AntennaParams {
    fn build(&self) -> Result<Antenna, GpsSimParamsError> {
        let gain = GainPattern::new(
            self.gain
                .iter()
                .map(|&[angle_deg, gain_dbi]| GainPoint::from_degrees(angle_deg, gain_dbi)),
        )?;
        let [lever_arm, boresight] = [self.lever_arm, self.boresight].map(Vec3::from_buf);
        Ok(Antenna::new(lever_arm, boresight, gain)?)
    }
}

fn parse_start_epoch(text: &str) -> Result<Epoch, GpsSimParamsError> {
    let start =
        Epoch::from_str(text).map_err(|error| GpsSimParamsError::InvalidStart(error.to_string()))?;
    let nanos = start.to_gpst_duration().total_nanoseconds();
    if nanos < 0 {
        return Err(GpsSimParamsError::BeforeGpsEpoch(text.into()));
    }
    if nanos % 1_000_000 != 0 {
        return Err(GpsSimParamsError::OffMillisecond(text.into()));
    }
    Ok(start)
}

fn read_rinex(path: &str) -> Result<Broadcast, GpsSimParamsError> {
    let text = std::fs::read_to_string(path).map_err(|source| GpsSimParamsError::ReadRinex {
        path: path.into(),
        source,
    })?;
    Broadcast::from_rinex(&text).map_err(|source| GpsSimParamsError::ParseRinex {
        path: path.into(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{Value, from_value, json};

    use super::*;

    fn plan(changes: Value) -> Result<EnginePlan, GpsSimParamsError> {
        let mut params = json!({"start": "2026-12-10T12:00:00 GPST"});
        for (key, value) in changes.as_object().unwrap() {
            params[key] = value.clone();
        }
        from_value::<GpsSimParams>(params).unwrap().plan()
    }

    fn assert_refused(changes: Value, why: &str) {
        let error = plan(changes).err().unwrap().to_string();
        assert!(error.contains(why), "{error}");
    }

    #[test]
    fn test_defaults() {
        let plan = plan(json!({})).unwrap();
        assert_eq!(plan.config.noise_seed, Some(0));
        assert_eq!(plan.config.nominal_cn0_db_hz, 45.0);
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
        assert_refused(json!({"start": "1979-12-31T00:00:00 GPST"}), "GPS epoch");
    }

    #[test]
    fn test_out_of_range_and_conflicting_params_are_refused() {
        assert_refused(json!({"elevation_mask_deg": -5.0}), "elevation_mask_deg");
        assert_refused(json!({"elevation_mask_deg": 90.0}), "elevation_mask_deg");
        assert_refused(json!({"cn0": 200.0}), "cn0");
        let rinex = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/data/brdc0010.22n");
        let iono = json!({"alpha": [0.0, 0.0, 0.0, 0.0], "beta": [0.0, 0.0, 0.0, 0.0]});
        assert_refused(
            json!({"rinex": rinex, "start": "2022-01-01T01:00:00 GPST", "ionosphere": iono}),
            "ionosphere",
        );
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
