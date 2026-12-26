//! Broadcast navigation data for a GPS constellation: ephemerides, ionosphere, and UTC terms.

use hifitime::{Epoch, TimeUnits};

use crate::{Ephemeris, Prn};

/// Maximum age (hours) between an ephemeris's reference time `toe` and query epoch.
const MAX_EPHEMERIS_AGE_HOURS: i64 = 2;

/// Everything the GPS constellation broadcasts over a scenario.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Broadcast {
    /// Broadcast Klobuchar ionospheric model parameters.
    pub klobuchar: Klobuchar,
    /// Broadcast GPS-to-UTC time conversion parameters.
    pub utc: UtcParams,
    /// Ephemeris records across PRNs and reference epochs.
    pub ephemerides: Vec<Ephemeris>,
}

/// Broadcast Klobuchar ionospheric delay polynomial terms (angles in semicircles).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Klobuchar {
    /// Amplitude polynomial coefficients (s, s/semicircle, s/semicircle², s/semicircle³).
    pub alpha: [f64; 4],
    /// Period polynomial coefficients (s, s/semicircle, s/semicircle², s/semicircle³).
    pub beta: [f64; 4],
}

/// Broadcast GPS-to-UTC polynomial parameters (IS-GPS-200 Subframe 4, Page 18).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UtcParams {
    /// Constant time offset $A_0$ (s).
    pub a0: f64,
    /// Drift rate $A_1$ (s/s).
    pub a1: f64,
    /// Reference time of week $t_{ot}$ (s of week).
    pub tot: u32,
    /// Reference GPS week number $WN_t$.
    pub week: u32,
    /// Current GPS–UTC leap second offset $\Delta t_{LS}$ (s).
    pub leap_seconds: i8,
}

impl Broadcast {
    /// Returns the healthy [`Ephemeris`] for `prn` closest to `epoch`, if one exists within
    /// two hours of its reference epoch `toe`.
    #[must_use]
    pub fn nearest_ephemeris(&self, prn: Prn, epoch: Epoch) -> Option<&Ephemeris> {
        self.ephemerides
            .iter()
            .filter(|eph| eph.prn == prn && eph.is_healthy())
            .map(|eph| ((epoch - eph.toe).abs(), eph))
            .filter(|(age, _)| *age <= MAX_EPHEMERIS_AGE_HOURS.hours())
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
        broadcast.ephemerides.truncate(1);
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
        let at = |epoch| broadcast.nearest_ephemeris(prn(1), epoch);
        assert_eq!(at(first.toe + 59.minutes()), Some(first));
        assert_eq!(at(first.toe + 61.minutes()), Some(later));
        assert_eq!(at(first.toe - 1.hours()), Some(first));
    }

    #[test]
    fn test_nearest_refuses_a_stale_ephemeris() {
        let broadcast = two_ephemerides();
        let toe = broadcast.ephemerides[0].toe;
        assert!(
            broadcast
                .nearest_ephemeris(prn(1), toe + 4.hours())
                .is_some()
        );
        let late = toe + 4.hours() + 1.seconds();
        assert_eq!(broadcast.nearest_ephemeris(prn(1), late), None);
        assert_eq!(broadcast.nearest_ephemeris(prn(2), toe), None);
    }

    #[test]
    fn test_nearest_refuses_an_unhealthy_satellite() {
        let mut broadcast = two_ephemerides();
        let toe = broadcast.ephemerides[0].toe;
        broadcast.ephemerides[0].health = 1;
        broadcast.ephemerides[1].health = 1;
        assert_eq!(broadcast.nearest_ephemeris(prn(1), toe), None);
    }
}
