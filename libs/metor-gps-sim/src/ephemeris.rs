//! Where a satellite is, and what its clock reads, from IS-GPS-200 section
//! 20.3.3.

use hifitime::Epoch;

use crate::consts::{EARTH_RATE, MU, RELATIVITY};
use crate::{Prn, V3};

/// Enough Newton steps for any GPS orbit to converge.
const KEPLER_STEPS: usize = 10;

/// One satellite's broadcast orbit and clock. Angles are in radians, distances
/// in meters, and times in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Ephemeris {
    pub prn: Prn,
    /// The orbit's reference time.
    pub toe: Epoch,
    /// The clock's reference time.
    pub toc: Epoch,
    /// Clock bias, drift, and drift rate.
    pub clock: [f64; 3],
    /// L1 group delay.
    pub tgd: f64,
    pub iode: u8,
    pub iodc: u16,
    /// Zero when healthy.
    pub health: u8,
    /// Expected range accuracy (m).
    pub accuracy: f64,
    pub sqrt_a: f64,
    pub eccentricity: f64,
    /// Mean anomaly at `toe`.
    pub m0: f64,
    /// Correction to the mean motion.
    pub delta_n: f64,
    /// Longitude of the ascending node at the week's start, and its rate.
    pub omega0: f64,
    pub omega_dot: f64,
    /// Inclination at `toe`, and its rate.
    pub i0: f64,
    pub i_dot: f64,
    /// Argument of perigee.
    pub perigee: f64,
    /// Cosine and sine corrections to latitude, radius, and inclination.
    pub cuc: f64,
    pub cus: f64,
    pub crc: f64,
    pub crs: f64,
    pub cic: f64,
    pub cis: f64,
}

/// A satellite at one time.
#[derive(Clone, Copy, Debug)]
pub struct SatState {
    /// Position in the Earth-fixed frame at that time (m).
    pub pos_ecef: V3,
    /// How far the satellite's L1 clock is ahead of GPS time (s).
    pub clock: f64,
}

impl Ephemeris {
    /// The satellite `delay` seconds before `t`.
    ///
    /// An `Epoch` holds whole nanoseconds, so the fraction stays in `delay`.
    pub fn at(&self, t: Epoch, delay: f64) -> SatState {
        let tk = (t - self.toe).to_seconds() - delay;
        let anomaly = self.eccentric_anomaly(tk);
        SatState {
            pos_ecef: self.position(tk, anomaly),
            clock: self.clock((t - self.toc).to_seconds() - delay, anomaly),
        }
    }

    /// Seconds of the week at `toe`.
    pub fn toe_of_week(&self) -> f64 {
        self.toe.to_time_of_week().1 as f64 * 1e-9
    }

    fn eccentric_anomaly(&self, tk: f64) -> f64 {
        let a = self.sqrt_a * self.sqrt_a;
        let mean_motion = (MU / (a * a * a)).sqrt() + self.delta_n;
        let mean = self.m0 + mean_motion * tk;
        let e = self.eccentricity;
        (0..KEPLER_STEPS).fold(mean, |ea, _| {
            ea - (ea - e * ea.sin() - mean) / (1.0 - e * ea.cos())
        })
    }

    fn position(&self, tk: f64, anomaly: f64) -> V3 {
        let e = self.eccentricity;
        let (sin_e, cos_e) = anomaly.sin_cos();
        let true_anomaly = ((1.0 - e * e).sqrt() * sin_e).atan2(cos_e - e);
        let phi = true_anomaly + self.perigee;
        let (sin_2phi, cos_2phi) = (2.0 * phi).sin_cos();

        let a = self.sqrt_a * self.sqrt_a;
        let latitude = phi + self.cus * sin_2phi + self.cuc * cos_2phi;
        let radius = a * (1.0 - e * cos_e) + self.crs * sin_2phi + self.crc * cos_2phi;
        let incl = self.i0 + self.i_dot * tk + self.cis * sin_2phi + self.cic * cos_2phi;
        let node =
            self.omega0 + (self.omega_dot - EARTH_RATE) * tk - EARTH_RATE * self.toe_of_week();

        let (sin_u, cos_u) = latitude.sin_cos();
        let (sin_i, cos_i) = incl.sin_cos();
        let (sin_n, cos_n) = node.sin_cos();
        let (x, y) = (radius * cos_u, radius * sin_u);
        V3::from_buf([
            x * cos_n - y * cos_i * sin_n,
            x * sin_n + y * cos_i * cos_n,
            y * sin_i,
        ])
    }

    fn clock(&self, dt: f64, anomaly: f64) -> f64 {
        let [bias, drift, drift_rate] = self.clock;
        let relativity = RELATIVITY * self.eccentricity * self.sqrt_a * anomaly.sin();
        bias + dt * (drift + dt * drift_rate) + relativity - self.tgd
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use crate::reference;

    #[test]
    fn test_orbits_have_the_right_radius() {
        for eph in &reference::broadcast().ephemerides {
            let radius: f64 = eph.at(eph.toe, 0.0).pos_ecef.norm().into_buf();
            assert!((2.60e7..2.72e7).contains(&radius), "{}: {radius}", eph.prn);
        }
    }

    #[test]
    fn test_state_matches_gps_sdr_sim() {
        let (broadcast, reference) = (reference::broadcast(), reference::load());
        assert!(reference.sats.len() > 25);
        for sat in &reference.sats {
            let eph = broadcast.ephemerides.iter().find(|e| e.prn == sat.prn);
            let state = eph.unwrap().at(reference.time, 0.0);
            for (ours, theirs) in state.pos_ecef.into_buf().into_iter().zip(sat.pos_ecef) {
                assert_abs_diff_eq!(ours, theirs, epsilon = 1e-3);
            }
            assert_abs_diff_eq!(state.clock, sat.clock, epsilon = 1e-10);
        }
    }

    #[test]
    fn test_delay_moves_the_satellite_back() {
        let eph = &reference::broadcast().ephemerides[0];
        let x = |delay| eph.at(eph.toe, delay).pos_ecef.into_buf()[0];
        let back = eph
            .at(eph.toe - hifitime::Unit::Second * 1, 0.0)
            .pos_ecef
            .into_buf()[0];
        assert_abs_diff_eq!(x(1.0), back, epsilon = 1e-6);
        // A satellite moves about 3 km/s, so this is half a nanosecond.
        assert_ne!(x(0.0), x(0.5e-9));
    }
}
