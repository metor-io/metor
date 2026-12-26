//! Standard 24-satellite synthetic GPS constellation from the 2020 SPS Performance Standard.

use std::f64::consts::{PI, TAU};
use std::ops::Range;

use hifitime::{TimeScale, TimeUnits};

use crate::broadcast::{Klobuchar, UtcParams};
use crate::consts::{EARTH_MU, EARTH_ROTATION_RATE_RAD_S};
use crate::ephemeris::SatelliteClock;
use crate::{Broadcast, Ephemeris, Epoch, Prn};

/// Nominal 24-slot orbital plane definitions at [`REFERENCE_WEEK`]:
/// `(right_ascension_deg, argument_of_latitude_deg)` from Table 3.2-1 of the 2020 SPS PS.
const SLOTS: [(f64, f64); 24] = [
    (288.85, 239.54),
    (288.85, 133.20),
    (288.85, 343.09),
    (288.85, 13.22),
    (348.85, 52.37),
    (348.85, 144.75),
    (348.85, 281.39),
    (348.85, 175.79),
    (48.85, 83.29),
    (48.85, 343.21),
    (48.85, 311.08),
    (48.85, 212.97),
    (108.85, 106.64),
    (108.85, 236.86),
    (108.85, 6.57),
    (108.85, 138.77),
    (168.85, 168.46),
    (168.85, 274.01),
    (168.85, 37.48),
    (168.85, 305.10),
    (228.85, 210.30),
    (228.85, 316.64),
    (228.85, 76.62),
    (228.85, 106.76),
];
const REFERENCE_WEEK: u32 = 1930;
/// Right ascension of Greenwich at the start of `REFERENCE_WEEK` (degrees).
const GREENWICH_RA_DEG: f64 = 100.765;
const ORBIT_RADIUS_M: f64 = 26_559.7e3;
const INCLINATION_DEG: f64 = 55.0;
const NODE_DRIFT_RAD_S: f64 = -8.0e-9;
const EPHEMERIS_INTERVAL_HOURS: i64 = 2;
/// Granularity of broadcast UTC reference time $t_{ot}$ (s).
const UTC_TOT_STEP_S: u32 = 4_096;

impl Broadcast {
    /// Generates a synthetic 24-satellite GPS constellation with zero clock errors covering `span`.
    #[must_use]
    pub fn synthetic(span: Range<Epoch>, klobuchar: Klobuchar) -> Self {
        let start = span.start.to_time_scale(TimeScale::GPST);
        Self {
            klobuchar,
            utc: synthetic_utc(start),
            ephemerides: reference_times(start, span.end)
                .flat_map(|toe| {
                    Prn::all()
                        .zip(SLOTS)
                        .map(move |slot| synthetic_ephemeris(slot, toe))
                })
                .collect(),
        }
    }
}

/// Ephemeris reference epochs spanning from before `start` through past `end`.
fn reference_times(start: Epoch, end: Epoch) -> impl Iterator<Item = Epoch> {
    let interval = EPHEMERIS_INTERVAL_HOURS.hours();
    let first = start.floor(interval);
    (0..)
        .map(move |n| first + interval * n)
        .take_while(move |toe| *toe < end + interval)
}

/// UTC parameters with zero fractional offset and accurate GPST–UTC leap seconds.
fn synthetic_utc(epoch: Epoch) -> UtcParams {
    /// Constant TAI − GPST offset (s).
    const TAI_MINUS_GPST_S: f64 = 19.0;
    let (week, nanos) = epoch.to_time_of_week();
    let second = (nanos / 1_000_000_000) as u32;
    UtcParams {
        a0: 0.0,
        a1: 0.0,
        tot: second - second % UTC_TOT_STEP_S,
        week,
        leap_seconds: (epoch.leap_seconds(true).unwrap_or(TAI_MINUS_GPST_S) - TAI_MINUS_GPST_S)
            as i8,
    }
}

fn synthetic_ephemeris(
    (prn, (node_deg, latitude_deg)): (Prn, (f64, f64)),
    toe: Epoch,
) -> Ephemeris {
    let elapsed = (toe - Epoch::from_time_of_week(REFERENCE_WEEK, 0, TimeScale::GPST)).to_seconds();
    let (_, nanos) = toe.to_time_of_week();
    let longitude = (node_deg - GREENWICH_RA_DEG).to_radians()
        + (NODE_DRIFT_RAD_S - EARTH_ROTATION_RATE_RAD_S) * elapsed;
    let issue = issue_number(toe);
    Ephemeris {
        prn,
        toe,
        toc: toe,
        clock: SatelliteClock::default(),
        tgd: 0.0,
        iode: issue,
        iodc: u16::from(issue),
        health: 0,
        accuracy: 2.0,
        sqrt_a: ORBIT_RADIUS_M.sqrt(),
        eccentricity: 0.0,
        m0: wrap_pi(
            latitude_deg.to_radians() + (EARTH_MU / ORBIT_RADIUS_M.powi(3)).sqrt() * elapsed,
        ),
        delta_n: 0.0,
        omega0: wrap_pi(longitude + EARTH_ROTATION_RATE_RAD_S * nanos as f64 * 1e-9),
        omega_dot: NODE_DRIFT_RAD_S,
        i0: INCLINATION_DEG.to_radians(),
        i_dot: 0.0,
        perigee: 0.0,
        cuc: 0.0,
        cus: 0.0,
        crc: 0.0,
        crs: 0.0,
        cic: 0.0,
        cis: 0.0,
    }
}

