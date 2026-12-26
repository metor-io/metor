//! Decoding of GNSS-SDR UDP protobuf packets into [`GnssFix`] and [`GnssSky`]
//! frames.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use metor_fsw_3::{FrameMap, Output, Timestamp};
use metor_gnss_contracts::{GnssFix, GnssSatellite, GnssSky};
use prost::{DecodeError, Message};

/// How long (µs) a satellite remains in [`Sky`] after its last observable.
/// Exceeds the 1 s `Monitor.decimation_factor` cadence so scheduling jitter
/// never drops a tracked satellite.
const SATELLITE_TTL_US: i64 = 2_500_000;
/// GNSS-SDR constellation code for GPS.
const GPS_SYSTEM: &str = "G";
/// Minimum number of satellites required for a valid 3D fix.
const MIN_FIX_SATELLITES: u32 = 4;
/// RTKLIB solution status indicating no navigation solution.
const NO_SOLUTION_STATUS: u32 = 0;

/// Error returned when a GNSS-SDR UDP packet cannot be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PacketDecodeError {
    /// The UDP datagram had zero length.
    Empty,
    /// Protobuf wire decoding failed.
    Protobuf(DecodeError),
}

impl fmt::Display for PacketDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty UDP packet"),
            Self::Protobuf(error) => write!(f, "invalid protobuf packet: {error}"),
        }
    }
}

impl Error for PacketDecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Empty => None,
            Self::Protobuf(error) => Some(error),
        }
    }
}

impl From<DecodeError> for PacketDecodeError {
    fn from(error: DecodeError) -> Self {
        Self::Protobuf(error)
    }
}

/// Subset of GNSS-SDR's `MonitorPvt` protobuf message used to construct
/// [`GnssFix`].
#[derive(Clone, PartialEq, Message)]
pub(crate) struct MonitorPvt {
    #[prost(uint32, tag = "1")]
    tow_at_current_symbol_ms: u32,
    /// ECEF position covariance components (m²).
    #[prost(double, tag = "11")]
    cov_xx: f64,
    #[prost(double, tag = "12")]
    cov_yy: f64,
    #[prost(double, tag = "13")]
    cov_zz: f64,
    #[prost(double, tag = "14")]
    cov_xy: f64,
    #[prost(double, tag = "15")]
    cov_yz: f64,
    #[prost(double, tag = "16")]
    cov_zx: f64,
    #[prost(double, tag = "17")]
    latitude: f64,
    #[prost(double, tag = "18")]
    longitude: f64,
    #[prost(double, tag = "19")]
    height: f64,
    #[prost(uint32, tag = "20")]
    valid_sats: u32,
    /// RTKLIB solution status: `0` for no fix.
    #[prost(uint32, tag = "21")]
    solution_status: u32,
    #[prost(double, tag = "26")]
    pdop: f64,
    #[prost(double, tag = "31")]
    vel_e: f64,
    #[prost(double, tag = "32")]
    vel_n: f64,
    #[prost(double, tag = "33")]
    vel_u: f64,
}

impl MonitorPvt {
    /// Decodes a `MonitorPvt` UDP datagram into a [`GnssFix`] stamped with
    /// `now`.
    pub(crate) fn decode_fix(packet: &[u8], now: Timestamp) -> Result<GnssFix, PacketDecodeError> {
        if packet.is_empty() {
            return Err(PacketDecodeError::Empty);
        }
        let pvt = Self::decode(packet)?;
        Ok(pvt.to_gnss_fix(now))
    }

    fn to_gnss_fix(&self, now: Timestamp) -> GnssFix {
        let [east, north, up] = self.enu_variances();
        let valid =
            self.solution_status != NO_SOLUTION_STATUS && self.valid_sats >= MIN_FIX_SATELLITES;
        GnssFix {
            timestamp: now,
            valid: u64::from(valid),
            // Divide by exact integer 1000.0 rather than multiplying by 1e-3
            // to avoid double rounding on GPS time-of-week.
            tow: f64::from(self.tow_at_current_symbol_ms) / 1_000.0,
            latitude: self.latitude,
            longitude: self.longitude,
            height: self.height,
            vel_ned: [self.vel_n, self.vel_e, -self.vel_u],
            horizontal_error: (east + north).max(0.0).sqrt(),
            vertical_error: up.max(0.0).sqrt(),
            speed_error: f64::NAN,
            pdop: self.pdop,
            satellites: u64::from(self.valid_sats),
        }
    }

