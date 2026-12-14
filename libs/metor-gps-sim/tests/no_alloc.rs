//! Steps run in real time, so they must not allocate.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use metor_gps_sim::engine::{SIGNAL_DBFS, STEP_SAMPLES};
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::signal::Signal;
use metor_gps_sim::{
    Broadcast, Engine, EngineConfig, Epoch, Faults, Iq16, Motion, Quat, V3, VehicleState,
};
use metor_sdr::power::PowerPlan;
use metor_sdr::radio::{RadioError, Transmitter};
use metor_sdr::sender::{Input, Sender, Session};
use metor_sdr::timebase::{HostTime, RadioTime, Reading, WallTime};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn site() -> VehicleState {
    let site = Geodetic {
        latitude: 0.6,
        longitude: 2.4,
        altitude: 100.0,
    };
    VehicleState {
        pos_ecef: site.to_ecef(),
        body_to_ecef: Quat::identity(),
    }
}

/// Just before a new frame, with new ephemerides.
fn engine() -> Engine {
    let config = EngineConfig {
        noise: Some(1),
        ..Default::default()
    };
    let broadcast = Broadcast::from_rinex(include_str!("data/brdc0010.22n")).unwrap();
    let start = Epoch::from_gpst_seconds(2190.0 * 604_800.0 + 521_999.9);
    Engine::new(&config, &broadcast, start, &site()).unwrap()
}

/// Asserts that `step` does not allocate. The count is of every thread, so
/// only one test may use it.
fn assert_no_allocations(mut step: impl FnMut()) {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..300 {
        step();
    }
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), before);
}

struct Quiet;

impl Transmitter for Quiet {
    fn start(&mut self) -> Result<RadioTime, RadioError> {
        Ok(RadioTime(0))
    }

    fn stop(&mut self) -> Result<(), RadioError> {
        Ok(())
    }

    fn send(&mut self, _: &[Iq16]) -> Result<(), RadioError> {
        Ok(())
    }

    fn set_gain(&mut self, _: f64) -> Result<(), RadioError> {
        Ok(())
    }
}

fn check_engine() {
    let (mut engine, state) = (engine(), site());
    let faults = Faults::default();
    let mut iq = vec![Iq16::default(); STEP_SAMPLES];
    assert_no_allocations(|| engine.step(&state, &faults, &mut iq).unwrap());
}

/// A block made and sent, as the `gps_sim` and `radio` systems would.
fn check_signal_and_sender() {
    let plan = PowerPlan {
        attenuation: 30.0,
        level: -85.0,
        signal: SIGNAL_DBFS,
    };
    let mut step = 0i64;
    let host_at = |step: i64| HostTime {
        wall: WallTime(1_700_000_000_000_000_000 + step * 1_000_000),
        steady: step * 1_000_000,
    };
    let mut signal = Signal::new(engine(), motion(host_at(0).wall));
    let mut sender = Sender::new(Quiet, &plan).unwrap();
    assert_no_allocations(|| {
        let now = host_at(step);
        step += 1;
        signal.apply(motion(now.wall));
        sender.apply(Input::Armed(Session(1), now));
        sender.apply(Input::Clock(Reading {
            before: now,
            radio: RadioTime(now.steady),
            after: now,
        }));
        let next = sender.next(now).unwrap();
        let block = signal.make(now.wall, &next).unwrap();
        assert!(sender.send(now, Some(block)));
        assert!(sender.status(now).rf.is_ok());
    });
}

fn motion(time: WallTime) -> Motion {
    Motion {
        time,
        state: site(),
        vel_ecef: V3::from_buf([0.0; 3]),
        rate_body: V3::from_buf([0.0; 3]),
    }
}

#[test]
fn test_steps_do_not_allocate() {
    check_engine();
    check_signal_and_sender();
}
