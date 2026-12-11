//! Ties the radio's clock to the host's.

use std::sync::LazyLock;
use std::time::{Instant, SystemTime};

/// Nanoseconds on the radio's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RadioTime(pub i64);

/// Nanoseconds on the host's wall clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WallTime(pub i64);

/// The host's two clocks, read together.
#[derive(Clone, Copy, Debug)]
pub struct HostTime {
    pub wall: WallTime,
    /// Nanoseconds on a clock that is never set.
    pub steady: i64,
}

impl HostTime {
    pub fn now() -> Self {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        let steady = START.elapsed().as_nanos() as i64;
        let wall = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
        Self {
            wall: WallTime(wall.as_nanos() as i64),
            steady,
        }
    }
}

/// A reading of the radio's clock, between two of the host's.
#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub before: HostTime,
    pub radio: RadioTime,
    pub after: HostTime,
}

/// The host's wall clock was set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the host's clock moved by {by} ns")]
pub struct ClockStep {
    pub by: i64,
}

/// How many readings are kept.
const READINGS: usize = 10;
/// A change in the wall clock larger than this (ns) is a step.
const STEP: i64 = 1_000_000;

/// The best of the last few readings.
#[derive(Clone, Debug)]
pub struct Timebase {
    readings: [Reading; READINGS],
    /// Where the next reading goes, in place of the oldest.
    next: usize,
    newest: Reading,
    best: Reading,
}

impl Timebase {
    pub fn new(first: Reading) -> Self {
        Self {
            readings: [first; READINGS],
            next: 1,
            newest: first,
            best: first,
        }
    }

    /// Takes a later reading. After a step, only it is kept.
    pub fn add(&mut self, reading: Reading) -> Result<(), ClockStep> {
        let by = reading.wall_lead() - self.newest.wall_lead();
        if by.abs() > STEP {
            *self = Self::new(reading);
            return Err(ClockStep { by });
        }
        self.readings[self.next] = reading;
        self.next = (self.next + 1) % READINGS;
        self.newest = reading;
        let best = self.readings.iter().min_by_key(|r| r.round_trip());
        self.best = *best.unwrap_or(&reading);
        Ok(())
    }

    /// The wall clock when the radio's reads `radio`.
    pub fn wall(&self, radio: RadioTime) -> WallTime {
        WallTime(self.best.wall().0 + (radio.0 - self.best.radio.0))
    }
}

impl Reading {
    fn round_trip(&self) -> i64 {
        self.after.steady - self.before.steady
    }

    /// The wall clock halfway through, as it is set by the end.
    fn wall(&self) -> WallTime {
        WallTime(self.after.wall.0 - self.round_trip() / 2)
    }

    /// How far the wall clock is ahead of the steady one.
    fn wall_lead(&self) -> i64 {
        self.after.wall.0 - self.after.steady
    }
}

#[cfg(test)]
mod tests {
    use rand::rngs::SmallRng;
    use rand::{Rng, SeedableRng};

    use super::*;

    const SECOND: i64 = 1_000_000_000;
    const EPOCH: i64 = 1_700_000_000 * SECOND;

    /// A host and a radio whose clock runs fast by `ppm`.
    struct Clocks {
        ppm: f64,
        /// How far the wall clock has been set.
        set: i64,
    }

    impl Clocks {
        fn host(&self, t: i64) -> HostTime {
            HostTime {
                wall: WallTime(EPOCH + t + self.set),
                steady: t,
            }
        }

        fn radio(&self, t: i64) -> RadioTime {
            RadioTime(t + (t as f64 * self.ppm * 1e-6) as i64)
        }

        /// A reading from `t`, where the radio answers after `there`.
        fn read(&self, t: i64, there: i64, back: i64) -> Reading {
            Reading {
                before: self.host(t),
                radio: self.radio(t + there),
                after: self.host(t + there + back),
            }
        }

        fn error(&self, timebase: &Timebase, t: i64) -> i64 {
            timebase.wall(self.radio(t)).0 - self.host(t).wall.0
        }
    }

    #[test]
    fn test_drift_is_followed_for_an_hour() {
        for ppm in [-2.0, 2.0] {
            let clocks = Clocks { ppm, set: 0 };
            let mut rng = SmallRng::seed_from_u64(1);
            // Mostly quick, and sometimes very slow.
            let mut delay = || match rng.random_bool(0.2) {
                true => rng.random_range(150_000..2_000_000),
                false => rng.random_range(20_000..150_000),
            };
            let mut timebase = Timebase::new(clocks.read(0, 50_000, 50_000));
            for second in 1..=3600 {
                let t = second * SECOND;
                timebase.add(clocks.read(t, delay(), delay())).unwrap();
                let error = clocks.error(&timebase, t + SECOND);
                assert!(error.abs() < 100_000, "{error} ns at {second} s");
            }
        }
    }

    #[test]
    fn test_the_shortest_round_trip_is_used_until_it_is_old() {
        let clocks = Clocks { ppm: 0.0, set: 0 };
        let mut timebase = Timebase::new(clocks.read(0, 10, 10));
        for second in 1..READINGS as i64 {
            timebase.add(clocks.read(second * SECOND, 0, 800)).unwrap();
            assert_eq!(clocks.error(&timebase, SECOND), 0);
        }
        timebase.add(clocks.read(10 * SECOND, 0, 800)).unwrap();
        assert_eq!(clocks.error(&timebase, SECOND), 400);
    }

    #[test]
    fn test_a_step_is_reported_once_and_followed() {
        for by in [-STEP - 1, STEP + 1, 3600 * SECOND] {
            let mut clocks = Clocks { ppm: 2.0, set: 0 };
            let mut timebase = Timebase::new(clocks.read(0, 10, 10));
            clocks.set = by;
            let slow = clocks.read(SECOND, 500, 500);
            assert_eq!(timebase.add(slow), Err(ClockStep { by }));
            assert!(clocks.error(&timebase, SECOND).abs() < 1_000);
            timebase.add(clocks.read(2 * SECOND, 10, 10)).unwrap();
        }
    }

    #[test]
    fn test_a_step_during_a_reading_is_followed() {
        let mut clocks = Clocks { ppm: 0.0, set: 0 };
        let mut timebase = Timebase::new(clocks.read(0, 10, 10));
        let before = clocks.host(SECOND);
        clocks.set = -2 * STEP;
        let reading = Reading {
            before,
            ..clocks.read(SECOND, 10, 10)
        };
        assert_eq!(timebase.add(reading), Err(ClockStep { by: -2 * STEP }));
        assert_eq!(clocks.error(&timebase, SECOND), 0);
    }

    #[test]
    fn test_slewing_is_not_a_step() {
        let mut clocks = Clocks { ppm: 0.0, set: 0 };
        let mut timebase = Timebase::new(clocks.read(0, 10, 10));
        for second in 1..100 {
            clocks.set += 500_000;
            timebase.add(clocks.read(second * SECOND, 10, 10)).unwrap();
        }
    }
}
