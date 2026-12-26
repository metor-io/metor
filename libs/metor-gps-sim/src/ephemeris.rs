//! Broadcast GPS orbit and clock evaluation from IS-GPS-200 section 20.3.3.

use hifitime::Epoch;

use crate::consts::{EARTH_MU, EARTH_ROTATION_RATE_RAD_S, RELATIVISTIC_CLOCK_FACTOR};
use crate::{Prn, Vec3};

/// Newton-Raphson iterations for Kepler's equation (converges to `f64` precision for GPS orbits).
const KEPLER_STEPS: usize = 5;

/// Broadcast satellite clock polynomial coefficients ($a_{f0}, a_{f1}, a_{f2}$).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SatelliteClock {
    /// Clock bias $a_{f0}$ (s).
    pub bias_s: f64,
    /// Clock drift $a_{f1}$ (s/s).
    pub drift_s_per_s: f64,
    /// Clock drift rate $a_{f2}$ (s/s²).
    pub drift_rate_s_per_s2: f64,
}

/// One GPS satellite's broadcast Keplerian ephemeris and clock parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct Ephemeris {
    /// Satellite PRN (`1..=32`).
    pub prn: Prn,
    /// Orbit reference epoch ($t_{oe}$, GPST).
    pub toe: Epoch,
    /// Clock reference epoch ($t_{oc}$, GPST).
    pub toc: Epoch,
    /// Broadcast satellite clock polynomial.
    pub clock: SatelliteClock,
    /// L1/L2 group delay differential $T_{GD}$ (s).
    pub tgd: f64,
    /// Issue of data, ephemeris (8-bit).
    pub iode: u8,
    /// Issue of data, clock (10-bit).
    pub iodc: u16,
    /// 6-bit SV health word (`0` when healthy).
    pub health: u8,
    /// User range accuracy (m).
    pub accuracy: f64,
    /// Square root of semi-major axis $\sqrt{A}$ (√m).
    pub sqrt_a: f64,
    /// Orbital eccentricity $e$ (dimensionless).
    pub eccentricity: f64,
    /// Mean anomaly $M_0$ at `toe` (rad).
    pub m0: f64,
    /// Mean motion difference $\Delta n$ (rad/s).
    pub delta_n: f64,
    /// Longitude of ascending node $\Omega_0$ at weekly epoch (rad).
    pub omega0: f64,
    /// Rate of right ascension $\dot{\Omega}$ (rad/s).
    pub omega_dot: f64,
    /// Inclination $i_0$ at `toe` (rad).
    pub i0: f64,
    /// Rate of inclination angle $IDOT$ (rad/s).
    pub i_dot: f64,
    /// Argument of perigee $\omega$ (rad).
    pub perigee: f64,
    /// Cosine harmonic correction to argument of latitude $C_{uc}$ (rad).
    pub cuc: f64,
    /// Sine harmonic correction to argument of latitude $C_{us}$ (rad).
    pub cus: f64,
    /// Cosine harmonic correction to orbit radius $C_{rc}$ (m).
    pub crc: f64,
    /// Sine harmonic correction to orbit radius $C_{rs}$ (m).
    pub crs: f64,
    /// Cosine harmonic correction to inclination $C_{ic}$ (rad).
    pub cic: f64,
    /// Sine harmonic correction to inclination $C_{is}$ (rad).
    pub cis: f64,
}

/// A satellite's ECEF position and L1 clock offset at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SatelliteState {
    /// Position in the Earth-fixed frame at transmission time (m).
    pub position_ecef: Vec3,
    /// How far the satellite's L1 clock is ahead of GPS time (s).
    pub clock_offset_s: f64,
}

impl Ephemeris {
    /// Returns `true` if the broadcast SV health word indicates a healthy satellite (`0`).
    #[must_use]
    pub const fn is_healthy(&self) -> bool {
        self.health == 0
    }

    /// Evaluates the satellite state `delay_s` seconds **before** `epoch`.
    ///
    /// Keeping sub-millisecond signal travel times in `delay_s` preserves `f64` picosecond
    /// precision rather than rounding to `Epoch`'s integer nanosecond resolution.
    #[must_use]
    pub fn state_before(&self, epoch: Epoch, delay_s: f64) -> SatelliteState {
        let tk = (epoch - self.toe).to_seconds() - delay_s;
        let anomaly = self.eccentric_anomaly(tk);
        SatelliteState {
            position_ecef: self.position_ecef(tk, anomaly),
            clock_offset_s: self.clock_offset_s((epoch - self.toc).to_seconds() - delay_s, anomaly),
        }
    }

