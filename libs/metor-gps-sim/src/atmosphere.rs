//! Delays through the atmosphere.

use std::f64::consts::TAU;

use crate::Epoch;
use crate::broadcast::Klobuchar;
use crate::consts::{GPS_PI, SPEED_OF_LIGHT};
use crate::geodesy::{Geodetic, LookAngles};

/// Relative humidity of the standard atmosphere.
const HUMIDITY: f64 = 0.7;
/// Where the troposphere, and the air's water, ends (m).
const TROPOPAUSE: f64 = 11_000.0;
const DAY: f64 = 86_400.0;

/// The troposphere's model breaks down below this elevation.
const LOWEST: f64 = 3.0 * GPS_PI / 180.0;

/// The troposphere's delay (s), by Saastamoinen's model of a standard
/// atmosphere.
pub fn troposphere(receiver: &Geodetic, look: &LookAngles) -> f64 {
    let zenith = dry_zenith(receiver) + wet_zenith(receiver);
    zenith / look.elevation.max(LOWEST).sin() / SPEED_OF_LIGHT
}

/// The dry air's delay straight up (m).
fn dry_zenith(receiver: &Geodetic) -> f64 {
    let altitude = receiver.altitude.max(0.0);
    let thinning = (1.0 - 2.2557e-5 * altitude).max(0.0);
    let pressure = 1013.25 * thinning.powf(5.2568);
    let gravity = 1.0 - 0.00266 * (2.0 * receiver.latitude).cos() - 0.00028 * altitude / 1e3;
    0.0022768 * pressure / gravity
}

/// The water vapor's delay straight up (m).
fn wet_zenith(receiver: &Geodetic) -> f64 {
    let altitude = receiver.altitude.max(0.0);
    if altitude > TROPOPAUSE {
        return 0.0;
    }
    let temperature = 15.0 - 6.5e-3 * altitude + 273.16;
    let vapor = 6.108 * HUMIDITY * ((17.15 * temperature - 4684.0) / (temperature - 38.45)).exp();
    0.002277 * (1255.0 / temperature + 0.05) * vapor
}

impl Klobuchar {
    /// The ionosphere's delay (s) to a receiver near the ground at `t`, from
    /// IS-GPS-200 section 20.3.3.5.2.5.
    pub fn delay(&self, receiver: &Geodetic, look: &LookAngles, t: Epoch) -> f64 {
        // Angles here are in semicircles, as the spec gives them.
        let elevation = look.elevation.max(0.0) / GPS_PI;
        let psi = 0.0137 / (elevation + 0.11) - 0.022;
        let pierce_lat =
            (receiver.latitude / GPS_PI + psi * look.azimuth.cos()).clamp(-0.416, 0.416);
        let pierce_lon =
            receiver.longitude / GPS_PI + psi * look.azimuth.sin() / (pierce_lat * GPS_PI).cos();
        let magnetic_lat = pierce_lat + 0.064 * ((pierce_lon - 1.617) * GPS_PI).cos();

        let second_of_day = (t.to_time_of_week().1 as f64 * 1e-9) % DAY;
        let local_time = (DAY / 2.0 * pierce_lon + second_of_day).rem_euclid(DAY);
        let obliquity = 1.0 + 16.0 * (0.53 - elevation).powi(3);
        obliquity * self.vertical(magnetic_lat, local_time)
    }

    /// The delay straight up (s), at a magnetic latitude in semicircles and a
    /// local time in seconds.
    fn vertical(&self, magnetic_lat: f64, local_time: f64) -> f64 {
        const NIGHT: f64 = 5e-9;
        let amplitude = polynomial(&self.alpha, magnetic_lat).max(0.0);
        let period = polynomial(&self.beta, magnetic_lat).max(72_000.0);
        let phase = TAU * (local_time - 50_400.0) / period;
        if phase.abs() >= 1.57 {
            return NIGHT;
        }
        NIGHT + amplitude * (1.0 - phase.powi(2) / 2.0 + phase.powi(4) / 24.0)
    }
}

fn polynomial(terms: &[f64; 4], x: f64) -> f64 {
    terms.iter().rev().fold(0.0, |sum, term| sum * x + term)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use approx::assert_abs_diff_eq;
    use hifitime::TimeScale;

    use super::*;
    use crate::reference;

    const UP: LookAngles = LookAngles {
        azimuth: 0.0,
        elevation: FRAC_PI_2,
    };

    fn at(latitude: f64, altitude: f64) -> Geodetic {
        Geodetic {
            latitude,
            longitude: 0.0,
            altitude,
        }
    }

    fn zenith(altitude: f64) -> f64 {
        troposphere(&at(0.6, altitude), &UP) * SPEED_OF_LIGHT
    }

    #[test]
    fn test_troposphere_at_sea_level() {
        assert!((2.3..2.6).contains(&zenith(0.0)), "{}", zenith(0.0));
        assert_eq!(zenith(-50.0), zenith(0.0));
    }

    #[test]
    fn test_troposphere_thins_to_nothing() {
        let delays: Vec<f64> = (0..100).map(|km| zenith(f64::from(km) * 1e3)).collect();
        assert!(delays.is_sorted_by(|low, high| low >= high), "{delays:?}");
        assert!(delays.iter().all(|delay| *delay >= 0.0));
        assert_eq!(zenith(400e3), 0.0);
    }

    #[test]
    fn test_troposphere_grows_toward_the_horizon() {
        let low = LookAngles {
            elevation: 30f64.to_radians(),
            ..UP
        };
        let site = at(0.6, 0.0);
        let ratio = troposphere(&site, &low) / troposphere(&site, &UP);
        assert_abs_diff_eq!(ratio, 2.0, epsilon = 1e-12);
    }

    #[test]
    fn test_delays_stay_finite_below_the_horizontal() {
        let below = LookAngles {
            elevation: -20f64.to_radians(),
            ..UP
        };
        let t = Epoch::from_time_of_week(2190, 0, TimeScale::GPST);
        let iono = reference::broadcast()
            .klobuchar
            .delay(&at(0.6, 10e3), &below, t);
        assert!(iono > 0.0 && iono < 1e-6, "{iono}");
        let tropo = troposphere(&at(0.6, 10e3), &below);
        assert!(tropo > 0.0 && tropo < 1e-6, "{tropo}");
    }

    #[test]
    fn test_ionosphere_at_night_and_noon() {
        let klobuchar = reference::broadcast().klobuchar;
        let at_hour = |hour: u64| {
            let t = Epoch::from_time_of_week(2190, hour * 3_600_000_000_000, TimeScale::GPST);
            klobuchar.delay(&at(0.2, 0.0), &UP, t)
        };
        let obliquity = 1.0 + 16.0 * 0.03f64.powi(3);
        assert_abs_diff_eq!(at_hour(2), 5e-9 * obliquity, epsilon = 1e-13);
        assert!(at_hour(14) > 2.0 * at_hour(2));
    }
}
