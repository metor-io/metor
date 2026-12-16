//! Delays through the atmosphere.

use std::f64::consts::TAU;

use crate::Epoch;
use crate::broadcast::Klobuchar;
use crate::consts::{GPS_PI, SPEED_OF_LIGHT};
use crate::geodesy::{Geodetic, LookAngles, MEAN_RADIUS};

/// Relative humidity of the standard atmosphere.
const HUMIDITY: f64 = 0.7;
/// Where the troposphere, and the air's water, ends (m).
const TROPOPAUSE: f64 = 11_000.0;
const DAY: f64 = 86_400.0;

/// The altitude where electrons are densest, and how fast they thin (m).
const PEAK: f64 = 420e3;
const SCALE_HEIGHT: f64 = 100e3;
/// The ionosphere's top (m).
const TOP: f64 = 2_000e3;
/// Below this altitude all of the ionosphere is overhead, so Klobuchar's model
/// applies. The models blend over the next 100 km.
const ORBIT_START: f64 = 100e3;
const ORBIT_BLEND: f64 = 100e3;
/// Enough to integrate along any ray to within a percent.
const RAY_STEPS: u32 = 64;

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
    let thinning = 1.0 - 2.2557e-5 * altitude;
    if thinning <= 0.0 {
        return 0.0;
    }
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

/// The ionosphere's delay (s) to a receiver at any altitude.
pub fn ionosphere(klobuchar: &Klobuchar, receiver: &Geodetic, look: &LookAngles, t: Epoch) -> f64 {
    let in_orbit = smooth((receiver.altitude - ORBIT_START) / ORBIT_BLEND);
    let from_ground = match in_orbit {
        1.0 => 0.0,
        _ => klobuchar.delay(receiver, look, t),
    };
    let from_orbit = match in_orbit {
        0.0 => 0.0,
        _ => klobuchar.overhead(receiver, t) * slant_fraction(receiver.altitude, look.elevation),
    };
    from_ground + (from_orbit - from_ground) * in_orbit
}

/// Rises from 0 to 1 as `x` does, with no sudden start or stop.
pub(crate) fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// The electrons along a ray from `altitude`, over those straight up from the
/// ground.
fn slant_fraction(altitude: f64, elevation: f64) -> f64 {
    if altitude >= TOP {
        return 0.0;
    }
    let (sin, cos) = elevation.sin_cos();
    let start = MEAN_RADIUS + altitude;
    let length = ((MEAN_RADIUS + TOP).powi(2) - (start * cos).powi(2)).sqrt() - start * sin;
    let step = length / f64::from(RAY_STEPS);
    let density_at = |n: u32| {
        let along = (f64::from(n) + 0.5) * step;
        let radius = (start * start + along * along + 2.0 * start * along * sin).sqrt();
        density(radius - MEAN_RADIUS)
    };
    let electrons: f64 = (0..RAY_STEPS).map(density_at).sum();
    electrons * step / (SCALE_HEIGHT * (up_to(f64::INFINITY) - up_to(0.0)))
}

/// Chapman's profile of electron density.
fn density(altitude: f64) -> f64 {
    let z = (altitude - PEAK) / SCALE_HEIGHT;
    (1.0 - z - (-z).exp()).exp()
}

