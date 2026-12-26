//! Ties the radio's clock to the host's using exact integer nanosecond arithmetic.

use std::fmt;
use std::sync::LazyLock;
use std::time::{Instant, SystemTime};

macro_rules! define_nanos_clock {
    ($(#[$meta:meta])* $name:ident, $unit_label:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(i64);

        impl $name {
            /// Creates a timestamp from an exact integer nanosecond count.
            #[must_use]
            pub const fn from_nanos(nanos: i64) -> Self {
                Self(nanos)
            }

            /// Returns the exact integer nanosecond count.
            #[must_use]
            pub const fn as_nanos(self) -> i64 {
                self.0
            }

            /// Adds `delta_nanos`, returning `None` on signed 64-bit overflow.
            #[must_use]
            pub const fn checked_add_nanos(self, delta_nanos: i64) -> Option<Self> {
                match self.0.checked_add(delta_nanos) {
                    Some(nanos) => Some(Self(nanos)),
                    None => None,
                }
            }

            /// Adds `delta_nanos`, saturating at `i64::MIN` / `i64::MAX`.
            #[must_use]
            pub const fn saturating_add_nanos(self, delta_nanos: i64) -> Self {
                Self(self.0.saturating_add(delta_nanos))
            }

            /// Subtracts `delta_nanos`, saturating at `i64::MIN` / `i64::MAX`.
            #[must_use]
            pub const fn saturating_sub_nanos(self, delta_nanos: i64) -> Self {
                Self(self.0.saturating_sub(delta_nanos))
            }

            /// Returns the signed nanosecond offset `self - earlier`, saturating on overflow.
            #[must_use]
            pub const fn signed_duration_since(self, earlier: Self) -> i64 {
                self.0.saturating_sub(earlier.0)
            }

            /// Returns the unsigned absolute difference between two timestamps in nanoseconds.
            #[must_use]
            pub const fn abs_diff_nanos(self, other: Self) -> u64 {
                self.0.abs_diff(other.0)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{} ns ({})", self.0, $unit_label)
            }
        }
    };
}

define_nanos_clock!(
    /// Nanoseconds on the radio's hardware clock.
    RadioTime,
    "radio"
);

define_nanos_clock!(
    /// Nanoseconds on the host's wall clock (Unix epoch).
    WallTime,
    "wall"
);

define_nanos_clock!(
    /// Nanoseconds on a monotonic host clock that is never stepped.
    SteadyTime,
    "steady"
);

/// The host's wall and monotonic clocks, read together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostTime {
    /// Host wall clock time.
    pub wall: WallTime,
    /// Monotonic host clock time.
    pub steady: SteadyTime,
}

impl HostTime {
    /// Reads both the monotonic and wall clocks.
    #[must_use]
    pub fn now() -> Self {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        let steady_ns = i64::try_from(START.elapsed().as_nanos()).unwrap_or(i64::MAX);
        let wall_ns = match SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
            Ok(elapsed) => i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX),
            Err(before) => {
                let mag = i64::try_from(before.duration().as_nanos()).unwrap_or(i64::MAX);
                mag.saturating_neg()
            }
        };
        Self {
            wall: WallTime::from_nanos(wall_ns),
            steady: SteadyTime::from_nanos(steady_ns),
        }
    }
}

/// A bracketed reading of the radio's clock between two host clock samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClockReading {
    before: HostTime,
    radio: RadioTime,
    after: HostTime,
}

impl ClockReading {
    /// Constructs a validated reading, returning `None` if `after.steady < before.steady`.
    #[must_use]
    pub const fn new(before: HostTime, radio: RadioTime, after: HostTime) -> Option<Self> {
        if after.steady.as_nanos() < before.steady.as_nanos() {
            return None;
        }
        Some(Self {
            before,
            radio,
            after,
        })
    }

    /// Host time sampled immediately before querying the radio.
    #[must_use]
    pub const fn before(&self) -> HostTime {
        self.before
    }

    /// Radio clock timestamp reported by the hardware.
    #[must_use]
    pub const fn radio(&self) -> RadioTime {
        self.radio
    }

    /// Host time sampled immediately after querying the radio.
    #[must_use]
    pub const fn after(&self) -> HostTime {
        self.after
    }

    /// Measured round-trip latency of the clock query in nanoseconds (non-negative).
    #[must_use]
    pub const fn round_trip_nanos(&self) -> i64 {
        self.after.steady.signed_duration_since(self.before.steady)
    }

    /// Estimated wall time halfway through the query, anchored at `after.wall`.
    const fn wall_midpoint(&self) -> WallTime {
        self.after
            .wall
            .saturating_sub_nanos(self.round_trip_nanos() / 2)
    }

    /// Signed offset `after.wall - after.steady` in nanoseconds.
    const fn wall_lead_nanos(&self) -> i128 {
        self.after.wall.as_nanos() as i128 - self.after.steady.as_nanos() as i128
    }
}

/// The host's wall clock was stepped by more than the slew threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the host's clock moved by {offset_nanos} ns")]
pub struct ClockStep {
    /// Detected wall-clock jump in nanoseconds.
    pub offset_nanos: i64,
}

/// How many readings are kept in the sliding window.
const READINGS: usize = 10;
/// A change in the wall clock larger than this (ns) is treated as a step.
const STEP_THRESHOLD_NANOS: i64 = 1_000_000;

