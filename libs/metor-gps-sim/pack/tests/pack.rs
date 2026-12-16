//! Runs the pack in a coordinator on a simulated clock, with a stand-in radio
//! that says which run it is on.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use metor_fsw_3::alarm::{ClearedMsg, RaisedMsg};
use metor_fsw_3::coordinator::{Coordinator, CoordinatorConfig, InputConfig, SystemConfig};
use metor_fsw_3::serde_json::{Value, from_value, json};
use metor_fsw_3::{Input, Output, Timestamp, system};
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{Faults, Iq16, VehicleState};
use metor_gps_sim_contracts::{GpsSimStatus, GpsSky, GpsTruth, Quat, V3};
use metor_gps_sim_pack::GpsSimParams;
use metor_sdr::BLOCK_SAMPLES;
use metor_sdr_contracts::{IqBlock, RadioState};
use zerocopy::IntoBytes;

const MS: i64 = 1_000;
/// How far ahead (ms) `gps_sim` keeps.
const LEAD: u64 = 80;
/// When the test begins (µs).
const EPOCH: i64 = 1_800_000_000_000_000;
const BLOCK: u64 = BLOCK_SAMPLES as u64;

const SITE: Geodetic = Geodetic {
    latitude: 0.6,
    longitude: 2.4,
    altitude: 100.0,
};

/// A block the radio was given.
struct Got {
    run: u64,
    first: u64,
    valid: bool,
    samples: Vec<u8>,
}

/// What the test scripts, and what it sees.
#[derive(Clone, Default)]
struct Script {
    vehicle: Rc<Cell<bool>>,
    radio_alive: Rc<Cell<bool>>,
    /// The radio's run, and when its first sample leaves (µs).
    run: Rc<Cell<(u64, i64)>>,
    blocks: Rc<RefCell<Vec<Got>>>,
    alarms: Rc<RefCell<Vec<String>>>,
    status: Rc<Cell<Option<GpsSimStatus>>>,
    /// Each satellite's PRN, elevation, and C/N0.
    sky: Rc<RefCell<Vec<(u8, f64, f64)>>>,
}

#[system]
fn vehicle(#[state] s: &mut Script, now: Timestamp, truth: &mut Output<GpsTruth>) {
    if !s.vehicle.get() {
        return;
    }
    let _ = truth.write(&GpsTruth {
        timestamp: now,
        pos_ecef: SITE.to_ecef(),
        vel_ecef: V3::zeros(),
        q_ecef_b: Quat::identity(),
        omega_b: V3::zeros(),
    });
}

#[system]
fn radio(
    #[state] s: &mut Script,
    now: Timestamp,
    blocks: &mut Input<IqBlock>,
    state: &mut Output<RadioState>,
) {
    s.blocks
        .borrow_mut()
        .extend(blocks.drain().flatten().map(|block| Got {
            run: block.run,
            first: block.first,
            valid: block.valid == 1,
            samples: block.samples.0.to_vec(),
        }));
    let (run, leaves) = s.run.get();
    if !s.radio_alive.get() {
        return;
    }
    let _ = state.write(&RadioState {
        timestamp: now,
        run,
        mark: 0,
        leaves: Timestamp(leaves),
        waiting: 0.0,
        rf_on: 0,
        muted: 1,
        gain: 0.0,
        underruns: 0,
        starved: 0,
        sent: 0.0,
        received: 0.0,
        unheard: 0,
    });
}

#[system]
fn watcher(
    #[state] s: &mut Script,
    raised: &mut Input<RaisedMsg>,
    cleared: &mut Input<ClearedMsg>,
    status: &mut Input<GpsSimStatus>,
    sky: &mut Input<GpsSky>,
) {
    let mut alarms = s.alarms.borrow_mut();
    for alarm in raised.drain().flatten() {
        alarms.push(format!("+{}", alarm.def_id));
    }
    for alarm in cleared.drain().flatten() {
        alarms.push(format!("-{}", alarm.def_id));
    }
    if let Ok(Some(status)) = status.latest() {
        s.status.set(Some(*status));
    }
    if let Ok(Some(sky)) = sky.latest() {
        let satellites = sky.map(|s| &s.satellites);
        let seen = satellites.iter().map(|(prn, s)| (prn, s.elevation, s.cn0));
        *s.sky.borrow_mut() = seen.collect();
    }
}

