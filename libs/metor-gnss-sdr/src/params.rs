//! Parameters for the `gnss_sdr` system.

use std::error::Error;
use std::fmt;
use std::ops::RangeInclusive;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default executable name for GNSS-SDR.
const DEFAULT_PROGRAM: &str = "gnss-sdr";
/// Default acquisition Doppler search bound in Hz (suitable for terrestrial receivers).
const DEFAULT_DOPPLER_MAX_HZ: f64 = 5_000.0;
/// Allowed acquisition Doppler search range in Hz.
const DOPPLER_MAX_RANGE_HZ: RangeInclusive<f64> = 500.0..=50_000.0;

/// UDP ports on localhost that GNSS-SDR sends telemetry packets to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UdpPorts {
    pub(crate) fix: u16,
    pub(crate) sky: u16,
}

/// Validation failure returned by [`GnssSdrParams::validate`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum GnssSdrParamsError {
    /// `doppler_max_hz` was outside the supported range or non-finite.
    DopplerOutOfRange {
        /// The supplied value in Hz.
        value_hz: f64,
        /// Minimum allowed value in Hz.
        min_hz: f64,
        /// Maximum allowed value in Hz.
        max_hz: f64,
    },
    /// `program` was empty or whitespace-only.
    EmptyProgram,
}

impl fmt::Display for GnssSdrParamsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DopplerOutOfRange {
                value_hz,
                min_hz,
                max_hz,
            } => write!(
                f,
                "`doppler_max_hz` must be {min_hz} to {max_hz}, not {value_hz}"
            ),
            Self::EmptyProgram => write!(f, "`program` must not be empty"),
        }
    }
}

impl Error for GnssSdrParamsError {}

/// Configuration parameters for the `gnss_sdr` receiver system.
#[derive(Deserialize, Serialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct GnssSdrParams {
    /// Path to the GNSS-SDR binary, or its executable name on `PATH`.
    #[serde(default = "default_program")]
    pub program: String,
    /// Maximum Doppler offset (Hz) searched during acquisition: 5 kHz for a
    /// ground receiver, higher for orbital dynamics.
    #[serde(default = "default_doppler")]
    #[schemars(range(min = 500.0, max = 50_000.0))]
    pub doppler_max_hz: f64,
}

impl Default for GnssSdrParams {
    fn default() -> Self {
        Self {
            program: default_program(),
            doppler_max_hz: default_doppler(),
        }
    }
}

fn default_program() -> String {
    DEFAULT_PROGRAM.into()
}

fn default_doppler() -> f64 {
    DEFAULT_DOPPLER_MAX_HZ
}

impl GnssSdrParams {
    /// Validates these parameters before launching GNSS-SDR.
    pub fn validate(&self) -> Result<(), GnssSdrParamsError> {
        if self.program.trim().is_empty() {
            return Err(GnssSdrParamsError::EmptyProgram);
        }
        if !DOPPLER_MAX_RANGE_HZ.contains(&self.doppler_max_hz) {
            return Err(GnssSdrParamsError::DopplerOutOfRange {
                value_hz: self.doppler_max_hz,
                min_hz: *DOPPLER_MAX_RANGE_HZ.start(),
                max_hz: *DOPPLER_MAX_RANGE_HZ.end(),
            });
        }
        Ok(())
    }

    /// Renders a GNSS-SDR configuration file (with a `FIFO` placeholder for the
    /// sample source path) bound to `ports`.
    pub(crate) fn render_config(&self, ports: UdpPorts) -> Result<String, GnssSdrParamsError> {
        self.validate()?;
        let doppler = self.doppler_max_hz.round() as u32;
        Ok(include_str!("gnss-sdr.conf")
            .replace("DOPPLER_MAX", &doppler.to_string())
            .replace("FIX_PORT", &ports.fix.to_string())
            .replace("SKY_PORT", &ports.sky.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{from_value, json};

    use super::*;

    #[test]
    fn test_defaults() {
        let params: GnssSdrParams = from_value(json!({})).unwrap();
        assert_eq!(params, GnssSdrParams::default());
        assert_eq!(params.program, "gnss-sdr");
        let config = params
            .render_config(UdpPorts {
                fix: 41_000,
                sky: 41_001,
            })
            .unwrap();
        assert!(config.contains("Acquisition_1C.doppler_max=5000\n"));
        assert!(config.contains("PVT.monitor_udp_port=41000\n"));
        assert!(config.contains("Monitor.udp_port=41001\n"));
        assert!(config.contains("SignalSource.filename=FIFO\n"));
    }

    #[test]
    fn test_a_doppler_out_of_range_is_refused() {
        for doppler in [0.0, 100.0, 60_000.0, f64::NAN] {
            let params = GnssSdrParams {
                program: default_program(),
                doppler_max_hz: doppler,
            };
            let error = params
                .render_config(UdpPorts { fix: 1, sky: 2 })
                .unwrap_err();
            assert!(matches!(
                error,
                GnssSdrParamsError::DopplerOutOfRange { .. }
            ));
            assert!(error.to_string().contains("doppler_max_hz"), "{error}");
        }
    }

    #[test]
    fn test_an_empty_program_is_refused() {
        for program in ["", "   "] {
            let params = GnssSdrParams {
                program: program.into(),
                ..GnssSdrParams::default()
            };
            assert_eq!(params.validate(), Err(GnssSdrParamsError::EmptyProgram));
        }
    }
}
