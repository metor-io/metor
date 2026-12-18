//! Tropospheric (Saastamoinen) and ionospheric (Klobuchar + Chapman orbital) signal delays.

use std::f64::consts::TAU;

use crate::Epoch;
use crate::broadcast::Klobuchar;
use crate::consts::{GPS_PI, SPEED_OF_LIGHT_MPS};
use crate::geodesy::{EARTH_MEAN_RADIUS_M, Geodetic, LookAngles};

/// Standard-atmosphere relative humidity.
const RELATIVE_HUMIDITY: f64 = 0.7;
/// Tropopause altitude where water vapor drops to zero (m).
const TROPOPAUSE_M: f64 = 11_000.0;
/// Seconds in a solar day.
const SECONDS_PER_DAY: f64 = 86_400.0;
/// Nanoseconds in a solar day (exact integer modulo before float conversion).
const NANOS_PER_DAY: u64 = 86_400_000_000_000;

/// Chapman ionospheric peak electron-density altitude and scale height (m).
const PEAK_ALTITUDE_M: f64 = 420e3;
const SCALE_HEIGHT_M: f64 = 100e3;
/// Upper integration limit of the ionosphere (m).
const IONOSPHERE_TOP_M: f64 = 2_000e3;
/// Altitude below which the ground Klobuchar model applies exclusively; above this,
/// ground and orbital Chapman models blend smoothly over `ORBIT_BLEND_M`.
const ORBIT_START_M: f64 = 100e3;
const ORBIT_BLEND_M: f64 = 100e3;
/// Midpoint-rule integration steps along the slant ray (accurate within ~1%).
const RAY_STEPS: u32 = 64;

/// Minimum elevation clamped in the troposphere mapping function (3° in rad).
const MIN_TROPO_ELEVATION_RAD: f64 = 3.0 * GPS_PI / 180.0;

/// Computes the Saastamoinen tropospheric signal delay (s) for a standard atmosphere.
#[must_use]
pub fn tropospheric_delay_s(receiver: Geodetic, look: LookAngles) -> f64 {
    let zenith_m = dry_zenith_m(receiver) + wet_zenith_m(receiver);
    zenith_m / look.elevation_rad.max(MIN_TROPO_ELEVATION_RAD).sin() / SPEED_OF_LIGHT_MPS
}

impl Geodetic {
    /// Computes the Saastamoinen tropospheric signal delay (s) along `look`.
    #[must_use]
    pub fn tropospheric_delay_s(self, look: LookAngles) -> f64 {
        tropospheric_delay_s(self, look)
    }
}

/// Hydrostatic (dry air) zenith delay (m).
fn dry_zenith_m(receiver: Geodetic) -> f64 {
    let altitude = receiver.altitude_m.max(0.0);
    let thinning = 1.0 - 2.2557e-5 * altitude;
    if thinning <= 0.0 {
        return 0.0;
    }
    let pressure = 1013.25 * thinning.powf(5.2568);
    let gravity = 1.0 - 0.00266 * (2.0 * receiver.latitude_rad).cos() - 0.00028 * altitude / 1e3;
    0.0022768 * pressure / gravity
}

/// Wet (water vapor) zenith delay (m).
fn wet_zenith_m(receiver: Geodetic) -> f64 {
    let altitude = receiver.altitude_m.max(0.0);
    if altitude > TROPOPAUSE_M {
        return 0.0;
    }
    let temperature = 15.0 - 6.5e-3 * altitude + 273.16;
    let vapor =
        6.108 * RELATIVE_HUMIDITY * ((17.15 * temperature - 4684.0) / (temperature - 38.45)).exp();
    0.002277 * (1255.0 / temperature + 0.05) * vapor
}