fn params() -> Value {
    json!({"start": "2026-12-10T12:00:00 GPST", "seed": 3})
}

fn config(params: Value) -> CoordinatorConfig {
    CoordinatorConfig {
        systems: vec![
            SystemConfig::new("vehicle", "vehicle"),
            SystemConfig {
                params,
                inputs: vec![
                    InputConfig::new("truth", "vehicle", "truth"),
                    InputConfig::new("radio_state", "radio", "state"),
                ],
                ..SystemConfig::new("gps", "gps_sim")
            },
            SystemConfig {
                inputs: vec![InputConfig::new("blocks", "gps", "blocks")],
                ..SystemConfig::new("radio", "radio")
            },
            SystemConfig {
                inputs: vec![
                    InputConfig::new("raised", "gps", "alarm_raised"),
                    InputConfig::new("cleared", "gps", "alarm_cleared"),
                    InputConfig::new("status", "gps", "sim_status"),
                    InputConfig::new("sky", "gps", "sky"),
                ],
                ..SystemConfig::new("watcher", "watcher")
            },
        ],
        ..Default::default()
    }
}

struct Rig {
    coordinator: Coordinator,
    script: Script,
    /// The time (µs).
    t: i64,
}

impl Rig {
    fn new() -> Self {
        Self::build(params()).unwrap()
    }

    fn build(params: Value) -> Result<Self, String> {
        let script = Script::default();
        script.vehicle.set(true);
        script.radio_alive.set(true);
        script.run.set((1, EPOCH + 100 * MS));
        let mut table = metor_gps_sim_pack::pack();
        let s = script.clone();
        table
            .register("vehicle", vehicle(), move || s.clone())
            .unwrap();
        let s = script.clone();
        table.register("radio", radio(), move || s.clone()).unwrap();
        let s = script.clone();
        table
            .register("watcher", watcher(), move || s.clone())
            .unwrap();
        let coordinator = config(params)
            .build(&table)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            coordinator,
            script,
            t: EPOCH,
        })
    }

    /// Runs one cycle `ms` after the last.
    fn step(&mut self, ms: i64) {
        self.t += ms * MS;
        self.coordinator.step(Timestamp(self.t));
    }

    /// Runs 10 ms cycles for `ms`.
    fn run(&mut self, ms: i64) {
        for _ in 0..ms / 10 {
            self.step(10);
        }
    }

    /// When the last block given to the radio leaves, ahead of now (ms).
    fn ahead(&self) -> f64 {
        let blocks = self.script.blocks.borrow();
        let Some(last) = blocks.last() else {
            return f64::NAN;
        };
        let (_, leaves) = self.script.run.get();
        let leaves = leaves + (last.first / BLOCK) as i64 * MS;
        (leaves - self.t) as f64 / MS as f64
    }

    fn alarmed(&self, edge: &str) -> bool {
        self.script
            .alarms
            .borrow()
            .iter()
            .any(|alarm| alarm == edge)
    }

    /// Asserts that each run's blocks start at its first sample, with none
    /// missing or repeated.
    fn assert_in_step(&self) {
        let blocks = self.script.blocks.borrow();
        let mut last: Option<(u64, u64)> = None;
        for block in blocks.iter() {
            let expected = match last {
                Some((run, first)) if run == block.run => first + BLOCK,
                _ => 0,
            };
            assert_eq!(block.first, expected, "run {}", block.run);
            last = Some((block.run, block.first));
        }
    }
}

