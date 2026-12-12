//! Runs the pack in a coordinator, fed the signal of a fixed place as a radio
//! would hear it, in real time. Most tests run a script in place of
//! GNSS-SDR; `just gps-gnss-sdr` runs GNSS-SDR itself.

use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use metor_fsw_3::alarm::{ClearedMsg, RaisedMsg};
use metor_fsw_3::coordinator::{Coordinator, CoordinatorConfig, InputConfig, SystemConfig};
use metor_fsw_3::serde_json::{Value, json};
use metor_fsw_3::{FrameBytes, Input, Output, Timestamp, system};
use metor_gnss_contracts::{GnssFix, GnssSky};
use metor_gnss_sdr::GnssSdrStatus;
use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{Broadcast, Engine, EngineConfig, Epoch, Faults, Iq16, VehicleState};
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock};
use zerocopy::IntoBytes;

const RINEX: &str = include_str!("../../metor-gps-sim/tests/data/brdc0010.22n");
/// The start of a frame, half an hour into 2022.
const START: f64 = 2190.0 * 604_800.0 + 520_200.0;
/// Tokyo station.
const PLACE: [f64; 3] = [35.681298, 139.766247, 10.0];
const CN0: f64 = 45.0;
/// How long a block lasts (µs).
const BLOCK_MICROS: i64 = 1_000;

/// The largest error allowed in a fix (m), the share within it, and how
/// long the first may take.
const TOLERANCE: f64 = 10.0;
const SHARE: f64 = 0.9;
const FIRST_FIX: Duration = Duration::from_secs(90);
/// How long fixes are checked after the first.
const CHECKED: Duration = Duration::from_secs(60);
/// The largest error allowed in C/N0 (dB).
const CN0_TOLERANCE: f64 = 3.0;

fn site() -> Geodetic {
    let [latitude, longitude, altitude] = PLACE;
    Geodetic {
        latitude: latitude.to_radians(),
        longitude: longitude.to_radians(),
        altitude,
    }
}

/// What the test sees.
#[derive(Clone, Default)]
struct Seen {
    fixes: Rc<RefCell<Vec<GnssFix>>>,
    /// The newest sky: each satellite's PRN and C/N0.
    sky: Rc<RefCell<Vec<(u8, f64)>>>,
    status: Rc<Cell<Option<GnssSdrStatus>>>,
    alarms: Rc<RefCell<Vec<String>>>,
}

/// Hears the signal of a fixed place, a block each millisecond, with a gap
/// if told to.
struct Radio {
    engine: Option<Engine>,
    state: VehicleState,
    began: Option<Timestamp>,
    /// Blocks heard so far.
    heard: u64,
    skip: Rc<Cell<u64>>,
}

impl Radio {
    fn new(engine: Option<Engine>, skip: Rc<Cell<u64>>) -> Self {
        let place = site();
        Self {
            engine,
            state: VehicleState {
                pos_ecef: place.to_ecef(),
                body_to_ecef: place.enu_to_ecef(),
            },
            began: None,
            heard: 0,
            skip,
        }
    }

    fn block(&mut self, now: Timestamp) -> IqBlock {
        let mut iq = vec![Iq16::default(); STEP_SAMPLES];
        if let Some(engine) = &mut self.engine {
            engine
                .step(&self.state, &Faults::default(), &mut iq)
                .unwrap();
        }
        let mut samples = FrameBytes([0; BLOCK_BYTES]);
        samples.0.copy_from_slice(iq.as_bytes());
        let block = IqBlock {
            timestamp: now,
            run: 1,
            first: self.heard * STEP_SAMPLES as u64,
            valid: 1,
            samples,
        };
        self.heard += 1;
        block
    }
}

#[system]
fn radio(#[state] s: &mut Radio, now: Timestamp, received: &mut Output<IqBlock>) {
    let began = *s.began.get_or_insert(now);
    let due = (now.0 - began.0) / BLOCK_MICROS;
    while (s.heard as i64) < due {
        let block = s.block(now);
        if s.skip.get() > 0 {
            s.skip.set(s.skip.get() - 1);
            continue;
        }
        let _ = received.write(&block);
    }
}

