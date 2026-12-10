//! A step runs in real time, so it must not allocate.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{Broadcast, Engine, EngineConfig, Epoch, Faults, Iq16, Quat, VehicleState};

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

#[test]
fn test_step_does_not_allocate() {
    let site = Geodetic {
        latitude: 0.6,
        longitude: 2.4,
        altitude: 100.0,
    };
    let state = VehicleState {
        pos_ecef: site.to_ecef(),
        body_to_ecef: Quat::identity(),
    };
    let config = EngineConfig {
        noise: Some(1),
        ..Default::default()
    };
    let broadcast = Broadcast::from_rinex(include_str!("data/brdc0010.22n")).unwrap();
    let start = Epoch::from_gpst_seconds(2190.0 * 604_800.0 + 521_999.9);
    let mut engine = Engine::new(&config, &broadcast, start, &state).unwrap();
    let faults = Faults::default();
    let mut iq = vec![Iq16::default(); STEP_SAMPLES];

    // Long enough to start a new frame, with new ephemerides.
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..300 {
        engine.step(&state, &faults, &mut iq).unwrap();
    }
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), before);
}