    /// Seconds of the GPS week at `toe`.
    fn toe_seconds_of_week(&self) -> f64 {
        self.toe.to_time_of_week().1 as f64 * 1e-9
    }

    fn eccentric_anomaly(&self, tk: f64) -> f64 {
        let a = self.sqrt_a * self.sqrt_a;
        let mean_motion = (EARTH_MU / (a * a * a)).sqrt() + self.delta_n;
        let mean = self.m0 + mean_motion * tk;
        let e = self.eccentricity;
        (0..KEPLER_STEPS).fold(mean, |ea, _| {
            ea - (ea - e * ea.sin() - mean) / (1.0 - e * ea.cos())
        })
    }

    fn position_ecef(&self, tk: f64, anomaly: f64) -> Vec3 {
        let e = self.eccentricity;
        let (sin_e, cos_e) = anomaly.sin_cos();
        let true_anomaly = ((1.0 - e * e).sqrt() * sin_e).atan2(cos_e - e);
        let phi = true_anomaly + self.perigee;
        let (sin_2phi, cos_2phi) = (2.0 * phi).sin_cos();

        let a = self.sqrt_a * self.sqrt_a;
        let latitude = phi + self.cus * sin_2phi + self.cuc * cos_2phi;
        let radius = a * (1.0 - e * cos_e) + self.crs * sin_2phi + self.crc * cos_2phi;
        let incl = self.i0 + self.i_dot * tk + self.cis * sin_2phi + self.cic * cos_2phi;
        let node = self.omega0 + (self.omega_dot - EARTH_ROTATION_RATE_RAD_S) * tk
            - EARTH_ROTATION_RATE_RAD_S * self.toe_seconds_of_week();

        let (sin_u, cos_u) = latitude.sin_cos();
        let (sin_i, cos_i) = incl.sin_cos();
        let (sin_n, cos_n) = node.sin_cos();
        let (x, y) = (radius * cos_u, radius * sin_u);
        Vec3::from_buf([
            x * cos_n - y * cos_i * sin_n,
            x * sin_n + y * cos_i * cos_n,
            y * sin_i,
        ])
    }

    fn clock_offset_s(&self, dt: f64, anomaly: f64) -> f64 {
        let relativity =
            RELATIVISTIC_CLOCK_FACTOR * self.eccentricity * self.sqrt_a * anomaly.sin();
        self.clock.bias_s
            + dt * (self.clock.drift_s_per_s + dt * self.clock.drift_rate_s_per_s2)
            + relativity
            - self.tgd
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use crate::reference;

    #[test]
    fn test_orbits_have_the_right_radius() {
        for eph in &reference::broadcast().ephemerides {
            let radius: f64 = eph
                .state_before(eph.toe, 0.0)
                .position_ecef
                .norm()
                .into_buf();
            assert!((2.60e7..2.72e7).contains(&radius), "{}: {radius}", eph.prn);
        }
    }

    #[test]
    fn test_state_matches_gps_sdr_sim() {
        let (broadcast, reference) = (reference::broadcast(), reference::load());
        assert!(reference.sats.len() > 25);
        for sat in &reference.sats {
            let eph = broadcast.ephemerides.iter().find(|e| e.prn == sat.prn);
            let state = eph.unwrap().state_before(reference.time, 0.0);
            for (ours, theirs) in state.position_ecef.into_buf().into_iter().zip(sat.pos_ecef) {
                assert_abs_diff_eq!(ours, theirs, epsilon = 1e-3);
            }
            assert_abs_diff_eq!(state.clock_offset_s, sat.clock, epsilon = 1e-10);
        }
    }

    #[test]
    fn test_delay_moves_the_satellite_back() {
        let eph = &reference::broadcast().ephemerides[0];
        let x = |delay| eph.state_before(eph.toe, delay).position_ecef.into_buf()[0];
        let back = eph
            .state_before(eph.toe - hifitime::Unit::Second * 1, 0.0)
            .position_ecef
            .into_buf()[0];
        assert_abs_diff_eq!(x(1.0), back, epsilon = 1e-6);
        // A satellite moves about 3 km/s, so this is half a nanosecond.
        assert_ne!(x(0.0), x(0.5e-9));
    }
}