#[system]
fn watcher(
    #[state] s: &mut Seen,
    fix: &mut Input<GnssFix>,
    sky: &mut Input<GnssSky>,
    status: &mut Input<GnssSdrStatus>,
    raised: &mut Input<RaisedMsg>,
    cleared: &mut Input<ClearedMsg>,
) {
    s.fixes.borrow_mut().extend(fix.drain().flatten().copied());
    if let Ok(Some(sky)) = sky.latest() {
        let gps = sky.map(|s| &s.gps);
        *s.sky.borrow_mut() = gps.iter().map(|(prn, s)| (prn, s.cn0)).collect();
    }
    if let Ok(Some(status)) = status.latest() {
        s.status.set(Some(*status));
    }
    let mut alarms = s.alarms.borrow_mut();
    alarms.extend(raised.drain().flatten().map(|a| format!("+{}", a.def_id)));
    alarms.extend(cleared.drain().flatten().map(|a| format!("-{}", a.def_id)));
}

fn config(params: Value) -> CoordinatorConfig {
    CoordinatorConfig {
        systems: vec![
            SystemConfig::new("radio", "radio"),
            SystemConfig {
                params,
                inputs: vec![InputConfig::new("received", "radio", "received")],
                ..SystemConfig::new("receiver", "gnss_sdr")
            },
            SystemConfig {
                inputs: vec![
                    InputConfig::new("fix", "receiver", "gnss_fix"),
                    InputConfig::new("sky", "receiver", "gnss_sky"),
                    InputConfig::new("status", "receiver", "receiver_status"),
                    InputConfig::new("raised", "receiver", "alarm_raised"),
                    InputConfig::new("cleared", "receiver", "alarm_cleared"),
                ],
                ..SystemConfig::new("watcher", "watcher")
            },
        ],
        ..Default::default()
    }
}

struct Rig {
    coordinator: Coordinator,
    seen: Seen,
    skip: Rc<Cell<u64>>,
}

impl Rig {
    fn build(engine: Option<Engine>, params: Value) -> Result<Self, String> {
        let seen = Seen::default();
        let skip = Rc::new(Cell::new(0));
        let mut table = metor_gnss_sdr::pack();
        let radio_state = RefCell::new(Some(Radio::new(engine, skip.clone())));
        let make = move || radio_state.borrow_mut().take().unwrap();
        table.register("radio", radio(), make).unwrap();
        let s = seen.clone();
        table
            .register("watcher", watcher(), move || s.clone())
            .unwrap();
        let coordinator = config(params)
            .build(&table)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            coordinator,
            seen,
            skip,
        })
    }

    /// A rig whose GNSS-SDR is a script.
    fn scripted(dir: &Path, body: &str) -> Self {
        let script = dir.join("gnss-sdr");
        let find = "fifo=$(sed -n 's/^SignalSource.filename=//p' gnss-sdr.conf)";
        fs::write(&script, format!("#!/bin/sh\n{find}\n{body}\n")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Self::build(None, json!({"program": script})).unwrap()
    }

    /// A 10 ms cycle.
    fn step(&mut self) {
        self.coordinator.step(Timestamp::now());
        thread::sleep(Duration::from_millis(10));
    }

    fn run_until(&mut self, what: &str, within: Duration, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < within, "never {what}");
            self.step();
        }
    }

    fn status(&self) -> GnssSdrStatus {
        self.seen.status.get().unwrap()
    }

    fn alarmed(&self, edge: &str) -> bool {
        self.seen.alarms.borrow().iter().any(|alarm| alarm == edge)
    }
}

const SECOND: Duration = Duration::from_secs(5);