/// Tracks the radio-to-wall clock relationship using the lowest-latency recent reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timebase {
    readings: [ClockReading; READINGS],
    /// Ring index where the next reading overwrites the oldest.
    next: usize,
    newest: ClockReading,
    best: ClockReading,
}

impl Timebase {
    /// Initializes a timebase from its first clock reading.
    #[must_use]
    pub const fn new(first: ClockReading) -> Self {
        Self {
            readings: [first; READINGS],
            next: 1,
            newest: first,
            best: first,
        }
    }

    /// Records a newer reading.
    ///
    /// If the host wall clock stepped by more than 1 ms relative to the monotonic clock,
    /// the sliding window resets to `reading` and returns [`ClockStep`].
    ///
    /// # Errors
    ///
    /// Returns [`ClockStep`] if a wall-clock step exceeding 1 ms is detected.
    pub fn record(&mut self, reading: ClockReading) -> Result<(), ClockStep> {
        let delta = reading.wall_lead_nanos() - self.newest.wall_lead_nanos();
        if delta.abs() > i128::from(STEP_THRESHOLD_NANOS) {
            *self = Self::new(reading);
            let offset_nanos = delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
            return Err(ClockStep { offset_nanos });
        }
        self.readings[self.next] = reading;
        self.next = (self.next + 1) % READINGS;
        self.newest = reading;
        let best = self.readings.iter().min_by_key(|r| r.round_trip_nanos());
        self.best = *best.unwrap_or(&reading);
        Ok(())
    }

    /// Converts a radio timestamp to the corresponding host wall clock timestamp.
    #[must_use]
    pub fn to_wall_time(&self, radio: RadioTime) -> WallTime {
        let offset = i128::from(radio.as_nanos()) - i128::from(self.best.radio.as_nanos());
        let wall = i128::from(self.best.wall_midpoint().as_nanos()) + offset;
        WallTime::from_nanos(wall.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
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
                wall: WallTime::from_nanos(EPOCH + t + self.set),
                steady: SteadyTime::from_nanos(t),
            }
        }

        fn radio(&self, t: i64) -> RadioTime {
            RadioTime::from_nanos(t + (t as f64 * self.ppm * 1e-6) as i64)
        }

        /// A reading from `t`, where the radio answers after `there`.
        fn read(&self, t: i64, there: i64, back: i64) -> ClockReading {
            ClockReading::new(
                self.host(t),
                self.radio(t + there),
                self.host(t + there + back),
            )
            .unwrap()
        }

        fn error(&self, timebase: &Timebase, t: i64) -> i64 {
            timebase
                .to_wall_time(self.radio(t))
                .signed_duration_since(self.host(t).wall)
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
                timebase.record(clocks.read(t, delay(), delay())).unwrap();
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
            timebase
                .record(clocks.read(second * SECOND, 0, 800))
                .unwrap();
            assert_eq!(clocks.error(&timebase, SECOND), 0);
        }
        timebase.record(clocks.read(10 * SECOND, 0, 800)).unwrap();
        assert_eq!(clocks.error(&timebase, SECOND), 400);
    }

    #[test]
    fn test_a_step_is_reported_once_and_followed() {
        for offset_nanos in [
            -STEP_THRESHOLD_NANOS - 1,
            STEP_THRESHOLD_NANOS + 1,
            3600 * SECOND,
        ] {
            let mut clocks = Clocks { ppm: 2.0, set: 0 };
            let mut timebase = Timebase::new(clocks.read(0, 10, 10));
            clocks.set = offset_nanos;
            let slow = clocks.read(SECOND, 500, 500);
            assert_eq!(timebase.record(slow), Err(ClockStep { offset_nanos }));
            assert!(clocks.error(&timebase, SECOND).abs() < 1_000);
            timebase.record(clocks.read(2 * SECOND, 10, 10)).unwrap();
        }
    }

    #[test]
    fn test_a_step_during_a_reading_is_followed() {
        let mut clocks = Clocks { ppm: 0.0, set: 0 };
        let mut timebase = Timebase::new(clocks.read(0, 10, 10));
        let before = clocks.host(SECOND);
        clocks.set = -2 * STEP_THRESHOLD_NANOS;
        let sample = clocks.read(SECOND, 10, 10);
        let reading = ClockReading::new(before, sample.radio(), sample.after()).unwrap();
        assert_eq!(
            timebase.record(reading),
            Err(ClockStep {
                offset_nanos: -2 * STEP_THRESHOLD_NANOS,
            })
        );
        assert_eq!(clocks.error(&timebase, SECOND), 0);
    }

    #[test]
    fn test_slewing_is_not_a_step() {
        let mut clocks = Clocks { ppm: 0.0, set: 0 };
        let mut timebase = Timebase::new(clocks.read(0, 10, 10));
        for second in 1..100 {
            clocks.set += 500_000;
            timebase
                .record(clocks.read(second * SECOND, 10, 10))
                .unwrap();
        }
    }

    #[test]
    fn test_backwards_steady_clock_reading_is_rejected() {
        let clocks = Clocks { ppm: 0.0, set: 0 };
        assert!(ClockReading::new(clocks.host(100), clocks.radio(50), clocks.host(90)).is_none());
    }
}
