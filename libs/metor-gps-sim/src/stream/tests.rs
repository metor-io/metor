use metor_sdr::BLOCK_SAMPLES;
use metor_sdr::fake::Fake;
use metor_sdr::timebase::{RadioTime, WallTime};

use super::*;
use crate::{EngineConfig, Faults, Iq16, Quat, V3, VehicleState, reference};

const MS: i64 = 1_000_000;
const EPOCH: i64 = 1_700_000_000_000_000_000;
pub(crate) const PLAN: PowerPlan = PowerPlan {
    attenuation: 30.0,
    level: -85.0,
    signal: crate::engine::SIGNAL_DBFS,
};

pub(crate) fn engine() -> Engine {
    let config = EngineConfig {
        noise: Some(1),
        ..Default::default()
    };
    let reference::Reference { time, .. } = reference::load();
    Engine::new(&config, &reference::broadcast(), time, &site()).unwrap()
}

pub(crate) fn site() -> VehicleState {
    VehicleState {
        pos_ecef: reference::load().site,
        body_to_ecef: Quat::identity(),
    }
}

pub(crate) fn still(time: WallTime) -> Motion {
    Motion {
        time,
        state: site(),
        vel_ecef: V3::zeros(),
        rate_body: V3::zeros(),
    }
}

/// A stream with an operator, a vehicle that stands still, and a radio.
struct Bench {
    radio: Fake,
    stream: Stream<Fake>,
    /// Milliseconds since the start.
    t: i64,
    arm: Option<Session>,
    vehicle: bool,
}

impl Bench {
    fn new() -> Self {
        let radio = Fake::default();
        let stream = Stream::new(radio.clone(), engine(), &PLAN, still(WallTime(EPOCH)));
        let mut bench = Self {
            radio,
            stream: stream.unwrap(),
            t: 0,
            arm: None,
            vehicle: true,
        };
        let now = bench.now();
        bench.stream.apply(Input::Clock(Reading {
            before: now,
            radio: RadioTime(now.steady),
            after: now,
        }));
        bench
    }

    fn now(&self) -> HostTime {
        HostTime {
            wall: WallTime(EPOCH + self.t * MS),
            steady: self.t * MS,
        }
    }

    fn run(&mut self, steps: i64) {
        for _ in 0..steps {
            let now = self.now();
            if self.vehicle {
                self.stream.apply(Input::Motion(still(now.wall)));
            }
            if let Some(session) = self.arm {
                self.stream.apply(Input::Armed(session, now));
            }
            self.t += 1;
            self.stream.step(now).unwrap();
        }
    }

    fn rf(&self) -> Result<(), Muted> {
        self.stream.status(self.now()).radio.rf
    }
}

#[test]
fn test_it_is_sent_once_armed() {
    let mut bench = Bench::new();
    bench.run(20);
    assert_eq!(bench.rf(), Err(Muted::NotArmed));
    assert!(bench.radio.sends_zeros());
    bench.arm = Some(Session(1));
    bench.run(1);
    assert_eq!(bench.rf(), Ok(()));
    assert!(bench.radio.loud());
    assert!(!bench.radio.sends_zeros());
}

#[test]
fn test_muted_when_the_vehicle_stops() {
    let mut bench = Bench::new();
    bench.arm = Some(Session(1));
    bench.run(5);
    bench.vehicle = false;
    bench.run(50);
    assert!(bench.radio.loud());
    bench.run(1);
    assert_eq!(bench.rf(), Err(Muted::Invalid));
    assert!(!bench.radio.loud());
    assert!(bench.radio.sends_zeros());
    bench.vehicle = true;
    bench.run(1);
    assert!(bench.radio.loud());
}

#[test]
fn test_a_state_from_the_future_is_not_used() {
    let mut bench = Bench::new();
    bench.arm = Some(Session(1));
    bench.run(5);
    bench.vehicle = false;
    let ahead = WallTime(bench.now().wall.0 + 3_600_000 * MS);
    bench.stream.apply(Input::Motion(still(ahead)));
    bench.run(1);
    assert!(!bench.radio.loud());
}

/// Arming late gives just what would have been sent by then.
#[test]
fn test_muting_does_not_hold_up_the_signal() {
    let mut bench = Bench::new();
    bench.run(60);
    bench.arm = Some(Session(1));
    bench.run(1);

    let (mut engine, mut iq) = (engine(), vec![Iq16::default(); BLOCK_SAMPLES]);
    for _ in 0..61 {
        engine.step(&site(), &Faults::default(), &mut iq).unwrap();
    }
    assert_eq!(bench.radio.log().last, iq);
    assert_eq!(bench.stream.status(bench.now()).radio.sent, 61);
}

#[test]
fn test_the_engine_is_never_too_loud() {
    let mut bench = Bench::new();
    bench.arm = Some(Session(1));
    bench.run(2_000);
    assert_eq!(bench.rf(), Ok(()));
}

#[test]
fn test_status_lists_the_sky() {
    let mut bench = Bench::new();
    bench.arm = Some(Session(1));
    bench.run(5);
    let status = bench.stream.status(bench.now());
    assert_eq!(status.radio.gain, PLAN.gain().unwrap());
    let seen: Vec<_> = status.sky.iter().flatten().collect();
    assert!(seen.len() >= 4);
    assert!(seen.iter().all(|view| view.cn0 == 45.0));
}