#[test]
fn test_what_the_radio_heard_is_fed_with_zeros_for_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("heard");
    let body = format!("exec cat \"$fifo\" > {}", out.display());
    let mut rig = Rig::scripted(dir.path(), &body);
    rig.run_until("running", SECOND, |rig| {
        rig.seen.status.get().is_some_and(|s| s.running == 1)
    });
    rig.skip.set(50);
    rig.run_until("fed", SECOND, |rig| rig.status().fed > 0.3);
    assert!(
        (rig.status().zeros - 0.05).abs() < 1e-9,
        "{:?}",
        rig.status()
    );
    assert_eq!(rig.status().restarts, 0);
    assert!(!rig.alarmed("+receiver.receiver_down"));
}

#[test]
fn test_one_that_exits_alarms_and_is_started_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::scripted(dir.path(), "exec 3<\"$fifo\"\nexit 3");
    rig.run_until("down", SECOND, |rig| rig.alarmed("+receiver.receiver_down"));
    rig.run_until("started again", SECOND, |rig| {
        rig.seen.status.get().is_some_and(|s| s.restarts >= 2)
    });
}

#[test]
fn test_a_missing_program_alarms() {
    let params = json!({"program": "/no/such/gnss-sdr"});
    let mut rig = Rig::build(None, params).unwrap();
    rig.run_until("down", SECOND, |rig| rig.alarmed("+receiver.receiver_down"));
}

#[test]
fn test_bad_params_fail_the_build() {
    let built = Rig::build(None, json!({"doppler_max_hz": 1e6}));
    let error = built.err().unwrap();
    assert!(error.contains("doppler_max_hz"), "{error}");
}

/// The error of a fix (m).
fn error(fix: &GnssFix) -> f64 {
    let place = Geodetic {
        latitude: fix.latitude.to_radians(),
        longitude: fix.longitude.to_radians(),
        altitude: fix.height,
    };
    (place.to_ecef() - site().to_ecef()).norm().into_buf()
}

/// GNSS-SDR fixes the signal it is fed, live.
#[test]
#[ignore = "needs GNSS-SDR, and takes two and a half minutes"]
fn test_gnss_sdr_fixes_what_it_hears() {
    let engine = EngineConfig {
        cn0: CN0,
        noise: Some(1),
        ..EngineConfig::default()
    };
    let broadcast = Broadcast::from_rinex(RINEX).unwrap();
    let start = Epoch::from_gpst_seconds(START);
    let radio = Radio::new(None, Rc::default());
    let engine = Engine::new(&engine, &broadcast, start, &radio.state).unwrap();
    let mut rig = Rig::build(Some(engine), json!({})).unwrap();
    let began = Instant::now();
    let fixed = |rig: &Rig| rig.seen.fixes.borrow().iter().any(|fix| fix.valid == 1);
    rig.run_until("fixed", FIRST_FIX, fixed);
    println!("first fix after {:.1} s", began.elapsed().as_secs_f64());
    rig.seen.fixes.borrow_mut().clear();
    let checked = Instant::now();
    rig.run_until("checked", CHECKED * 2, |_| checked.elapsed() > CHECKED);
    let fixes = rig.seen.fixes.borrow();
    let errors: Vec<f64> = fixes
        .iter()
        .filter(|fix| fix.valid == 1)
        .map(error)
        .collect();
    let within = errors.iter().filter(|error| **error < TOLERANCE).count();
    let worst = errors.iter().copied().fold(0.0, f64::max);
    println!(
        "{within} of {} fixes within {TOLERANCE} m, the worst {worst:.1} m",
        fixes.len()
    );
    assert!(within as f64 >= SHARE * (CHECKED.as_secs() * 10) as f64);
    let sky = rig.seen.sky.borrow();
    println!("C/N0: {sky:?}");
    assert!(sky.len() >= 4);
    for (prn, cn0) in sky.iter() {
        assert!(
            (cn0 - CN0).abs() < CN0_TOLERANCE,
            "PRN {prn} at {cn0} dB-Hz"
        );
    }
    let status = rig.status();
    assert_eq!(
        (status.restarts, status.dropped, status.bad_packets),
        (0, 0, 0)
    );
    assert_eq!(status.zeros, 0.0);
}
