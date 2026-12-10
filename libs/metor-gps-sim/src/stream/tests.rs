use hifitime::TimeUnits;

use super::*;
use crate::fake_radio::Fake;
use crate::timebase::WallTime;
use crate::{EngineConfig, Quat, V3, reference};

const MS: i64 = 1_000_000;
const EPOCH: i64 = 1_700_000_000_000_000_000;
const GAIN: f64 = 36.0;

/// A bench with an operator, a vehicle, and a radio.
struct Bench {
    radio: Fake,
    stream: Stream<Fake>,
    /// Milliseconds since the start.
    t: i64,
    arm: Option<Session>,
    /// Milliseconds by which the host's wall clock has been set.
    set: i64,
    vehicle: bool,
    moves: V3,
}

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

pub(crate) fn still(time: WallTime) -> Motion {
    Motion {
        time,
        state: site(),
        vel_ecef: V3::zeros(),
        rate_body: V3::zeros(),
    }
}

impl Bench {
    fn new() -> Self {
        let radio = Fake::default();
        let motion = still(WallTime(EPOCH));
        let mut bench = Self {
            radio: radio.clone(),
            stream: Stream::new(radio, engine(), GAIN, motion),
            t: 0,
            arm: None,
            set: 0,
            vehicle: true,
            moves: V3::zeros(),
        };
        bench.read_clock();
        bench
    }

    /// A bench with its RF on.
    fn armed() -> Self {
        let mut bench = Self::new();
        bench.arm = Some(Session(1));
        bench.run(5);
        assert!(bench.radio.loud());
        bench
    }

    fn now(&self) -> HostTime {
        HostTime {
            wall: WallTime(EPOCH + (self.t + self.set) * MS),
            steady: self.t * MS,
        }
    }

    fn read_clock(&mut self) {
        let now = self.now();
        self.stream.apply(Input::Clock(Reading {
            before: now,
            radio: RadioTime(now.steady),
            after: now,
        }));
    }

    fn step(&mut self) -> bool {
        let now = self.now();
        if self.vehicle {
            let mut motion = still(now.wall);
            motion.vel_ecef = self.moves;
            self.stream.apply(Input::Motion(motion));
        }
        if let Some(session) = self.arm {
            self.stream.apply(Input::Armed(session, now));
        }
        self.t += 1;
        self.stream.step(now)
    }

    fn run(&mut self, steps: i64) {
        for _ in 0..steps {
            self.step();
        }
    }

    /// Steps until the RF is off, and returns how many that took.
    fn time_to_mute(&mut self) -> i64 {
        let start = self.t;
        while self.radio.loud() {
            assert!(self.t - start < 500, "never muted");
            self.step();
        }
        assert!(self.radio.sends_zeros());
        self.t - start
    }

    fn muted(&self) -> Muted {
        self.stream.status(self.now()).rf.unwrap_err()
    }

    /// Asserts that this fault holds until the operator arms again.
    fn assert_faulted(&mut self, fault: Fault) {
        self.run(5);
        assert_eq!(self.muted(), fault.into());
        assert!(!self.radio.loud());

        // The same session resuming after a pause is not arming again.
        let session = self.arm.take();
        self.run(150);
        self.arm = session;
        self.run(5);
        assert!(!self.radio.loud());

        self.t += 1_000;
        self.arm = Some(Session(2));
        self.run(5);
        assert_eq!(self.stream.status(self.now()).rf, Ok(()));
        assert!(self.radio.loud());
    }
}

#[test]
fn test_muted_until_armed() {
    let mut bench = Bench::new();
    bench.run(20);
    assert_eq!(bench.muted(), Muted::NotArmed);
    assert!(bench.radio.sends_zeros());
    assert!(!bench.radio.loud());
    bench.arm = Some(Session(1));
    bench.run(1);
    assert_eq!(bench.stream.status(bench.now()).rf, Ok(()));
    assert_eq!(bench.radio.log().gain, Some(GAIN));
    assert!(!bench.radio.sends_zeros());
    assert!(bench.radio.loud());
}

#[test]
fn test_muted_when_the_operator_stops() {
    let mut bench = Bench::armed();
    bench.arm = None;
    assert!(bench.time_to_mute() <= 101);
    assert_eq!(bench.muted(), Muted::NotArmed);
    bench.arm = Some(Session(1));
    bench.run(1);
    assert!(bench.radio.loud());
}

#[test]
fn test_muted_when_the_vehicle_stops() {
    let mut bench = Bench::armed();
    bench.vehicle = false;
    assert!(bench.time_to_mute() <= 51);
    assert_eq!(bench.muted(), Muted::NoState);
    bench.vehicle = true;
    bench.run(1);
    assert!(bench.radio.loud());
}

