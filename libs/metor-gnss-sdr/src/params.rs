//! The `gnss_sdr` system's params.

use schemars::JsonSchema;
use serde::Deserialize;

/// The Doppler (Hz) GNSS-SDR may search to.
const DOPPLER: std::ops::RangeInclusive<f64> = 500.0..=50_000.0;

#[derive(Deserialize, JsonSchema, Clone, Debug)]
pub struct GnssSdrParams {
    /// GNSS-SDR, or its name on the `PATH`.
    #[serde(default = "default_program")]
    pub program: String,
    /// How far (Hz) from the carrier to look for a satellite: 5 kHz for a
    /// receiver on the ground, more for one in orbit.
    #[serde(default = "default_doppler")]
    pub doppler_max_hz: f64,
}

fn default_program() -> String {
    "gnss-sdr".into()
}

fn default_doppler() -> f64 {
    5_000.0
}

impl GnssSdrParams {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !DOPPLER.contains(&self.doppler_max_hz) {
            let (low, high) = (DOPPLER.start(), DOPPLER.end());
            let doppler = self.doppler_max_hz;
            return Err(format!(
                "`doppler_max_hz` must be {low} to {high}, not {doppler}"
            ));
        }
        Ok(())
    }

    /// GNSS-SDR's config, with `FIFO` for the samples' path, or what is wrong
    /// with these.
    pub(crate) fn config(&self, fix_port: u16, sky_port: u16) -> Result<String, String> {
        self.validate()?;
        let doppler = self.doppler_max_hz.round() as u32;
        Ok(include_str!("gnss-sdr.conf")
            .replace("DOPPLER_MAX", &doppler.to_string())
            .replace("FIX_PORT", &fix_port.to_string())
            .replace("SKY_PORT", &sky_port.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use metor_fsw_3::serde_json::{from_value, json};

    use super::*;

    #[test]
    fn test_defaults() {
        let params: GnssSdrParams = from_value(json!({})).unwrap();
        assert_eq!(params.program, "gnss-sdr");
        let config = params.config(41_000, 41_001).unwrap();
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
            let error = params.config(1, 2).unwrap_err();
            assert!(error.contains("doppler_max_hz"), "{error}");
        }
    }
}