/// Cubic Hermite smoothstep from `0.0` to `1.0` over `[0.0, 1.0]`.
pub(crate) fn smoothstep(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Ratio of integrated electron content along a ray from `altitude_m` at `elevation_rad`
/// to the vertical column integral from the ground.
fn slant_fraction(altitude_m: f64, elevation_rad: f64) -> f64 {
    if altitude_m >= IONOSPHERE_TOP_M {
        return 0.0;
    }
    let (sin, cos) = elevation_rad.sin_cos();
    let start = EARTH_MEAN_RADIUS_M + altitude_m;
    let length = ((EARTH_MEAN_RADIUS_M + IONOSPHERE_TOP_M).powi(2) - (start * cos).powi(2)).sqrt()
        - start * sin;
    let step = length / f64::from(RAY_STEPS);
    let density_at = |n: u32| {
        let along = (f64::from(n) + 0.5) * step;
        let radius = (start * start + along * along + 2.0 * start * along * sin).sqrt();
        chapman_density(radius - EARTH_MEAN_RADIUS_M)
    };
    let electrons: f64 = (0..RAY_STEPS).map(density_at).sum();
    electrons * step / (SCALE_HEIGHT_M * (chapman_integral(f64::INFINITY) - chapman_integral(0.0)))
}

/// Chapman normalized electron density profile.
fn chapman_density(altitude_m: f64) -> f64 {
    let z = (altitude_m - PEAK_ALTITUDE_M) / SCALE_HEIGHT_M;
    (1.0 - z - (-z).exp()).exp()
}

/// Antiderivative of [`chapman_density`] divided by [`SCALE_HEIGHT_M`].
fn chapman_integral(altitude_m: f64) -> f64 {
    (1.0 - (-(altitude_m - PEAK_ALTITUDE_M) / SCALE_HEIGHT_M).exp()).exp()
}

impl Klobuchar {
    /// Computes the ionospheric group delay (s) for a receiver at any altitude, smoothly
    /// blending the ground IS-GPS-200 Klobuchar model into a Chapman orbital ray integral
    /// between 100 km and 200 km altitude.
    #[must_use]
    pub fn ionospheric_delay_s(&self, receiver: Geodetic, look: LookAngles, epoch: Epoch) -> f64 {
        if receiver.altitude_m <= ORBIT_START_M {
            return self.ground_delay_s(receiver, look, epoch);
        }
        let from_orbit =
            self.overhead_delay_s(receiver, epoch) * slant_fraction(receiver.altitude_m, look.elevation_rad);
        if receiver.altitude_m >= ORBIT_START_M + ORBIT_BLEND_M {
            return from_orbit;
        }
        let blend = smoothstep((receiver.altitude_m - ORBIT_START_M) / ORBIT_BLEND_M);
        let from_ground = self.ground_delay_s(receiver, look, epoch);
        from_ground + (from_orbit - from_ground) * blend
    }

    /// Computes the ground-receiver ionospheric group delay (s) from IS-GPS-200 section
    /// 20.3.3.5.2.5.
    #[must_use]
    pub fn ground_delay_s(&self, receiver: Geodetic, look: LookAngles, epoch: Epoch) -> f64 {
        // Angles here are in semicircles, matching IS-GPS-200.
        let elevation = look.elevation_rad.max(0.0) / GPS_PI;
        let psi = 0.0137 / (elevation + 0.11) - 0.022;
        let pierce_lat = (receiver.latitude_rad / GPS_PI + psi * look.azimuth_rad.cos())
            .clamp(-0.416, 0.416);
        let pierce_lon = receiver.longitude_rad / GPS_PI
            + psi * look.azimuth_rad.sin() / (pierce_lat * GPS_PI).cos();
        let obliquity = 1.0 + 16.0 * (0.53 - elevation).powi(3);
        obliquity * self.vertical_delay_at(pierce_lat, pierce_lon, epoch)
    }

    /// Vertical delay (s) through the full ionosphere directly overhead `receiver`.
    fn overhead_delay_s(&self, receiver: Geodetic, epoch: Epoch) -> f64 {
        self.vertical_delay_at(
            receiver.latitude_rad / GPS_PI,
            receiver.longitude_rad / GPS_PI,
            epoch,
        )
    }

    /// Vertical delay (s) at a pierce point specified in semicircles.
    fn vertical_delay_at(&self, latitude_sc: f64, longitude_sc: f64, epoch: Epoch) -> f64 {
        let magnetic_lat = latitude_sc + 0.064 * ((longitude_sc - 1.617) * GPS_PI).cos();
        // Perform day modulo in exact integer nanoseconds before converting to f64 seconds.
        let second_of_day = (epoch.to_time_of_week().1 % NANOS_PER_DAY) as f64 * 1e-9;
        let local_time =
            (SECONDS_PER_DAY / 2.0 * longitude_sc + second_of_day).rem_euclid(SECONDS_PER_DAY);
        self.vertical_delay(magnetic_lat, local_time)
    }

    /// Vertical delay (s) at a geomagnetic latitude (semicircles) and local time (s).
    fn vertical_delay(&self, magnetic_lat_sc: f64, local_time_s: f64) -> f64 {
        const NIGHT_DELAY_S: f64 = 5e-9;
        let amplitude = horner(&self.alpha, magnetic_lat_sc).max(0.0);
        let period = horner(&self.beta, magnetic_lat_sc).max(72_000.0);
        let phase = TAU * (local_time_s - 50_400.0) / period;
        if phase.abs() >= 1.57 {
            return NIGHT_DELAY_S;
        }
        NIGHT_DELAY_S + amplitude * (1.0 - phase.powi(2) / 2.0 + phase.powi(4) / 24.0)
    }
}

fn horner(terms: &[f64; 4], x: f64) -> f64 {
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
        azimuth_rad: 0.0,
        elevation_rad: FRAC_PI_2,
    };

    fn at(latitude_rad: f64, altitude_m: f64) -> Geodetic {
        Geodetic::from_radians(latitude_rad, 0.0, altitude_m)
    }

    fn zenith(altitude_m: f64) -> f64 {
        tropospheric_delay_s(at(0.6, altitude_m), UP) * SPEED_OF_LIGHT_MPS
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
        assert_abs_diff_eq!(dry_zenith_m(at(mid_lat, 0.0)), 2.3070, epsilon = 1e-3);
        assert_abs_diff_eq!(wet_zenith_m(at(mid_lat, 0.0)), 0.1205, epsilon = 1e-3);
        assert_abs_diff_eq!(
            tropospheric_delay_s(at(mid_lat, 0.0), UP) * SPEED_OF_LIGHT_MPS,
            2.4275,
            epsilon = 1e-3
        );
        assert_abs_diff_eq!(dry_zenith_m(at(mid_lat, 1_000.0)), 2.0468, epsilon = 1e-3);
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
            elevation_rad: 30f64.to_radians(),
            ..UP
        };
        let site = at(0.6, 0.0);
        let ratio = tropospheric_delay_s(site, low) / tropospheric_delay_s(site, UP);
        assert_abs_diff_eq!(ratio, 2.0, epsilon = 1e-12);
    }

    #[test]
    fn test_delays_stay_finite_below_the_horizontal() {
        let below = LookAngles {
            elevation_rad: -20f64.to_radians(),
            ..UP
        };
        let t = Epoch::from_time_of_week(2190, 0, TimeScale::GPST);
        let iono = reference::broadcast()
            .klobuchar
            .ground_delay_s(at(0.6, 10e3), below, t);
        assert!(iono > 0.0 && iono < 1e-6, "{iono}");
        let tropo = tropospheric_delay_s(at(0.6, 10e3), below);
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

    fn iono(altitude_m: f64, elevation_deg: f64) -> f64 {
        let look = LookAngles {
            elevation_rad: elevation_deg.to_radians(),
            ..UP
        };
        KLOBUCHAR.ionospheric_delay_s(at(0.2, altitude_m), look, noon())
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
        assert_eq!(iono(IONOSPHERE_TOP_M, 45.0), 0.0);
    }

    #[test]
    fn test_ionosphere_is_klobuchar_near_the_ground() {
        let klobuchar = reference::broadcast().klobuchar;
        let expected = klobuchar.ground_delay_s(at(0.2, 10e3), UP, noon());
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
            klobuchar.ground_delay_s(at(0.2, 0.0), UP, t)
        };
        let obliquity = 1.0 + 16.0 * 0.03f64.powi(3);
        assert_abs_diff_eq!(at_hour(2), 5e-9 * obliquity, epsilon = 1e-13);
        assert!(at_hour(14) > 2.0 * at_hour(2));
    }
}
