//! What the constellation broadcasts.

use hifitime::{Epoch, TimeUnits};

use crate::{Ephemeris, Prn};

/// The most a satellite's ephemeris may be from its reference time (hours).
const MAX_AGE_HOURS: i64 = 2;

/// Everything the satellites broadcast over a scenario.
#[derive(Clone, Debug, PartialEq)]
pub struct Broadcast {
    pub klobuchar: Klobuchar,
    pub utc: UtcParams,
    pub ephemerides: Vec<Ephemeris>,
}

/// The ionosphere model's terms, with angles in semicircles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Klobuchar {
    /// Amplitude polynomial (s, s/semicircle, ..).
    pub alpha: [f64; 4],
    /// Period polynomial (s, s/semicircle, ..).
    pub beta: [f64; 4],
}

/// How GPS time relates to UTC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UtcParams {
    /// Offset (s) and rate (s/s).
    pub a0: f64,
    pub a1: f64,
    /// Reference time of the polynomial (s of week).
    pub tot: u32,
    /// Reference week of the polynomial.
    pub week: u32,
    pub leap_seconds: i8,
}

impl Broadcast {
    /// The ephemeris of `prn` nearest `t`, if a healthy one is within two
    /// hours.
    pub fn nearest(&self, prn: Prn, t: Epoch) -> Option<&Ephemeris> {
        self.ephemerides
            .iter()
            .filter(|eph| eph.prn == prn && eph.health == 0)
            .map(|eph| ((t - eph.toe).abs(), eph))
            .filter(|(age, _)| *age <= MAX_AGE_HOURS.hours())
            .min_by_key(|(age, _)| *age)
            .map(|(_, eph)| eph)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reference;

    fn prn(n: u8) -> Prn {
        Prn::new(n).unwrap()
    }

    /// PRN 1 alone, at midnight and again two hours on.
    fn two_ephemerides() -> Broadcast {
        let mut broadcast = reference::broadcast();
        broadcast.ephemerides.retain(|eph| eph.prn == prn(1));
        let mut later = broadcast.ephemerides[0].clone();
        later.toe += 2.hours();
        broadcast.ephemerides.push(later);
        broadcast
    }

    #[test]
    fn test_nearest_takes_the_closest() {
        let broadcast = two_ephemerides();
        let [first, later] = &broadcast.ephemerides[..] else {
            panic!("two ephemerides");
        };
        let at = |t| broadcast.nearest(prn(1), t);
        assert_eq!(at(first.toe + 59.minutes()), Some(first));
        assert_eq!(at(first.toe + 61.minutes()), Some(later));
        assert_eq!(at(first.toe - 1.hours()), Some(first));
    }

    #[test]
    fn test_nearest_refuses_a_stale_ephemeris() {
        let broadcast = two_ephemerides();
        let toe = broadcast.ephemerides[0].toe;
        assert!(broadcast.nearest(prn(1), toe + 4.hours()).is_some());
        let late = toe + 4.hours() + 1.seconds();
        assert_eq!(broadcast.nearest(prn(1), late), None);
        assert_eq!(broadcast.nearest(prn(2), toe), None);
    }

    #[test]
    fn test_nearest_refuses_an_unhealthy_satellite() {
        let mut broadcast = two_ephemerides();
        let toe = broadcast.ephemerides[0].toe;
        broadcast.ephemerides[0].health = 1;
        broadcast.ephemerides[1].health = 1;
        assert_eq!(broadcast.nearest(prn(1), toe), None);
    }
}
