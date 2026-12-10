//! Runs the pack in a coordinator, with a stand-in radio.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use metor_fsw_3::alarm::{ClearedMsg, RaisedMsg};
use metor_fsw_3::coordinator::{
    Adapter, ChannelConfig, Coordinator, CoordinatorConfig, InputConfig, RunState, SystemConfig,
};
use metor_fsw_3::metor_proto_wkt::{SequenceCommand, SequenceCommandKind};
use metor_fsw_3::serde_json::{Value, json};
use metor_fsw_3::{ChannelName, Input, Output, Timestamp, system};
use metor_gps_sim::Iq16;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::radio::{Monitor, RadioError, RadioEvent, Transmitter};
use metor_gps_sim::timebase::{HostTime, RadioTime};
use metor_gps_sim_contracts::{GpsSimStatus, GpsSky, GpsTruth, Quat, V3};

/// What the stand-in radio was told.
#[derive(Default)]
struct Air {
    gain: Option<f64>,
    signal: bool,
    event: Option<RadioEvent>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Air>>);

impl Fake {
    fn gain(&self) -> Option<f64> {
        self.0.lock().unwrap().gain
    }

    /// Whether the gain is up and there is something to hear.
    fn heard(&self) -> bool {
        let air = self.0.lock().unwrap();
        air.gain.is_some_and(|gain| gain > 0.0) && air.signal
    }
}

impl Transmitter for Fake {
    fn start(&mut self) -> Result<RadioTime, RadioError> {
        Ok(RadioTime(HostTime::now().steady))
    }

    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError> {
        self.0.lock().unwrap().signal = iq.iter().any(|s| *s != Iq16::default());
        thread::sleep(Duration::from_millis(1));
        Ok(())
    }

    fn set_gain(&mut self, db: f64) -> Result<(), RadioError> {
        self.0.lock().unwrap().gain = Some(db);
        Ok(())
    }
}

impl Monitor for Fake {
    fn now(&mut self) -> Result<RadioTime, RadioError> {
        Ok(RadioTime(HostTime::now().steady))
    }

    fn event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError> {
        thread::sleep(timeout.min(Duration::from_millis(10)));
        Ok(self.0.lock().unwrap().event.take())
    }
}

/// What the test scripts, and what it sees.
#[derive(Clone)]
struct Script {
    command: Rc<Cell<Option<Command>>>,
    vehicle: Rc<Cell<bool>>,
    alarms: Rc<RefCell<Vec<String>>>,
    status: Rc<Cell<Option<GpsSimStatus>>>,
    /// Each satellite's PRN, elevation, and C/N0.
    sky: Rc<RefCell<Vec<(u8, f64, f64)>>>,
}

#[derive(Clone, Copy)]
enum Command {
    Start,
    Stop,
    Abort,
    Reset,
}

#[system]
fn operator(#[state] s: &mut Script, commands: &mut Output<SequenceCommand>) {
    use Command::*;
    let Some(command) = s.command.take() else {
        return;
    };
    let _ = commands.write(&SequenceCommand {
        channel: "gps".into(),
        command: match command {
            Start => SequenceCommandKind::Start,
            Stop => SequenceCommandKind::Stop,
            Abort => SequenceCommandKind::Abort,
            Reset => SequenceCommandKind::Reset,
        },
    });
}

