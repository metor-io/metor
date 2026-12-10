//! How long a satellite's signal takes to reach the receiver.

use crate::broadcast::Klobuchar;
use crate::consts::{EARTH_RATE, SPEED_OF_LIGHT};
use crate::geodesy::{Geodetic, LookAngles};
use crate::{Ephemeris, Epoch, V3, atmosphere};

/// A signal's usual travel time (s), where the search for it starts.
const TYPICAL_TRAVEL: f64 = 0.075;
/// Each step shrinks the error by a satellite's speed over light's, so three
/// reach a double's precision.
const TRAVEL_STEPS: usize = 3;

/// What makes up a signal's delay (s).
#[derive(Clone, Copy, Debug)]
pub struct Delays {
    /// The travel time through a vacuum.
    pub travel: f64,
    /// How far the satellite's clock is ahead.
    pub clock: f64,
    pub troposphere: f64,
    pub ionosphere: f64,
    /// A fault's error.
    pub error: f64,
}

impl Delays {
    /// Moves from these delays to `other` as `part` goes from 0 to 1.
    pub fn toward(&self, other: &Self, part: f64) -> Self {
        let blend = |from: f64, to: f64| from + (to - from) * part;
        Self {
            travel: blend(self.travel, other.travel),
            clock: blend(self.clock, other.clock),
            troposphere: blend(self.troposphere, other.troposphere),
            ionosphere: blend(self.ionosphere, other.ionosphere),
            error: blend(self.error, other.error),
        }
    }

    /// How late the code seems to a receiver with a perfect clock.
    pub fn code(&self) -> f64 {
        self.travel - self.clock + self.troposphere + self.ionosphere + self.error
    }

    /// How late the carrier seems. The ionosphere advances it.
    pub fn carrier(&self) -> f64 {
        self.travel - self.clock + self.troposphere - self.ionosphere + self.error
    }
}

/// The straight path from a satellite to the receiver.
#[derive(Clone, Copy, Debug)]
struct Path {
    travel: f64,
    clock: f64,
    /// From receiver to satellite, in the Earth-fixed frame on arrival.
    line: V3,
}

/// A satellite's signal as received.
#[derive(Clone, Copy, Debug)]
pub struct Observation {
    pub delays: Delays,
    pub look: LookAngles,
    /// From receiver to satellite, Earth-fixed (m).
    pub line: V3,
}

/// `eph`'s signal as received at `t`.
pub fn observe(eph: &Ephemeris, klobuchar: &Klobuchar, receiver: &V3, t: Epoch) -> Observation {
    let path = path(eph, receiver, t);
    let site = Geodetic::from_ecef(receiver);
    let look = LookAngles::of(&path.line, &site);
    let delays = Delays {
        travel: path.travel,
        clock: path.clock,
        troposphere: atmosphere::troposphere(&site, &look),
        ionosphere: atmosphere::ionosphere(klobuchar, &site, &look, t),
        error: 0.0,
    };
    Observation {
        delays,
        look,
        line: path.line,
    }
}

fn path(eph: &Ephemeris, receiver: &V3, t: Epoch) -> Path {
    let leg = |travel: f64| {
        let sat = eph.at(t, travel);
        let line = turned(&sat.pos_ecef, EARTH_RATE * travel) - *receiver;
        let range: f64 = line.norm().into_buf();
        Path {
            travel: range / SPEED_OF_LIGHT,
            clock: sat.clock,
            line,
        }
    };
    (1..TRAVEL_STEPS).fold(leg(TYPICAL_TRAVEL), |path, _| leg(path.travel))
}

/// An Earth-fixed position, seen from the frame after the Earth turns `angle`.
fn turned(pos: &V3, angle: f64) -> V3 {
    let [x, y, z] = pos.into_buf();
    let (sin, cos) = angle.sin_cos();
    V3::from_buf([x * cos + y * sin, y * cos - x * sin, z])
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::reference;

    #[test]
    fn test_pseudoranges_match_gps_sdr_sim() {
        let (broadcast, reference) = (reference::broadcast(), reference::load());
        assert!(reference.ranges.len() > 8);
        for theirs in &reference.ranges {
            let eph = broadcast.ephemerides.iter().find(|e| e.prn == theirs.prn);
            let Observation { delays, look, .. } = observe(
                eph.unwrap(),
                &broadcast.klobuchar,
                &reference.site,
                reference.time,
            );
            let meters = |delay| delay * SPEED_OF_LIGHT;
            let (travel, iono) = (meters(delays.travel), meters(delays.ionosphere));
            // gps-sdr-sim has no troposphere.
            let pseudorange = meters(delays.code() - delays.troposphere);
            assert_abs_diff_eq!(travel, theirs.range, epsilon = 1e-2);
            assert_abs_diff_eq!(iono, theirs.ionosphere, epsilon = 1e-2);
            assert_abs_diff_eq!(pseudorange, theirs.pseudorange, epsilon = 1e-2);
            assert_abs_diff_eq!(look.azimuth, theirs.azimuth, epsilon = 1e-6);
            assert_abs_diff_eq!(look.elevation, theirs.elevation, epsilon = 1e-6);
        }
    }

    #[test]
    fn test_ionosphere_splits_code_and_carrier() {
        let delays = Delays {
            travel: 0.07,
            clock: 1e-4,
            troposphere: 8e-9,
            ionosphere: 2e-8,
            error: 0.0,
        };
        assert_abs_diff_eq!(delays.code() - delays.carrier(), 4e-8, epsilon = 1e-16);
        assert_abs_diff_eq!(delays.code(), 0.069_900_028, epsilon = 1e-16);
    }

    #[test]
    fn test_travel_time_is_self_consistent() {
        let (broadcast, reference) = (reference::broadcast(), reference::load());
        for eph in &broadcast.ephemerides {
            let path = path(eph, &reference.site, reference.time);
            let sat = eph.at(reference.time, path.travel).pos_ecef;
            let line = turned(&sat, EARTH_RATE * path.travel) - reference.site;
            let range: f64 = line.norm().into_buf();
            assert_abs_diff_eq!(range, path.travel * SPEED_OF_LIGHT, epsilon = 1e-6);
        }
    }
}
