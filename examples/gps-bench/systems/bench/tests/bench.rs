//! Runs the site and the check in a coordinator, with a model receiver.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gps_bench_systems::GpsBench;
use metor_fsw_3::coordinator::{Clock, Coordinator, CoordinatorConfig};
use metor_fsw_3::{FrameMap, Input, Output, Timestamp, system};
use metor_gps_sim::V3;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim_contracts::{GpsSky, GpsTruth, Satellite};
use metor_sdr_contracts::RadioState;
use metor_gnss_contracts::{GnssFix, GnssSatellite, GnssSky};
use serde_json::{Value, json};

/// The cycle period (µs).
const DT: i64 = 10_000;

/// What the model sends and hears.
#[derive(Clone)]
struct Script {
    rf_on: Rc<Cell<bool>>,
    underruns: Rc<Cell<u64>>,
    /// The receiver has a fix.
    fixed: Rc<Cell<bool>>,
    /// East, north, and up, from the truth to the fix (m).
    off: Rc<Cell<[f64; 3]>>,
    bench: Rc<RefCell<Option<GpsBench>>>,
}

/// The simulator and the receiver. It fixes once a second.
#[system]
#[allow(clippy::too_many_arguments)]
fn model(
    #[state] s: &mut Script,
    now: Timestamp,
    truth: &mut Input<GpsTruth>,
    radio_state: &mut Output<RadioState>,
    sim_sky: &mut Output<GpsSky>,
    gnss_fix: &mut Output<GnssFix>,
    gnss_sky: &mut Output<GnssSky>,
) {
    let _ = radio_state.write(&state(s, now));
    let Some(truth) = truth.drain().flatten().last().copied() else {
        return;
    };
    if now.0 % 1_000_000 != 0 {
        return;
    }
    write_sky(now, sim_sky, gnss_sky);
    let _ = gnss_fix.write(&fix(s, &truth, now));
}

fn state(s: &Script, now: Timestamp) -> RadioState {
    RadioState {
        timestamp: now,
        run: 1,
        mark: 0,
        leaves: now,
        waiting: 16.0,
        rf_on: s.rf_on.get().into(),
        muted: 0,
        gain: 0.0,
        underruns: s.underruns.get(),
        starved: 0,
        sent: 0.0,
        received: 0.0,
        unheard: 0,
    }
}

fn fix(s: &Script, truth: &GpsTruth, now: Timestamp) -> GnssFix {
    let site = Geodetic::from_ecef(&truth.pos_ecef);
    let off = site.enu_to_ecef() * V3::from_buf(s.off.get());
    let place = Geodetic::from_ecef(&(truth.pos_ecef + off));
    GnssFix {
        timestamp: now,
        valid: s.fixed.get().into(),
        tow: 0.0,
        latitude: place.latitude.to_degrees(),
        longitude: place.longitude.to_degrees(),
        height: place.altitude,
        vel_ned: [0.0; 3],
        horizontal_error: 1.0,
        vertical_error: 1.0,
        speed_error: 0.1,
        pdop: 1.0,
        satellites: 8,
    }
}

/// Sends PRNs 3 and 7, and hears 3, 7, 30, and one of another's.
fn write_sky(now: Timestamp, sent: &mut Output<GpsSky>, heard: &mut Output<GnssSky>) {
    let fixed = GpsSky {
        timestamp: now,
        satellites: FrameMap::EMPTY,
    };
    let _ = sent.write_with(&fixed, |w| {
        w.map(
            |f| &f.satellites,
            2,
            |m| {
                for (prn, cn0) in [(3, 45.0), (7, 42.0)] {
                    let satellite = Satellite {
                        azimuth: 0.0,
                        elevation: 0.0,
                        cn0,
                        range: 2e7,
                    };
                    m.insert(prn, &satellite)?;
                }
                Ok(())
            },
        )
    });
    let fixed = GnssSky {
        timestamp: now,
        others: 1,
        gps: FrameMap::EMPTY,
    };
    let _ = heard.write_with(&fixed, |w| {
        w.map(
            |f| &f.gps,
            3,
            |m| {
                for (prn, cn0) in [(3, 44.0), (7, 40.0), (30, 35.0)] {
                    let satellite = GnssSatellite {
                        cn0,
                        azimuth: 0.0,
                        elevation: 0.0,
                        used: 1,
                    };
                    m.insert(prn, &satellite)?;
                }
                Ok(())
            },
        )
    });
}

#[system]
fn watcher(#[state] s: &mut Script, bench: &mut Input<GpsBench>) {
    if let Some(bench) = bench.drain().flatten().last() {
        *s.bench.borrow_mut() = Some(*bench);
    }
}

struct Rig {
    coordinator: Coordinator,
    script: Script,
    now: Timestamp,
}

fn site() -> Value {
    json!({"latitude_deg": 35.0, "longitude_deg": -106.0, "height": 1_600.0})
}