/// The profile's integral up to an altitude, over the scale height.
fn up_to(altitude: f64) -> f64 {
    (1.0 - (-(altitude - PEAK) / SCALE_HEIGHT).exp()).exp()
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
        let obliquity = 1.0 + 16.0 * (0.53 - elevation).powi(3);
        obliquity * self.vertical_at(pierce_lat, pierce_lon, t)
    }

    /// The delay straight up (s) through all of the ionosphere.
    fn overhead(&self, receiver: &Geodetic, t: Epoch) -> f64 {
        let latitude = receiver.latitude / GPS_PI;
        self.vertical_at(latitude, receiver.longitude / GPS_PI, t)
    }

    /// The delay straight up (s), at a position in semicircles.
    fn vertical_at(&self, latitude: f64, longitude: f64, t: Epoch) -> f64 {
        let magnetic_lat = latitude + 0.064 * ((longitude - 1.617) * GPS_PI).cos();
        let second_of_day = (t.to_time_of_week().1 as f64 * 1e-9) % DAY;
        let local_time = (DAY / 2.0 * longitude + second_of_day).rem_euclid(DAY);
        self.vertical(magnetic_lat, local_time)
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

    /// Standard Saastamoinen values (RTKLIB `tropmodel` at 45° latitude,
    /// sea level, 15 °C, 70% RH, 1013.25 hPa: dry 2.3070 m + wet 0.1205 m).
    #[test]
    fn test_troposphere_matches_saastamoinen() {
        let mid_lat = std::f64::consts::FRAC_PI_4;
        assert_abs_diff_eq!(dry_zenith(&at(mid_lat, 0.0)), 2.3070, epsilon = 1e-3);
        assert_abs_diff_eq!(wet_zenith(&at(mid_lat, 0.0)), 0.1205, epsilon = 1e-3);
        assert_abs_diff_eq!(
            troposphere(&at(mid_lat, 0.0), &UP) * SPEED_OF_LIGHT,
            2.4275,
            epsilon = 1e-3
        );
        assert_abs_diff_eq!(dry_zenith(&at(mid_lat, 1_000.0)), 2.0468, epsilon = 1e-3);
        // At ~3,571 km altitude the Saastamoinen gravity denominator crosses
        // zero; dry zenith must stay 0 rather than 0/0 = NaN.
        for altitude in [50e3, 3_571_428.571_428_571, 20_200e3] {
            assert_eq!(zenith(altitude), 0.0);
        }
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

    fn noon() -> Epoch {
        Epoch::from_time_of_week(2190, 14 * 3_600_000_000_000, TimeScale::GPST)
    }

    /// The test file's terms, which take long to parse.
    const KLOBUCHAR: Klobuchar = Klobuchar {
        alpha: [0.1211e-7, -0.7451e-8, -0.5960e-7, 0.1192e-6],
        beta: [0.1167e6, -0.2458e6, -0.6554e5, 0.1114e7],
    };

    fn iono(altitude: f64, elevation: f64) -> f64 {
        let look = LookAngles {
            elevation: elevation.to_radians(),
            ..UP
        };
        ionosphere(&KLOBUCHAR, &at(0.2, altitude), &look, noon())
    }

    #[test]
    fn test_ionosphere_fades_with_altitude() {
        let table = [
            (200e3, 1.0),
            (300e3, 0.96),
            (400e3, 0.71),
            (500e3, 0.36),
            (600e3, 0.15),
            (800e3, 0.02),
        ];
        for (altitude, expected) in table {
            let found = slant_fraction(altitude, FRAC_PI_2);
            assert_abs_diff_eq!(found, expected, epsilon = 0.01);
        }
        assert_eq!(iono(TOP, 45.0), 0.0);
    }

    #[test]
    fn test_ionosphere_is_klobuchar_near_the_ground() {
        let klobuchar = reference::broadcast().klobuchar;
        let expected = klobuchar.delay(&at(0.2, 10e3), &UP, noon());
        assert_eq!(iono(10e3, 90.0), expected);
        assert_abs_diff_eq!(iono(250e3, 90.0) / expected, 1.0, epsilon = 0.1);
    }

    #[test]
    fn test_ionosphere_never_steps() {
        let nanoseconds = |altitude: f64, elevation: f64| iono(altitude, elevation) * 1e9;
        for n in 0..3_000 {
            let elevation = -15.0 + f64::from(n) * 0.01;
            let step = nanoseconds(400e3, elevation + 0.01) - nanoseconds(400e3, elevation);
            assert!(step.abs() < 0.2, "{step} ns at {elevation}°");
        }
        for n in 0..1_500 {
            let altitude = 90e3 + f64::from(n) * 100.0;
            let step = nanoseconds(altitude + 100.0, 30.0) - nanoseconds(altitude, 30.0);
            assert!(step.abs() < 0.1, "{step} ns at {altitude} m");
        }
    }

    #[test]
    fn test_ionosphere_is_thickest_below_the_horizontal() {
        assert!(iono(400e3, -10.0) > iono(400e3, 0.0));
        assert!(iono(400e3, 0.0) > 2.0 * iono(400e3, 90.0));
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
