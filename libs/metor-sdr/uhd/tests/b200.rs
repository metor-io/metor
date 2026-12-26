//! Tests that need UHD, and a B200. They send only zeros, with no gain.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use metor_sdr::radio::{Monitor, RadioEvent, Transmitter};
use metor_sdr::timebase::HostTime;
use metor_sdr::{BLOCK_SAMPLES, Iq16};
use metor_sdr_uhd::{B200, B200Monitor, B200Options, UhdError};

/// GPS L1 (Hz). These tests send nothing, so any frequency would do.
const L1_HZ: f64 = 1_575.42e6;

const RUN: Duration = Duration::from_secs(60);
/// The radio's clock and the host's must be this close (ppm).
const DRIFT: f64 = 10.0;

#[test]
#[ignore = "needs UHD"]
fn test_a_missing_radio_says_so() {
    let options = B200Options::new(L1_HZ).with_serial("none-such");
    let error = B200::open(&options).err().unwrap();
    println!("{error}");
    let UhdError::Call { call, message, .. } = error else {
        panic!("{error}");
    };
    assert_eq!(call, "usrp_make");
    assert!(message.contains("No devices found"));
}

/// Sends zeros for the whole run.
fn send_zeros(mut radio: B200, done: &AtomicBool) {
    let zeros = [Iq16::ZERO; BLOCK_SAMPLES];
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
        let before = HostTime::now().steady.as_nanos();
        let now = radio.radio_time().unwrap().as_nanos();
        let after = HostTime::now().steady.as_nanos();
        let middle = (before + after) / 2;
        watched
            .round_trips
            .push(Duration::from_nanos((after - before) as u64));
        watched.offsets.push((middle, now - middle));
        watched
            .events
            .extend(radio.recv_event(Duration::from_secs(1)).unwrap());
    }
    watched
}

#[test]
#[ignore = "needs a B200"]
fn test_a_minute_of_zeros() {
    let (radio, mut monitor) = B200::open(&B200Options::new(L1_HZ)).unwrap();
    assert_eq!(monitor.gain_db().unwrap(), 0.0);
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
    let (mut radio, mut monitor) = B200::open(&B200Options::new(L1_HZ)).unwrap();
    let zeros = [Iq16::ZERO; BLOCK_SAMPLES];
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
    assert_eq!(monitor.recv_event(wait).unwrap(), None);

    thread::sleep(wait);
    send(&mut radio);
    assert_eq!(
        monitor.recv_event(wait).unwrap(),
        Some(RadioEvent::Underrun)
    );
}

/// A stream ended as soon as it faults does not fault the next, however
/// little it was sent.
#[test]
#[ignore = "needs a B200"]
fn test_a_stream_after_an_underrun_does_not_underrun() {
    let (mut radio, mut monitor) = B200::open(&B200Options::new(L1_HZ)).unwrap();
    let zeros = [Iq16::ZERO; BLOCK_SAMPLES];
    let wait = Duration::from_millis(100);
    radio.start().unwrap();
    for _ in 0..500 {
        radio.send(&zeros).unwrap();
    }
    thread::sleep(wait);
    radio.send(&zeros).unwrap();
    assert_eq!(
        monitor.recv_event(wait).unwrap(),
        Some(RadioEvent::Underrun)
    );
    radio.stop().unwrap();

    for _ in 0..3 {
        thread::sleep(Duration::from_secs(1));
        radio.start().unwrap();
        radio.send(&zeros).unwrap();
        radio.stop().unwrap();
        assert_eq!(monitor.recv_event(wait).unwrap(), None);
    }
    thread::sleep(Duration::from_secs(1));
    radio.start().unwrap();
    for _ in 0..500 {
        radio.send(&zeros).unwrap();
    }
    assert_eq!(monitor.recv_event(wait).unwrap(), None);
}
