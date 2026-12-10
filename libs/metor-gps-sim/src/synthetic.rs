//! The standard constellation, for scenarios with no real data.

use std::f64::consts::{PI, TAU};
use std::ops::Range;

use hifitime::{TimeScale, TimeUnits};

use crate::broadcast::{Klobuchar, UtcParams};
use crate::consts::{EARTH_RATE, MU};
use crate::{Broadcast, Ephemeris, Epoch, Prn};

/// Where each satellite is at the start of [`WEEK`]: the right ascension of
/// its orbit's ascending node, and how far past the node it is (degrees).
///
/// From table 3.2-1 of the 2020 SPS performance standard.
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
/// The week the slots are given for.
const WEEK: u32 = 1930;
/// The right ascension of Greenwich then (degrees).
const GREENWICH: f64 = 100.765;
/// The orbits' radius (m), inclination (degrees), and node's drift (rad/s).
const RADIUS: f64 = 26_559.7e3;
const INCLINATION: f64 = 55.0;
const NODE_DRIFT: f64 = -8.0e-9;
/// Time from one ephemeris to the next (hours).
const INTERVAL_HOURS: i64 = 2;
/// UTC's reference time is sent in units of this (s).
const UTC_STEP: u32 = 4_096;

impl Broadcast {
    /// The standard 24 satellites with perfect clocks, for a span of time.
    pub fn synthetic(span: Range<Epoch>, klobuchar: Klobuchar) -> Self {
        let start = span.start.to_time_scale(TimeScale::GPST);
        Self {
            klobuchar,
            utc: utc(start),
            ephemerides: reference_times(start, span.end)
                .flat_map(|toe| Prn::all().zip(SLOTS).map(move |slot| ephemeris(slot, toe)))
                .collect(),
        }
    }
}

/// The ephemerides' times, from before `start` to after `end`.
fn reference_times(start: Epoch, end: Epoch) -> impl Iterator<Item = Epoch> {
    let interval = INTERVAL_HOURS.hours();
    let first = start.floor(interval);
    (0..)
        .map(move |n| first + interval * n)
        .take_while(move |toe| *toe < end + interval)
}

/// UTC with no offset from GPS time but the leap seconds.
fn utc(t: Epoch) -> UtcParams {
    /// How far GPS time is behind atomic time (s).
    const GPS_BEHIND: f64 = 19.0;
    let (week, nanos) = t.to_time_of_week();
    let second = (nanos / 1_000_000_000) as u32;
    UtcParams {
        a0: 0.0,
        a1: 0.0,
        tot: second - second % UTC_STEP,
        week,
        leap_seconds: (t.leap_seconds(true).unwrap_or(GPS_BEHIND) - GPS_BEHIND) as i8,
    }
}

fn ephemeris((prn, (node, latitude)): (Prn, (f64, f64)), toe: Epoch) -> Ephemeris {
    let elapsed = (toe - Epoch::from_time_of_week(WEEK, 0, TimeScale::GPST)).to_seconds();
    let (_, nanos) = toe.to_time_of_week();
    let longitude = (node - GREENWICH).to_radians() + (NODE_DRIFT - EARTH_RATE) * elapsed;
    let issue = issue(toe);
    Ephemeris {
        prn,
        toe,
        toc: toe,
        clock: [0.0; 3],
        tgd: 0.0,
        iode: issue,
        iodc: u16::from(issue),
        health: 0,
        accuracy: 2.0,
        sqrt_a: RADIUS.sqrt(),
        eccentricity: 0.0,
        m0: wrapped(latitude.to_radians() + (MU / RADIUS.powi(3)).sqrt() * elapsed),
        delta_n: 0.0,
        omega0: wrapped(longitude + EARTH_RATE * nanos as f64 * 1e-9),
        omega_dot: NODE_DRIFT,
        i0: INCLINATION.to_radians(),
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

/// A number that differs between ephemerides near each other.
fn issue(toe: Epoch) -> u8 {
    let (week, nanos) = toe.to_time_of_week();
    let in_week = nanos / (INTERVAL_HOURS as u64 * 3_600_000_000_000);
    ((u64::from(week) * 84 + in_week) % 240) as u8
}

/// The same angle, from -π to π.
fn wrapped(angle: f64) -> f64 {
    (angle + PI).rem_euclid(TAU) - PI
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::V3;
    use crate::geodesy::{Geodetic, LookAngles};

    const KLOBUCHAR: Klobuchar = Klobuchar {
        alpha: [0.0; 4],
        beta: [0.0; 4],
    };

    fn gps(week: u32, seconds: u64) -> Epoch {
        Epoch::from_time_of_week(week, seconds * 1_000_000_000, TimeScale::GPST)
    }

    fn synthetic(start: Epoch) -> Broadcast {
        Broadcast::synthetic(start..start + 1.days(), KLOBUCHAR)
    }

    #[test]
    fn test_slots_cross_the_equator_where_the_standard_says() {
        // The standard's longitudes of a northward crossing, or the one half
        // a turn from it.
        const CROSSINGS: [f64; 24] = [
            127.85, 74.68, 179.63, 14.69, 94.27, 140.46, 28.78, 155.98, 169.73, 119.69, 103.62,
            54.57, 61.40, 126.51, 11.37, 77.47, 152.31, 25.09, 86.82, 40.63, 53.23, 106.40, 166.39,
            1.46,
        ];
        let start = gps(WEEK, 0);
        let broadcast = synthetic(start);
        for (n, expected) in CROSSINGS.into_iter().enumerate() {
            let since = SLOTS[n].1.to_radians() / (MU / RADIUS.powi(3)).sqrt();
            let [x, y, z] = broadcast.ephemerides[n]
                .at(start, since)
                .pos_ecef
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
                    let at = |eph: &Ephemeris| eph.at(middle, 0.0).pos_ecef;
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
            let site = Geodetic {
                latitude: f64::from(lat).to_radians(),
                longitude: f64::from(lon).to_radians(),
                altitude: 0.0,
            };
            let elevation = |prn| {
                let sat = broadcast.nearest(prn, t)?.at(t, 0.0).pos_ecef;
                let line: V3 = sat - site.to_ecef();
                Some(LookAngles::of(&line, &site).elevation)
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
                assert!(broadcast.nearest(Prn::new(1).unwrap(), t).is_some());
            }
            for eph in &broadcast.ephemerides {
                assert!(eph.m0.abs() <= PI && eph.omega0.abs() <= PI);
            }
        }
    }
}