fn build(site: Value, limits: Value, script: &Script) -> Result<Coordinator, String> {
    let mut table = gps_bench_systems::pack();
    let s = script.clone();
    table.register("model", model(), move || s.clone()).unwrap();
    let s = script.clone();
    table
        .register("watcher", watcher(), move || s.clone())
        .unwrap();
    let from = |system: &str, port: &str, from: &str| json!({"port": port, "from": [{"system": system, "port": from}]});
    let systems = json!([
        {"id": "site", "ty": "site", "params": site},
        {"id": "model", "ty": "model", "inputs": [from("site", "truth", "truth")]},
        {"id": "check", "ty": "check", "params": limits, "inputs": [
            from("site", "truth", "truth"),
            from("model", "radio_state", "radio_state"),
            from("model", "sim_sky", "sim_sky"),
            from("model", "gnss_fix", "gnss_fix"),
            from("model", "gnss_sky", "gnss_sky"),
        ]},
        {"id": "watcher", "ty": "watcher", "inputs": [from("check", "bench", "bench")]},
    ]);
    let config = CoordinatorConfig {
        clock: Clock::Simulated {
            dt: Duration::from_micros(DT as u64),
            epoch: None,
        },
        systems: serde_json::from_value(systems).unwrap(),
        ..Default::default()
    };
    config.build(&table).map_err(|error| error.to_string())
}

fn script() -> Script {
    Script {
        rf_on: Rc::default(),
        underruns: Rc::default(),
        fixed: Rc::default(),
        off: Rc::default(),
        bench: Rc::default(),
    }
}

impl Rig {
    fn new() -> Self {
        let script = script();
        let limits = json!({"run_for": 60.0});
        Self {
            coordinator: build(site(), limits, &script).unwrap(),
            script,
            now: Timestamp(0),
        }
    }

    /// One whose receiver has had a fix for a while.
    fn fixed() -> Self {
        let mut rig = Self::new();
        rig.run(5.0);
        assert_eq!(rig.verdict(), (0, 0));
        rig.script.rf_on.set(true);
        rig.run(30.0);
        rig.script.fixed.set(true);
        rig.run(10.0);
        assert_eq!(rig.verdict(), (1, 0));
        rig
    }

    fn run(&mut self, seconds: f64) {
        for _ in 0..(seconds * 1e6) as i64 / DT {
            self.now = Timestamp(self.now.0 + DT);
            self.coordinator.step(self.now);
        }
    }

    fn bench(&self) -> GpsBench {
        self.script.bench.borrow().unwrap()
    }

    fn verdict(&self) -> (u64, u64) {
        (self.bench().verdict, self.bench().failure)
    }
}

#[test]
fn test_a_good_run_passes() {
    let mut rig = Rig::fixed();
    rig.script.off.set([1.0, -2.0, 3.0]);
    rig.run(60.0);
    assert_eq!(rig.verdict(), (2, 0));
    let bench = rig.bench();
    for (got, wanted) in bench.error_enu.into_iter().zip([1.0, -2.0, 3.0]) {
        assert!((got - wanted).abs() < 1e-3, "{:?}", bench.error_enu);
    }
    assert!((bench.error - 14f64.sqrt()).abs() < 1e-3);
    assert!((bench.worst - 14f64.sqrt()).abs() < 1e-3);
    assert_eq!((bench.fixes, bench.usual), (61, 61));
}

#[test]
fn test_a_run_20_m_off_fails() {
    let mut rig = Rig::fixed();
    rig.script.off.set([0.0, 20.0, 0.0]);
    rig.run(2.0);
    assert_eq!(rig.verdict(), (3, 3));
}

#[test]
fn test_a_gap_fails() {
    let mut rig = Rig::fixed();
    rig.script.fixed.set(false);
    rig.run(3.0);
    assert_eq!(rig.verdict(), (3, 2));
}

#[test]
fn test_an_underrun_fails() {
    let mut rig = Rig::fixed();
    rig.script.underruns.set(1);
    rig.script.rf_on.set(false);
    rig.run(1.0);
    assert_eq!(rig.verdict(), (3, 5));
}

#[test]
fn test_a_receiver_that_never_fixes_fails() {
    let mut rig = Rig::new();
    rig.run(5.0);
    rig.script.rf_on.set(true);
    rig.run(121.0);
    assert_eq!(rig.verdict(), (3, 1));
}

#[test]
fn test_the_sky_is_compared() {
    let bench = Rig::fixed().bench();
    assert!((bench.cn0_error + 1.5).abs() < 1e-9);
    assert_eq!(bench.strangers, 2);
}

#[test]
fn test_bad_params_fail_the_build() {
    let nowhere = json!({"latitude_deg": 95.0, "longitude_deg": 0.0, "height": 0.0});
    let error = build(nowhere, json!({}), &script()).err().unwrap();
    assert!(error.contains("no such site"), "{error}");
    let error = build(site(), json!({"max_gap": -1.0}), &script())
        .err()
        .unwrap();
    assert!(error.contains("max_gap"), "{error}");
}