#[test]
fn test_a_state_from_the_future_or_not_a_number_is_not_used() {
    for bad in [f64::NAN, f64::INFINITY] {
        let mut bench = Bench::armed();
        bench.moves = V3::from_buf([bad, 0.0, 0.0]);
        assert!(bench.time_to_mute() <= 51);
    }
    let mut bench = Bench::armed();
    bench.vehicle = false;
    let ahead = WallTime(bench.now().wall.0 + 3_600_000 * MS);
    bench.stream.apply(Input::Motion(still(ahead)));
    bench.run(1);
    assert!(!bench.radio.loud());
}

#[test]
fn test_muted_until_the_clock_is_read() {
    let mut bench = Bench::new();
    bench.stream.timebase = None;
    bench.arm = Some(Session(1));
    bench.run(5);
    assert_eq!(bench.muted(), Muted::NoClock);
    assert!(!bench.radio.loud());
}

#[test]
fn test_radio_events_are_faults() {
    for (event, fault) in [
        (RadioEvent::Underrun, Fault::Underrun),
        (RadioEvent::Late, Fault::Late),
    ] {
        let mut bench = Bench::armed();
        bench.stream.apply(Input::Event(event));
        bench.assert_faulted(fault);
        assert_eq!(bench.radio.log().starts, 2);
    }
}

#[test]
fn test_radio_errors_are_faults() {
    let error = RadioError::Driver(7);
    let mut bench = Bench::armed();
    bench.radio.log().send_fails = true;
    bench.run(1);
    bench.radio.log().send_fails = false;
    bench.assert_faulted(error.into());

    let mut bench = Bench::armed();
    bench.stream.apply(Input::MonitorFailed(error));
    bench.assert_faulted(error.into());
}

#[test]
fn test_a_clock_step_is_a_fault() {
    let mut bench = Bench::armed();
    bench.set = 20;
    bench.read_clock();
    let step = ClockStep { by: 20 * MS };
    bench.assert_faulted(step.into());
}

#[test]
fn test_a_fault_before_arming_does_not_outlast_it() {
    let mut bench = Bench::new();
    bench.stream.apply(Input::Event(RadioEvent::Underrun));
    bench.arm = Some(Session(1));
    bench.run(1);
    assert!(bench.radio.loud());
}

#[test]
fn test_zeros_are_sent_even_if_the_gain_cannot_be_cut() {
    let mut bench = Bench::armed();
    bench.radio.log().gain_fails = true;
    bench.arm = None;
    bench.run(105);
    assert!(bench.radio.sends_zeros() || bench.stream.run.is_none());
    // The gain is cut as soon as it can be.
    bench.radio.log().gain_fails = false;
    bench.run(1_100);
    assert_eq!(bench.radio.log().gain, Some(0.0));
}

#[test]
fn test_a_radio_that_will_not_start_is_tried_once_a_second() {
    let mut bench = Bench::new();
    bench.radio.log().start_fails = true;
    assert!(!bench.step());
    bench.radio.log().start_fails = false;
    bench.run(500);
    assert_eq!(bench.radio.log().starts, 0);
    bench.run(501);
    assert_eq!(bench.radio.log().starts, 1);
}

#[test]
fn test_dropping_the_stream_cuts_the_gain() {
    let Bench { radio, stream, .. } = Bench::armed();
    drop(stream);
    assert_eq!(radio.log().gain, Some(0.0));
}

/// Arming late gives just what would have been sent by then.
#[test]
fn test_muting_does_not_hold_up_the_signal() {
    let mut bench = Bench::new();
    bench.run(60);
    bench.arm = Some(Session(1));
    bench.run(1);

    let (mut engine, mut iq) = (engine(), vec![Iq16::default(); STEP_SAMPLES]);
    for _ in 0..61 {
        engine.step(&site(), &Faults::default(), &mut iq).unwrap();
    }
    assert_eq!(bench.radio.log().last, iq);
    assert_eq!(bench.stream.status(bench.now()).sent, 61);
}

/// The radio's queue is long, so samples leave well after they are made.
#[test]
fn test_the_vehicle_is_where_it_will_be_when_samples_leave() {
    let mut bench = Bench::new();
    bench.moves = V3::from_buf([300.0, 0.0, 0.0]);
    bench.step();
    let run = Run {
        start: RadioTime(20 * MS),
        steps: 4,
    };
    // The state is from 0 ms, and the next step ends at 25 ms.
    let pos = bench.stream.vehicle(bench.now(), run).pos_ecef;
    let moved = (pos - site().pos_ecef).into_buf();
    approx::assert_abs_diff_eq!(moved[0], 7.5, epsilon = 1e-6);
}

#[test]
fn test_status_lists_the_sky() {
    let mut bench = Bench::armed();
    bench.run(1);
    let status = bench.stream.status(bench.now());
    assert_eq!(status.gain, GAIN);
    let seen: Vec<_> = status.sky.iter().flatten().collect();
    assert!(seen.len() >= 4);
    assert!(seen.iter().all(|view| view.cn0 == 45.0));
    assert_eq!(1.milliseconds().total_nanoseconds(), i128::from(STEP_NANOS));
}