#[test]
fn test_the_samples_are_the_engines() {
    let mut rig = Rig::new();
    rig.run(300);
    let site = VehicleState {
        pos_ecef: SITE.to_ecef(),
        body_to_ecef: Quat::identity(),
    };
    let params: GpsSimParams = from_value(params()).unwrap();
    let mut engine = params.engine(&site).unwrap();
    let mut iq = vec![Iq16::default(); BLOCK_SAMPLES];
    let blocks = rig.script.blocks.borrow();
    assert!(blocks.len() > 200, "{}", blocks.len());
    for block in blocks.iter() {
        engine.step(&site, &Faults::default(), &mut iq).unwrap();
        assert!(block.valid);
        assert!(
            block.samples == iq.as_bytes(),
            "block {}",
            block.first / BLOCK
        );
    }
}

#[test]
fn test_it_stays_ahead_through_a_late_cycle_and_a_new_run() {
    let mut rig = Rig::new();
    rig.run(200);
    for late in [0, 20, 0] {
        rig.step(10 + late);
        let ahead = rig.ahead();
        assert!((LEAD as f64 - 1.0..LEAD as f64).contains(&ahead), "{ahead}");
    }
    let next = rig.t + 100 * MS;
    rig.script.run.set((2, next));
    rig.run(200);
    assert!((LEAD as f64 - 1.0..LEAD as f64).contains(&rig.ahead()));
    rig.assert_in_step();
    let blocks = rig.script.blocks.borrow();
    let count = |run| blocks.iter().filter(|b| b.run == run).count() as u64;
    assert_eq!(count(1), 160 + LEAD);
    assert_eq!(count(2), 100 + LEAD);
}

#[test]
fn test_a_stale_vehicle_makes_blocks_that_are_not_valid() {
    let mut rig = Rig::new();
    rig.run(200);
    rig.script.vehicle.set(false);
    rig.run(200);
    assert!(rig.alarmed("+gps.no_truth"));
    assert!(!rig.script.blocks.borrow().last().unwrap().valid);
    assert!(rig.script.status.get().unwrap().stale > 0.0);

    rig.script.vehicle.set(true);
    rig.run(200);
    assert!(rig.alarmed("-gps.no_truth"));
    assert!(rig.script.blocks.borrow().last().unwrap().valid);
    rig.assert_in_step();
}

#[test]
fn test_status_tells_of_the_signal_and_the_sky() {
    let mut rig = Rig::new();
    rig.run(300);
    let status = rig.script.status.get().unwrap();
    assert!(status.made > 0.1, "{}", status.made);
    assert_eq!(status.stale, 0.0);
    let sky = rig.script.sky.borrow();
    assert!(sky.len() >= 4);
    assert_eq!(sky.len() as u64, status.satellites);
    for (prn, elevation, cn0) in sky.iter() {
        assert!((1..=24).contains(prn));
        assert!((4.0..90.0).contains(elevation));
        assert_eq!(*cn0, 45.0);
    }
}

#[test]
fn test_with_no_run_nothing_is_made_or_missed() {
    let mut rig = Rig::new();
    rig.script.run.set((0, 0));
    rig.script.vehicle.set(false);
    rig.run(300);
    assert!(rig.script.blocks.borrow().is_empty());
    assert!(rig.script.alarms.borrow().is_empty());
}

#[test]
fn test_bad_params_fail_the_build() {
    let error = Rig::build(json!({"start": "noon"})).err().unwrap();
    assert!(error.contains("start"), "{error}");
}

#[test]
fn test_stopping_radio_state_stops_block_generation() {
    let mut rig = Rig::new();
    rig.run(200);
    rig.script.radio_alive.set(false);
    rig.script.vehicle.set(false);
    // One more cycle drains the last RadioState written before the radio stopped.
    rig.step(10);
    let stopped = rig.script.blocks.borrow().len();
    assert!(stopped > 100);
    rig.run(200);
    assert_eq!(rig.script.blocks.borrow().len(), stopped);
    assert!(!rig.alarmed("+gps.no_truth"));
}
