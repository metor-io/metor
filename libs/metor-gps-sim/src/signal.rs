//! Makes the blocks a radio asks for, from where the vehicle will be.

use metor_sdr::sender::{Block, Next};
use metor_sdr::timebase::WallTime;

use crate::engine::STEP_SAMPLES;
use crate::{Engine, EngineError, Faults, Iq16, Motion, SatelliteView, VehicleState};

/// How old (ns) the vehicle's state may be.
const STATE_AGE: i64 = 50_000_000;
const STEP_NANOS: i64 = metor_sdr::BLOCK_NANOS;

/// The engine, and where the vehicle is.
pub struct Signal {
    engine: Engine,
    motion: Motion,
    faults: Faults,
    iq: Vec<Iq16>,
}

impl Signal {
    pub fn new(engine: Engine, motion: Motion) -> Self {
        Self {
            engine,
            motion,
            faults: Faults::default(),
            iq: vec![Iq16::default(); STEP_SAMPLES],
        }
    }

    /// Takes a newer state, unless it is not a number.
    pub fn apply(&mut self, motion: Motion) {
        if motion.is_finite() {
            self.motion = motion;
        }
    }

    /// The block `next` asks for. It is valid while the vehicle's state is
    /// recent.
    pub fn make(&mut self, now: WallTime, next: &Next) -> Result<Block<'_>, EngineError> {
        let fresh = self.is_fresh(now);
        let end = self.vehicle(now, next.leaves);
        self.engine.step(&end, &self.faults, &mut self.iq)?;
        Ok(Block {
            run: next.run,
            first: next.first,
            valid: fresh,
            samples: &self.iq,
        })
    }

    pub fn sky(&self) -> impl Iterator<Item = SatelliteView> + '_ {
        self.engine.sky()
    }

    fn is_fresh(&self, now: WallTime) -> bool {
        (now.0 - self.motion.time.0).abs() <= STATE_AGE
    }

    /// The vehicle when the block's last sample leaves, if the block's first
    /// leaves at `leaves`.
    fn vehicle(&self, now: WallTime, leaves: Option<WallTime>) -> VehicleState {
        if !self.is_fresh(now) {
            return self.motion.state;
        }
        let end = leaves.map_or(now, |at| WallTime(at.0 + STEP_NANOS));
        self.motion.at(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineConfig, Quat, V3, reference};

    const MS: i64 = 1_000_000;

    fn engine() -> Engine {
        let config = EngineConfig {
            noise: Some(1),
            ..Default::default()
        };
        let reference::Reference { time, .. } = reference::load();
        Engine::new(&config, &reference::broadcast(), time, &site()).unwrap()
    }

    fn site() -> VehicleState {
        VehicleState {
            pos_ecef: reference::load().site,
            body_to_ecef: Quat::identity(),
        }
    }

    fn still(time: WallTime) -> Motion {
        Motion {
            time,
            state: site(),
            vel_ecef: V3::zeros(),
            rate_body: V3::zeros(),
        }
    }

    #[test]
    fn test_the_vehicle_is_where_it_will_be_when_the_block_ends() {
        let mut motion = still(WallTime(0));
        motion.vel_ecef = V3::from_buf([300.0, 0.0, 0.0]);
        let signal = Signal::new(engine(), motion);
        let at = signal.vehicle(WallTime(MS), Some(WallTime(24 * MS)));
        let moved = (at.pos_ecef - site().pos_ecef).into_buf();
        approx::assert_abs_diff_eq!(moved[0], 7.5, epsilon = 1e-6);
    }

    #[test]
    fn test_without_a_clock_the_vehicle_is_where_it_is_now() {
        let mut motion = still(WallTime(0));
        motion.vel_ecef = V3::from_buf([300.0, 0.0, 0.0]);
        let signal = Signal::new(engine(), motion);
        let at = signal.vehicle(WallTime(10 * MS), None);
        let moved = (at.pos_ecef - site().pos_ecef).into_buf();
        approx::assert_abs_diff_eq!(moved[0], 3.0, epsilon = 1e-6);
    }

    #[test]
    fn test_a_stale_state_is_neither_valid_nor_moved_on() {
        let mut motion = still(WallTime(0));
        motion.vel_ecef = V3::from_buf([300.0, 0.0, 0.0]);
        let mut signal = Signal::new(engine(), motion);
        let late = WallTime(51 * MS);
        assert_eq!(signal.vehicle(late, None).pos_ecef, site().pos_ecef);
        let next = Next {
            run: 2,
            first: 8_000,
            leaves: None,
        };
        let block = signal.make(late, &next).unwrap();
        assert!(!block.valid);
        assert_eq!((block.run, block.first), (2, 8_000));
        assert!(signal.make(WallTime(50 * MS), &next).unwrap().valid);
    }

    #[test]
    fn test_a_state_that_is_not_a_number_is_not_taken() {
        let mut signal = Signal::new(engine(), still(WallTime(0)));
        let mut bad = still(WallTime(MS));
        bad.vel_ecef = V3::from_buf([f64::NAN, 0.0, 0.0]);
        signal.apply(bad);
        assert_eq!(signal.motion.time, WallTime(0));
    }
}