    /// Rotates ECEF position covariance into local East, North, and Up
    /// variances (m²).
    fn enu_variances(&self) -> [f64; 3] {
        let (latitude, longitude) = (self.latitude.to_radians(), self.longitude.to_radians());
        let (sin_lat, cos_lat) = latitude.sin_cos();
        let (sin_lon, cos_lon) = longitude.sin_cos();
        let axes = [
            [-sin_lon, cos_lon, 0.0],
            [-sin_lat * cos_lon, -sin_lat * sin_lon, cos_lat],
            [cos_lat * cos_lon, cos_lat * sin_lon, sin_lat],
        ];
        let covariance = [
            [self.cov_xx, self.cov_xy, self.cov_zx],
            [self.cov_xy, self.cov_yy, self.cov_yz],
            [self.cov_zx, self.cov_yz, self.cov_zz],
        ];
        axes.map(|axis| {
            let spread = covariance.map(|row| dot(row, axis));
            dot(axis, spread)
        })
    }
}

/// GNSS-SDR's `Observables` protobuf message carrying per-channel telemetry.
#[derive(Clone, PartialEq, Message)]
struct Observables {
    #[prost(message, repeated, tag = "1")]
    observable: Vec<GnssSynchro>,
}

#[derive(Clone, PartialEq, Message)]
struct GnssSynchro {
    /// Constellation identifier (`"G"` for GPS).
    #[prost(string, tag = "1")]
    system: String,
    #[prost(uint32, tag = "3")]
    prn: u32,
    #[prost(double, tag = "13")]
    cn0_db_hz: f64,
    #[prost(bool, tag = "18")]
    flag_valid_symbol_output: bool,
    #[prost(bool, tag = "24")]
    flag_valid_pseudorange: bool,
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Last observed tracking state for a GPS satellite.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TrackedSatellite {
    cn0_db_hz: f64,
    used: bool,
    last_seen: Timestamp,
}

/// Satellites heard within the last [`SATELLITE_TTL_US`] (2.5 s).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Sky {
    gps: BTreeMap<u8, TrackedSatellite>,
    /// Non-GPS satellites keyed by constellation code and satellite number.
    others: BTreeMap<(String, u32), Timestamp>,
}

impl Sky {
    /// Creates an empty sky tracker.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Decodes an `Observables` UDP datagram and records tracked satellites.
    pub(crate) fn ingest(
        &mut self,
        packet: &[u8],
        now: Timestamp,
    ) -> Result<(), PacketDecodeError> {
        if packet.is_empty() {
            return Err(PacketDecodeError::Empty);
        }
        let observables = Observables::decode(packet)?;
        for synchro in observables
            .observable
            .into_iter()
            .filter(|synchro| synchro.flag_valid_symbol_output)
        {
            self.record_synchro(synchro, now);
        }
        Ok(())
    }

    fn record_synchro(&mut self, synchro: GnssSynchro, now: Timestamp) {
        if synchro.system == GPS_SYSTEM {
            if let Ok(prn) = u8::try_from(synchro.prn) {
                let satellite = TrackedSatellite {
                    cn0_db_hz: synchro.cn0_db_hz,
                    used: synchro.flag_valid_pseudorange,
                    last_seen: now,
                };
                self.gps.insert(prn, satellite);
            }
            return;
        }
        self.others.insert((synchro.system, synchro.prn), now);
    }

    /// Removes satellites last observed more than [`SATELLITE_TTL_US`] before
    /// `now`, or observed in the future after a host clock rollback.
    pub(crate) fn prune_stale(&mut self, now: Timestamp) {
        let is_recent =
            |at: Timestamp| now.0 >= at.0 && now.0.saturating_sub(at.0) <= SATELLITE_TTL_US;
        self.gps.retain(|_, tracked| is_recent(tracked.last_seen));
        self.others.retain(|_, at| is_recent(*at));
    }

    /// Returns `true` if no satellites are currently tracked.
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.gps.is_empty() && self.others.is_empty()
    }

    /// Returns the number of tracked non-GPS satellites.
    #[must_use]
    pub(crate) fn other_constellation_count(&self) -> u64 {
        self.others.len() as u64
    }

    /// Iterates over tracked GPS satellites by PRN. GNSS-SDR does not report
    /// azimuth or elevation, so both angles are `NaN`.
    pub(crate) fn gps_satellites(&self) -> impl ExactSizeIterator<Item = (u8, GnssSatellite)> + '_ {
        self.gps.iter().map(|(&prn, tracked)| {
            let satellite = GnssSatellite {
                cn0: tracked.cn0_db_hz,
                azimuth: f64::NAN,
                elevation: f64::NAN,
                used: u64::from(tracked.used),
            };
            (prn, satellite)
        })
    }

    /// Writes the tracked sky state into `out` stamped with `now`.
    pub(crate) fn write_frame(&self, now: Timestamp, out: &mut Output<GnssSky>) {
        let fixed = GnssSky {
            timestamp: now,
            others: self.other_constellation_count(),
            gps: FrameMap::EMPTY,
        };
        let _ = out.write_with(&fixed, |w| {
            w.map(
                |f| &f.gps,
                self.gps_satellites().len(),
                |m| {
                    for (prn, satellite) in self.gps_satellites() {
                        m.insert(prn, &satellite)?;
                    }
                    Ok(())
                },
            )
        });
    }
}

#[cfg(test)]
mod tests;
