//! What GNSS-SDR sends over UDP, as protobuf, and the frames made of it.

use std::collections::BTreeMap;

use metor_fsw_3::Timestamp;
use metor_gnss_contracts::{GnssFix, GnssSatellite};
use prost::Message;

/// How long (µs) a satellite is heard after its last word. Exceeds the 1 s
/// `Monitor.decimation_factor` cadence so scheduling jitter never drops a SV.
const FORGET: i64 = 2_500_000;

/// GNSS-SDR's `MonitorPvt`, ten times a second: what is used of it.
#[derive(Clone, PartialEq, Message)]
pub struct MonitorPvt {
    #[prost(uint32, tag = "1")]
    pub tow_at_current_symbol_ms: u32,
    /// Its covariance in ECEF (m²).
    #[prost(double, tag = "11")]
    pub cov_xx: f64,
    #[prost(double, tag = "12")]
    pub cov_yy: f64,
    #[prost(double, tag = "13")]
    pub cov_zz: f64,
    #[prost(double, tag = "14")]
    pub cov_xy: f64,
    #[prost(double, tag = "15")]
    pub cov_yz: f64,
    #[prost(double, tag = "16")]
    pub cov_zx: f64,
    #[prost(double, tag = "17")]
    pub latitude: f64,
    #[prost(double, tag = "18")]
    pub longitude: f64,
    #[prost(double, tag = "19")]
    pub height: f64,
    #[prost(uint32, tag = "20")]
    pub valid_sats: u32,
    /// RTKLIB's: `0` for no fix.
    #[prost(uint32, tag = "21")]
    pub solution_status: u32,
    #[prost(double, tag = "26")]
    pub pdop: f64,
    #[prost(double, tag = "31")]
    pub vel_e: f64,
    #[prost(double, tag = "32")]
    pub vel_n: f64,
    #[prost(double, tag = "33")]
    pub vel_u: f64,
}

/// GNSS-SDR's `Observables`: what one channel hears, often.
#[derive(Clone, PartialEq, Message)]
pub struct Observables {
    #[prost(message, repeated, tag = "1")]
    pub observable: Vec<GnssSynchro>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GnssSynchro {
    /// `G` for GPS.
    #[prost(string, tag = "1")]
    pub system: String,
    #[prost(uint32, tag = "3")]
    pub prn: u32,
    #[prost(double, tag = "13")]
    pub cn0_db_hz: f64,
    #[prost(bool, tag = "18")]
    pub flag_valid_symbol_output: bool,
    #[prost(bool, tag = "24")]
    pub flag_valid_pseudorange: bool,
}

/// The fix in a packet, or none if it cannot be read.
pub fn fix(packet: &[u8], now: Timestamp) -> Option<GnssFix> {
    if packet.is_empty() {
        return None;
    }
    let pvt = MonitorPvt::decode(packet).ok()?;
    let [east, north, up] = enu_variances(&pvt);
    Some(GnssFix {
        timestamp: now,
        valid: (pvt.solution_status != 0 && pvt.valid_sats >= 4).into(),
        tow: f64::from(pvt.tow_at_current_symbol_ms) * 1e-3,
        latitude: pvt.latitude,
        longitude: pvt.longitude,
        height: pvt.height,
        vel_ned: [pvt.vel_n, pvt.vel_e, -pvt.vel_u],
        horizontal_error: (east + north).max(0.0).sqrt(),
        vertical_error: up.max(0.0).sqrt(),
        speed_error: f64::NAN,
        pdop: pvt.pdop,
        satellites: pvt.valid_sats.into(),
    })
}

/// The variances (m²) east, north, and up.
fn enu_variances(pvt: &MonitorPvt) -> [f64; 3] {
    let (latitude, longitude) = (pvt.latitude.to_radians(), pvt.longitude.to_radians());
    let (sin_lat, cos_lat) = latitude.sin_cos();
    let (sin_lon, cos_lon) = longitude.sin_cos();
    let axes = [
        [-sin_lon, cos_lon, 0.0],
        [-sin_lat * cos_lon, -sin_lat * sin_lon, cos_lat],
        [cos_lat * cos_lon, cos_lat * sin_lon, sin_lat],
    ];
    let covariance = [
        [pvt.cov_xx, pvt.cov_xy, pvt.cov_zx],
        [pvt.cov_xy, pvt.cov_yy, pvt.cov_yz],
        [pvt.cov_zx, pvt.cov_yz, pvt.cov_zz],
    ];
    axes.map(|axis| {
        let spread = covariance.map(|row| dot(row, axis));
        dot(axis, spread)
    })
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// A satellite as last heard.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Heard {
    cn0: f64,
    used: bool,
    at: Timestamp,
}

/// The satellites heard in the last second.
#[derive(Default)]
pub struct Sky {
    gps: BTreeMap<u8, Heard>,
    /// Others, by system and number.
    others: BTreeMap<(String, u32), Timestamp>,
}

impl Sky {
    /// Adds what a packet says, and returns false if it cannot be read.
    pub fn hear(&mut self, packet: &[u8], now: Timestamp) -> bool {
        if packet.is_empty() {
            return false;
        }
        let Ok(observables) = Observables::decode(packet) else {
            return false;
        };
        let tracked = observables.observable.into_iter();
        for synchro in tracked.filter(|synchro| synchro.flag_valid_symbol_output) {
            self.add(synchro, now);
        }
        true
    }

    fn add(&mut self, synchro: GnssSynchro, now: Timestamp) {
        if synchro.system == "G" {
            if let Ok(prn) = u8::try_from(synchro.prn) {
                let heard = Heard {
                    cn0: synchro.cn0_db_hz,
                    used: synchro.flag_valid_pseudorange,
                    at: now,
                };
                self.gps.insert(prn, heard);
            }
            return;
        }
        self.others.insert((synchro.system, synchro.prn), now);
    }

    /// Forgets what was last heard over `FORGET` µs before `now`.
    pub fn forget(&mut self, now: Timestamp) {
        let recent = |at: Timestamp| now.0.saturating_sub(at.0) <= FORGET;
        self.gps.retain(|_, heard| recent(heard.at));
        self.others.retain(|_, at| recent(*at));
    }

    pub fn others(&self) -> u64 {
        self.others.len() as u64
    }

    /// The GPS satellites, by PRN. GNSS-SDR does not say where they are.
    pub fn gps(&self) -> impl ExactSizeIterator<Item = (u8, GnssSatellite)> + '_ {
        self.gps.iter().map(|(prn, heard)| {
            let satellite = GnssSatellite {
                cn0: heard.cn0,
                azimuth: f64::NAN,
                elevation: f64::NAN,
                used: heard.used.into(),
            };
            (*prn, satellite)
        })
    }
}

#[cfg(test)]
mod tests;