/// Issue-of-data number that varies cleanly between adjacent ephemeris blocks.
fn issue_number(toe: Epoch) -> u8 {
    let (week, nanos) = toe.to_time_of_week();
    let in_week = nanos / (EPHEMERIS_INTERVAL_HOURS as u64 * 3_600_000_000_000);
    ((u64::from(week) * 84 + in_week) % 240) as u8
}

/// Wraps an angle in radians into `[-π, π)`.
fn wrap_pi(angle_rad: f64) -> f64 {
    (angle_rad + PI).rem_euclid(TAU) - PI
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::Vec3;
    use crate::geodesy::Geodetic;

    fn gps(week: u32, seconds: u64) -> Epoch {
        Epoch::from_time_of_week(week, seconds * 1_000_000_000, TimeScale::GPST)
    }

    fn synthetic(start: Epoch) -> Broadcast {
        Broadcast::synthetic(start..start + 1.days(), Klobuchar::default())
    }

    #[test]
    fn test_slots_cross_the_equator_where_the_standard_says() {
        const CROSSINGS: [f64; 24] = [
            127.85, 74.68, 179.63, 14.69, 94.27, 140.46, 28.78, 155.98, 169.73, 119.69, 103.62,
            54.57, 61.40, 126.51, 11.37, 77.47, 152.31, 25.09, 86.82, 40.63, 53.23, 106.40, 166.39,
            1.46,
        ];
        let start = gps(REFERENCE_WEEK, 0);
        let broadcast = synthetic(start);
        for (n, expected) in CROSSINGS.into_iter().enumerate() {
            let since = SLOTS[n].1.to_radians() / (EARTH_MU / ORBIT_RADIUS_M.powi(3)).sqrt();
            let [x, y, z] = broadcast.ephemerides[n]
                .state_before(start, since)
                .position_ecef
                .into_buf();
            assert_abs_diff_eq!(z, 0.0, epsilon = 1.0);
            let error = y.atan2(x).to_degrees() - expected;
            assert_abs_diff_eq!((error + 90.0).rem_euclid(180.0), 90.0, epsilon = 0.1);
        }
    }

    #[test]
    fn test_ephemerides_agree_where_they_meet() {
        for start in [gps(1930, 0), gps(2190, 604_800 - 3_600), gps(3000, 7_200)] {
            let broadcast = synthetic(start);
            for prn in Prn::all().take(24) {
                let of_prn = broadcast.ephemerides.iter().filter(|eph| eph.prn == prn);
                let all: Vec<&Ephemeris> = of_prn.collect();
                for pair in all.windows(2) {
                    let middle = pair[0].toe + 1.hours();
                    let at = |eph: &Ephemeris| eph.state_before(middle, 0.0).position_ecef;
                    let error: f64 = (at(pair[0]) - at(pair[1])).norm().into_buf();
                    assert!(error < 1.0, "{error} m");
                    assert_ne!(pair[0].iode, pair[1].iode);
                }
            }
        }
    }

    #[test]
    fn test_four_are_always_in_view() {
        let start = gps(2400, 0);
        let broadcast = synthetic(start);
        for (lat, lon, hour) in sites_and_hours() {
            let t = start + hour.hours();
            let site = Geodetic::from_degrees(f64::from(lat), f64::from(lon), 0.0);
            let elevation = |prn| {
                let sat = broadcast
                    .nearest_ephemeris(prn, t)?
                    .state_before(t, 0.0)
                    .position_ecef;
                let line: Vec3 = sat - site.to_ecef();
                Some(site.look_angles_along(line).elevation_rad)
            };
            let seen = Prn::all().filter_map(elevation);
            let count = seen
                .filter(|elevation| *elevation > 5f64.to_radians())
                .count();
            assert!(count >= 4, "{count} at {lat}, {lon}");
        }
    }

    fn sites_and_hours() -> impl Iterator<Item = (i32, i32, i64)> {
        let lats = (-90..=90).step_by(30);
        let sites = lats.flat_map(|lat| (-180..180).step_by(45).map(move |lon| (lat, lon)));
        sites.flat_map(|(lat, lon)| (0..24).map(move |hour| (lat, lon, hour)))
    }

    #[test]
    fn test_any_date_works() {
        for (week, leap_seconds) in [(1000, 13), (1900, 17), (2190, 18), (3500, 18)] {
            let start = gps(week, 100_000);
            let broadcast = synthetic(start);
            assert_eq!(broadcast.utc.leap_seconds, leap_seconds, "week {week}");
            for t in [start, start + 1.days()] {
                assert!(
                    broadcast
                        .nearest_ephemeris(Prn::new(1).unwrap(), t)
                        .is_some()
                );
            }
            for eph in &broadcast.ephemerides {
                assert!(eph.m0.abs() <= PI && eph.omega0.abs() <= PI);
            }
        }
    }
}
