//! Generates timed radio IQ blocks from an [`Engine`] and extrapolated vehicle [`Motion`].

use metor_sdr::sender::{Block, NextBlock};
use metor_sdr::timebase::WallTime;

use crate::engine::STEP_SAMPLES;
use crate::{Engine, Iq16, Motion, SatelliteView, VehicleState};

/// Maximum age (ns) of the vehicle truth state before generated blocks are marked invalid.
pub const MAX_STATE_AGE_NANOS: i64 = 50_000_000;
const STEP_NANOS: i64 = metor_sdr::BLOCK_NANOS;

/// Couples a GPS signal [`Engine`] with the latest vehicle [`Motion`] to produce radio [`Block`]s.
#[derive(Debug)]
pub struct Signal {
    engine: Engine,
    motion: Motion,
    iq: Box<[Iq16; STEP_SAMPLES]>,
}

impl Signal {
    /// Creates a [`Signal`] generator starting from `engine` and initial `motion`.
    #[must_use]
    pub fn new(engine: Engine, motion: Motion) -> Self {
        Self {
            engine,
            motion,
            iq: Box::new([Iq16::ZERO; STEP_SAMPLES]),
        }
    }

    /// Updates the vehicle motion if `motion.is_valid()`. Returns `true` if accepted.
    pub fn update_motion(&mut self, motion: Motion) -> bool {
        if motion.is_valid() {
            self.motion = motion;
            true
        } else {
            false
        }
    }

    /// Synthesizes the next 1 ms [`Block`] requested by `next`.
    ///
    /// Marks the block valid while the stored vehicle motion is within [`MAX_STATE_AGE_NANOS`]
    /// of `now`. Performs zero heap allocations.
    #[must_use]
    pub fn next_block(&mut self, now: WallTime, next: &NextBlock) -> Block<'_> {
        let fresh = self.is_fresh(now);
        let end = self.vehicle_at(now, next.leaves_at);
        self.engine.step(&end, &mut self.iq);
        Block {
            run: next.run,
            first_sample: next.first_sample,
            valid: fresh,
            samples: &*self.iq,
        }
    }

    /// Iterates over the satellites visible at the end of the last synthesized block.
    pub fn sky(&self) -> impl Iterator<Item = SatelliteView> + '_ {
        self.engine.sky()
    }

    fn is_fresh(&self, now: WallTime) -> bool {
        now.abs_diff_nanos(self.motion.time) <= MAX_STATE_AGE_NANOS as u64
    }

    /// Extrapolates the vehicle state to the end of the block whose first sample leaves at
    /// `leaves_at` (or holds the last pose if stale).
    fn vehicle_at(&self, now: WallTime, leaves_at: Option<WallTime>) -> VehicleState {
        if !self.is_fresh(now) {
            return self.motion.state;
        }
        let end = leaves_at.map_or(now, |at| at.saturating_add_nanos(STEP_NANOS));
        self.motion.state_at(end)
    }
}

#[cfg(test)]
mod tests {
    use metor_sdr::sender::RunId;

    use super::*;
    use crate::{EngineConfig, Vec3, reference};

    const MS: i64 = 1_000_000;

    fn engine() -> Engine {
        let config = EngineConfig {
            noise_seed: Some(1),
            ..Default::default()
        };
        let reference::Reference { time, .. } = reference::load();
        Engine::new(config, reference::broadcast(), time, &site()).unwrap()
    }

    fn site() -> VehicleState {
        VehicleState::stationary(reference::load().site)
    }

    fn still(time: WallTime) -> Motion {
        Motion {
            time,
            state: site(),
            vel_ecef: Vec3::zeros(),
            rate_body: Vec3::zeros(),
        }
    }

    #[test]
    fn test_the_vehicle_is_where_it_will_be_when_the_block_ends() {
        let mut motion = still(WallTime::from_nanos(0));
        motion.vel_ecef = Vec3::from_buf([300.0, 0.0, 0.0]);
        let signal = Signal::new(engine(), motion);
        let at = signal.vehicle_at(
            WallTime::from_nanos(MS),
            Some(WallTime::from_nanos(24 * MS)),
        );
        let moved = (at.pos_ecef - site().pos_ecef).into_buf();
        approx::assert_abs_diff_eq!(moved[0], 7.5, epsilon = 1e-6);
    }

    #[test]
    fn test_without_a_clock_the_vehicle_is_where_it_is_now() {
        let mut motion = still(WallTime::from_nanos(0));
        motion.vel_ecef = Vec3::from_buf([300.0, 0.0, 0.0]);
        let signal = Signal::new(engine(), motion);
        let at = signal.vehicle_at(WallTime::from_nanos(10 * MS), None);
        let moved = (at.pos_ecef - site().pos_ecef).into_buf();
        approx::assert_abs_diff_eq!(moved[0], 3.0, epsilon = 1e-6);
    }

    #[test]
    fn test_a_stale_state_is_neither_valid_nor_moved_on() {
        let mut motion = still(WallTime::from_nanos(0));
        motion.vel_ecef = Vec3::from_buf([300.0, 0.0, 0.0]);
        let mut signal = Signal::new(engine(), motion);
        let late = WallTime::from_nanos(51 * MS);
        assert_eq!(signal.vehicle_at(late, None).pos_ecef, site().pos_ecef);
        let next = NextBlock {
            run: RunId::new(2).unwrap(),
            first_sample: 8_000,
            leaves_at: None,
        };
        let block = signal.next_block(late, &next);
        assert!(!block.valid);
        assert_eq!((block.run.get(), block.first_sample), (2, 8_000));
        assert!(
            signal
                .next_block(WallTime::from_nanos(50 * MS), &next)
                .valid
        );
    }

    #[test]
    fn test_a_state_that_is_not_a_number_is_not_taken() {
        let mut signal = Signal::new(engine(), still(WallTime::from_nanos(0)));
        let mut bad = still(WallTime::from_nanos(MS));
        bad.vel_ecef = Vec3::from_buf([f64::NAN, 0.0, 0.0]);
        assert!(!signal.update_motion(bad));
        assert_eq!(signal.motion.time, WallTime::from_nanos(0));
    }
}
