//! Tests that need UHD, and a B200. They send only zeros, with no gain.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use metor_gps_sim::Iq16;
use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::radio::{Monitor, RadioEvent, Transmitter};
use metor_gps_sim::timebase::HostTime;
use metor_gps_sim_uhd::{B200, B200Monitor, Options, UhdError, open};

const RUN: Duration = Duration::from_secs(60);
/// The radio's clock and the host's must be this close (ppm).
const DRIFT: f64 = 10.0;

#[test]
#[ignore = "needs UHD"]
fn test_a_missing_radio_says_so() {
    let options = Options {
        serial: Some("none-such".into()),
        ..Options::default()
    };
    let error = open(&options).err().unwrap();
    println!("{error}");
    let UhdError::Call { call, message, .. } = error else {
        panic!("{error}");
    };
    assert_eq!(call, "usrp_make");
    assert!(message.contains("No devices found"));
}

/// Sends zeros for the whole run.
fn send_zeros(mut radio: B200, done: &AtomicBool) {
    let zeros = [Iq16::default(); STEP_SAMPLES];
    let started = Instant::now();
    radio.start().unwrap();
    while started.elapsed() < RUN {
        radio.send(&zeros).unwrap();
    }
    done.store(true, Ordering::Relaxed);
}

/// What reading the radio's clock showed.
#[derive(Default)]
struct Watched {
    round_trips: Vec<Duration>,
    /// The radio's time less the host's (ns), at each reading's middle.
    offsets: Vec<(i64, i64)>,
    events: Vec<RadioEvent>,
}

fn watch(radio: &mut B200Monitor, done: &AtomicBool) -> Watched {
    let mut watched = Watched::default();
    while !done.load(Ordering::Relaxed) {
        let before = HostTime::now().steady;
        let now = radio.now().unwrap().0;
        let after = HostTime::now().steady;
        let middle = (before + after) / 2;
        watched
            .round_trips
            .push(Duration::from_nanos((after - before) as u64));
        watched.offsets.push((middle, now - middle));
        watched
            .events
            .extend(radio.event(Duration::from_secs(1)).unwrap());
    }
    watched
}

#[test]
#[ignore = "needs a B200"]
fn test_a_minute_of_zeros() {
    let (radio, mut monitor) = open(&Options::default()).unwrap();
    assert_eq!(monitor.gain().unwrap(), 0.0);
    let done = AtomicBool::new(false);
    let mut watched = thread::scope(|scope| {
        scope.spawn(|| send_zeros(radio, &done));
        watch(&mut monitor, &done)
    });

    watched.round_trips.sort();
    let trips = &watched.round_trips;
    println!(
        "clock readings took {:?}, {:?}, and {:?}: least, median, and most",
        trips[0],
        trips[trips.len() / 2],
        trips[trips.len() - 1]
    );
    let [first, .., last] = watched.offsets[..] else {
        panic!("the clock was read too few times");
    };
    let drift = (last.1 - first.1) as f64 / (last.0 - first.0) as f64 * 1e6;
    println!("the radio's clock is fast by {drift:.2} ppm");
    assert_eq!(watched.events, []);
    assert!(drift.abs() < DRIFT);
}

#[test]
#[ignore = "needs a B200"]
fn test_a_pause_is_an_underrun_and_a_restart_is_not() {
    let (mut radio, mut monitor) = open(&Options::default()).unwrap();
    let zeros = [Iq16::default(); STEP_SAMPLES];
    let send = |radio: &mut B200| {
        for _ in 0..500 {
            radio.send(&zeros).unwrap();
        }
    };
    let wait = Duration::from_millis(100);
    radio.start().unwrap();
    send(&mut radio);
    radio.start().unwrap();
    send(&mut radio);
    assert_eq!(monitor.event(wait).unwrap(), None);

    thread::sleep(wait);
    send(&mut radio);
    assert_eq!(monitor.event(wait).unwrap(), Some(RadioEvent::Underrun));
}