#[system]
fn vehicle(#[state] s: &mut Script, now: Timestamp, truth: &mut Output<GpsTruth>) {
    if !s.vehicle.get() {
        return;
    }
    let site = Geodetic {
        latitude: 0.6,
        longitude: 2.4,
        altitude: 100.0,
    };
    let _ = truth.write(&GpsTruth {
        timestamp: now,
        pos_ecef: site.to_ecef(),
        vel_ecef: V3::zeros(),
        q_ecef_b: Quat::identity(),
        omega_b: V3::zeros(),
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

struct Rig {
    coordinator: Coordinator,
    radio: Fake,
    script: Script,
    /// When the RF may be armed.
    ready: Instant,
}

fn config(start: RunState, params: Value) -> CoordinatorConfig {
    let channel = ChannelConfig {
        name: ChannelName::try_from("gps".to_string()).unwrap(),
        start,
    };
    CoordinatorConfig {
        systems: vec![
            SystemConfig::new("operator", "operator"),
            SystemConfig::new("vehicle", "vehicle"),
            SystemConfig {
                inputs: vec![InputConfig::new("commands", "operator", "commands")],
                adapter: Some(Adapter::Channel(channel)),
                ..SystemConfig::new("arm", "gps_arm")
            },
            SystemConfig {
                params,
                inputs: vec![
                    InputConfig::new("truth", "vehicle", "truth"),
                    InputConfig::new("rf_enable", "arm", "rf_enable"),
                ],
                ..SystemConfig::new("gps", "gps_sim")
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

fn params() -> Value {
    json!({"start": "2026-12-10T12:00:00 GPST", "attenuation_db": 30.0})
}

impl Rig {
    fn new(start: RunState) -> Self {
        let radio = Fake::default();
        let opened = radio.clone();
        let open = move |_: &_| Ok((opened.clone(), opened.clone()));
        Self::build(radio, start, params(), open).unwrap()
    }

    fn build(
        radio: Fake,
        start: RunState,
        params: Value,
        open: impl Fn(&metor_gps_sim_pack::GpsSimParams) -> Result<(Fake, Fake), String>
        + Clone
        + Send
        + 'static,
    ) -> Result<Self, String> {
        let script = Script {
            command: Rc::default(),
            vehicle: Rc::new(Cell::new(true)),
            alarms: Rc::default(),
            status: Rc::default(),
            sky: Rc::default(),
        };
        let mut table = metor_gps_sim_pack::pack_with(open);
        let s = script.clone();
        table
            .register("operator", operator(), move || s.clone())
            .unwrap();
        let s = script.clone();
        table
            .register("vehicle", vehicle(), move || s.clone())
            .unwrap();
        let s = script.clone();
        table
            .register("watcher", watcher(), move || s.clone())
            .unwrap();
        let coordinator = config(start, params)
            .build(&table)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            coordinator,
            radio,
            script,
            ready: Instant::now() + Duration::from_millis(1_100),
        })
    }

    /// A rig with its RF on.
    fn armed() -> Self {
        let mut rig = Self::new(RunState::Stopped);
        let ready = rig.ready;
        rig.run_until("ready", |_| Instant::now() > ready);
        assert!(!rig.radio.heard());
        rig.arm();
        rig
    }

    fn arm(&mut self) {
        self.command(Command::Start);
        self.run_until("armed", |rig| rig.radio.heard());
    }

    fn command(&mut self, command: Command) {
        self.script.command.set(Some(command));
    }

    fn step(&mut self) {
        self.coordinator.step(Timestamp::now());
        thread::sleep(Duration::from_millis(2));
    }

    fn run_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "never {what}");
            self.step();
        }
    }

    fn run(&mut self, time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            self.step();
        }
    }

    fn muted(&self) -> bool {
        self.radio.gain() == Some(0.0)
    }

    fn assert_stays_muted(&mut self) {
        self.run_until("muted", Self::muted);
        self.run(Duration::from_millis(300));
        assert!(self.muted());
    }

    fn alarmed(&self, edge: &str) -> bool {
        self.script
            .alarms
            .borrow()
            .iter()
            .any(|alarm| alarm == edge)
    }
}

#[test]
fn test_stop_and_abort_mute_and_reset_rearms() {
    use Command::{Abort, Reset, Stop};
    for end in [Stop, Abort] {
        let mut rig = Rig::armed();
        rig.command(end);
        rig.assert_stays_muted();
        rig.command(Reset);
        rig.assert_stays_muted();
        rig.arm();
    }
}

#[test]
fn test_status_tells_of_the_rf_and_the_sky() {
    let mut rig = Rig::armed();
    let on = |rig: &Rig| rig.script.status.get().is_some_and(|s| s.rf_on == 1);
    rig.run_until("on", on);
    let status = rig.script.status.get().unwrap();
    assert!((status.gain - 36.05).abs() < 1e-9);
    assert_eq!((status.muted, status.underruns), (0, 0));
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
fn test_a_fault_alarms_until_armed_again() {
    let mut rig = Rig::armed();
    rig.radio.0.lock().unwrap().event = Some(RadioEvent::Underrun);
    rig.run_until("faulted", |rig| rig.alarmed("+gps.rf_fault"));
    rig.assert_stays_muted();
    let underruns = rig.script.status.get().unwrap().underruns;
    assert_eq!(underruns, 1);

    rig.command(Command::Stop);
    rig.run(Duration::from_millis(50));
    rig.command(Command::Reset);
    rig.run(Duration::from_millis(50));
    rig.arm();
    rig.run_until("cleared", |rig| rig.alarmed("-gps.rf_fault"));
}

#[test]
fn test_a_lost_vehicle_mutes_and_alarms() {
    let mut rig = Rig::armed();
    rig.script.vehicle.set(false);
    rig.run_until("alarmed", |rig| rig.alarmed("+gps.no_truth"));
    rig.assert_stays_muted();
    rig.script.vehicle.set(true);
    rig.run_until("heard", |rig| rig.radio.heard());
}

#[test]
fn test_a_channel_that_starts_by_itself_does_not_arm() {
    let mut rig = Rig::new(RunState::Running);
    rig.run(Duration::from_millis(2_500));
    assert!(rig.muted());
    rig.command(Command::Stop);
    rig.run(Duration::from_millis(50));
    rig.command(Command::Reset);
    rig.run(Duration::from_millis(50));
    rig.arm();
}

#[test]
fn test_dropping_the_target_mutes() {
    let Rig {
        coordinator, radio, ..
    } = Rig::armed();
    drop(coordinator);
    assert_eq!(radio.gain(), Some(0.0));
}

#[test]
fn test_a_stalled_target_mutes_by_itself() {
    let rig = Rig::armed();
    thread::sleep(Duration::from_millis(400));
    assert!(rig.muted());
}

#[test]
fn test_a_missing_radio_alarms() {
    let open = |_: &_| Err("no such radio".to_string());
    let mut rig = Rig::build(Fake::default(), RunState::Stopped, params(), open).unwrap();
    rig.run_until("lost", |rig| rig.alarmed("+gps.radio_lost"));
}

#[test]
fn test_bad_params_fail_the_build() {
    let open = |_: &_| Err(String::new());
    let mut unsafe_power = params();
    unsafe_power["attenuation_db"] = 10.0.into();
    let built = Rig::build(Fake::default(), RunState::Stopped, unsafe_power, open);
    let error = built.err().unwrap();
    assert!(error.contains("attenuation"), "{error}");
}
