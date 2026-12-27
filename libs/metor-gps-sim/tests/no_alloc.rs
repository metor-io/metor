//! Steps run in real time, so they must not allocate.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use metor_gps_sim::{
    Broadcast, Engine, EngineConfig, Epoch, Geodetic, Iq16, Motion, SIGNAL_DBFS, STEP_SAMPLES,
    Signal, Vec3, VehicleState,
};
use metor_sdr::power::{Db, Dbfs, Dbm, PowerPlan};
use metor_sdr::radio::{RadioError, Transmitter};
use metor_sdr::sender::{Sender, SenderInput, Session};
use metor_sdr::timebase::{ClockReading, HostTime, RadioTime, SteadyTime, WallTime};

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
    let site = Geodetic::from_radians(0.6, 2.4, 100.0);
    VehicleState::stationary(site.to_ecef())
}

/// Just before a new frame, with new ephemerides.
fn engine() -> Engine {
    let config = EngineConfig {
        noise_seed: Some(1),
        ..Default::default()
    };
    let broadcast = Broadcast::from_rinex(include_str!("data/brdc0010.22n")).unwrap();
    let start = Epoch::from_gpst_seconds(2190.0 * 604_800.0 + 521_999.9);
    Engine::new(config, broadcast, start, &site()).unwrap()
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
        Ok(RadioTime::from_nanos(0))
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
    let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
    assert_no_allocations(|| engine.step(&state, &mut iq));
}

/// A block made and sent, as the `gps_sim` and `radio` systems would.
fn check_signal_and_sender() {
    let plan = PowerPlan::new(Db(30.0), Dbm(-85.0), Dbfs(SIGNAL_DBFS)).unwrap();
    let mut step = 0i64;
    let host_at = |step: i64| HostTime {
        wall: WallTime::from_nanos(1_700_000_000_000_000_000 + step * 1_000_000),
        steady: SteadyTime::from_nanos(step * 1_000_000),
    };
    let mut signal = Signal::new(engine(), motion(host_at(0).wall));
    let mut sender = Sender::new(Quiet, plan);
    assert_no_allocations(|| {
        let now = host_at(step);
        step += 1;
        signal.update_motion(motion(now.wall));
        sender.apply(SenderInput::Armed(Session::new(1), now));
        let reading =
            ClockReading::new(now, RadioTime::from_nanos(now.steady.as_nanos()), now).unwrap();
        sender.apply(SenderInput::Clock(reading));
        let next = sender.next_block(now).unwrap();
        let block = signal.next_block(now.wall, &next);
        assert!(sender.send(now, Some(block)).is_streaming());
        assert!(sender.status(now).rf.is_active());
    });
}

fn motion(time: WallTime) -> Motion {
    Motion {
        time,
        state: site(),
        vel_ecef: Vec3::from_buf([0.0; 3]),
        rate_body: Vec3::from_buf([0.0; 3]),
    }
}

#[test]
fn test_steps_do_not_allocate() {
    check_engine();
    check_signal_and_sender();
}
