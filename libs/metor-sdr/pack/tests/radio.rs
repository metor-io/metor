//! Runs the pack in a coordinator, with a stand-in radio, fed blocks by a
//! system as a signal's maker would.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use metor_fsw_3::alarm::{ClearedMsg, RaisedMsg};
use metor_fsw_3::coordinator::{
    Adapter, ChannelConfig, Coordinator, CoordinatorConfig, InputConfig, RunState, SystemConfig,
};
use metor_fsw_3::metor_proto_wkt::{SequenceCommand, SequenceCommandKind};
use metor_fsw_3::serde_json::{Value, json};
use metor_fsw_3::{ChannelName, FrameBytes, Input, Output, Timestamp, system};
use metor_sdr::ahead::{BlockScheduler, Mark};
use metor_sdr::fake::{FakeRadio, ScriptedReceiver as Hearing};
use metor_sdr::radio::{RadioError, RadioEvent};
use metor_sdr::sender::RunId;
use metor_sdr::timebase::{HostTime, WallTime};
use metor_sdr::{BLOCK_SAMPLES, Iq16};
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock, RadioState};
use metor_sdr_pack::{OpenedRadio, RadioParams};
use zerocopy::IntoBytes;

/// The signal's level (dBFS), and samples at it.
const SIGNAL: f64 = -20.0;
const SAMPLE: Iq16 = Iq16::new(2_317, 2_317);
/// Samples 5 dB louder.
const LOUD: Iq16 = Iq16::new(4_120, 4_120);
/// How far ahead the maker is (ns).
const LEAD_MS: u64 = 80;
const LEAD: i64 = (LEAD_MS as i64) * 1_000_000;

/// What the test scripts, and what it sees.
#[derive(Clone)]
struct Script {
    command: Rc<Cell<Option<Command>>>,
    /// Whether the maker makes blocks, marks them valid, and makes them too
    /// loud.
    feed: Rc<Cell<bool>>,
    valid: Rc<Cell<bool>>,
    loud: Rc<Cell<bool>>,
    alarms: Rc<RefCell<Vec<String>>>,
    state: Rc<Cell<Option<RadioState>>>,
    /// The first sample of each block the radio heard.
    received: Rc<RefCell<Vec<u64>>>,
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
        channel: "rf".into(),
        command: match command {
            Start => SequenceCommandKind::Start,
            Stop => SequenceCommandKind::Stop,
            Abort => SequenceCommandKind::Abort,
            Reset => SequenceCommandKind::Reset,
        },
    });
}

struct Maker {
    script: Script,
    scheduler: BlockScheduler,
}

#[system]
fn maker(
    #[state] s: &mut Maker,
    now: Timestamp,
    state: &mut Input<RadioState>,
    blocks: &mut Output<IqBlock>,
) {
    let Ok(Some(state)) = state.latest() else {
        return;
    };
    if !s.script.feed.get() {
        return;
    }
    let Some(run) = RunId::new(state.run) else {
        return;
    };
    let mark = Mark {
        run,
        sample: state.mark,
        leaves_at: WallTime::from_nanos(state.leaves.0 * 1_000),
    };
    let sample = if s.script.loud.get() { LOUD } else { SAMPLE };
    let mut samples = FrameBytes([0; BLOCK_BYTES]);
    samples
        .0
        .copy_from_slice(vec![sample; BLOCK_SAMPLES].as_bytes());
    while let Some(next) = s.scheduler.next_block(mark, HostTime::now().wall) {
        let _ = blocks.write(&IqBlock {
            timestamp: now,
            run: next.run.get(),
            first: next.first_sample,
            valid: s.script.valid.get().into(),
            samples,
        });
    }
}

#[system]
fn watcher(
    #[state] s: &mut Script,
    raised: &mut Input<RaisedMsg>,
    cleared: &mut Input<ClearedMsg>,
    state: &mut Input<RadioState>,
    received: &mut Input<IqBlock>,
) {
    let heard = received.drain().flatten().map(|block| block.first);
    s.received.borrow_mut().extend(heard);
    let mut alarms = s.alarms.borrow_mut();
    for alarm in raised.drain().flatten() {
        alarms.push(format!("+{}", alarm.def_id));
    }
    for alarm in cleared.drain().flatten() {
        alarms.push(format!("-{}", alarm.def_id));
    }
    if let Ok(Some(state)) = state.latest() {
        s.state.set(Some(*state));
    }
}

struct Rig {
    coordinator: Coordinator,
    radio: FakeRadio,
    script: Script,
    /// When the RF may be armed.
    ready: Instant,
}

fn config(start: RunState, params: Value) -> CoordinatorConfig {
    let channel = ChannelConfig {
        name: ChannelName::try_from("rf".to_string()).unwrap(),
        start,
    };
    CoordinatorConfig {
        systems: vec![
            SystemConfig::new("operator", "operator"),
            SystemConfig {
                inputs: vec![InputConfig::new("state", "radio", "state")],
                ..SystemConfig::new("maker", "maker")
            },
            SystemConfig {
                inputs: vec![InputConfig::new("commands", "operator", "commands")],
                adapter: Some(Adapter::Channel(channel)),
                ..SystemConfig::new("arm", "rf_arm")
            },
            SystemConfig {
                params,
                inputs: vec![
                    InputConfig::new("blocks", "maker", "blocks"),
                    InputConfig::new("rf_enable", "arm", "rf_enable"),
                ],
                ..SystemConfig::new("radio", "radio")
            },
            SystemConfig {
                inputs: vec![
                    InputConfig::new("raised", "radio", "alarm_raised"),
                    InputConfig::new("cleared", "radio", "alarm_cleared"),
                    InputConfig::new("state", "radio", "state"),
                    InputConfig::new("received", "radio", "received"),
                ],
                ..SystemConfig::new("watcher", "watcher")
            },
        ],
        ..Default::default()
    }
}

fn params() -> Value {
    json!({"frequency_hz": 1575.42e6, "attenuation_db": 30.0, "signal_dbfs": SIGNAL})
}

impl Rig {
    fn new(start: RunState) -> Self {
        let radio = FakeRadio::paced();
        let opened = radio.clone();
        let open = move |_: &_| {
            Ok(OpenedRadio {
                transmitter: opened.clone(),
                monitor: opened.clone(),
                receiver: None,
            })
        };
        Self::build(radio, start, params(), open).unwrap()
    }

    /// A rig whose radio hears what `hearing` says.
    fn hearing(hearing: Hearing) -> Self {
        let radio = FakeRadio::paced();
        let opened = radio.clone();
        let open = move |_: &_| {
            Ok(OpenedRadio {
                transmitter: opened.clone(),
                monitor: opened.clone(),
                receiver: Some(hearing.clone()),
            })
        };
        let mut params = params();
        params["receive"] = true.into();
        Self::build(radio, RunState::Stopped, params, open).unwrap()
    }

    fn build(
        radio: FakeRadio,
        start: RunState,
        params: Value,
        open: impl Fn(&RadioParams) -> Result<OpenedRadio<FakeRadio, FakeRadio, Hearing>, String>
        + Clone
        + Send
        + 'static,
    ) -> Result<Self, String> {
        let script = Script {
            command: Rc::default(),
            feed: Rc::new(Cell::new(true)),
            valid: Rc::new(Cell::new(true)),
            loud: Rc::default(),
            alarms: Rc::default(),
            state: Rc::default(),
            received: Rc::default(),
        };
        let mut table = metor_sdr_pack::pack_with(open);
        let s = script.clone();
        table
            .register("operator", operator(), move || s.clone())
            .unwrap();
        let s = script.clone();
        let make = move || Maker {
            script: s.clone(),
            scheduler: BlockScheduler::new(Duration::from_millis(LEAD_MS)),
        };
        table.register("maker", maker(), make).unwrap();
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
        assert!(!rig.heard());
        rig.arm();
        rig
    }

    fn arm(&mut self) {
        self.command(Command::Start);
        self.run_until("armed", Self::heard);
    }

    /// Stops `rf_arm`, and resets it to be started again.
    fn disarm(&mut self) {
        self.command(Command::Stop);
        self.run(Duration::from_millis(50));
        self.command(Command::Reset);
        self.run(Duration::from_millis(50));
    }

    fn command(&mut self, command: Command) {
        self.script.command.set(Some(command));
    }

    /// A 10 ms cycle.
    fn step(&mut self) {
        self.coordinator.step(Timestamp::now());
        thread::sleep(Duration::from_millis(10));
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

    /// Whether the gain is up and the maker's samples are sent.
    fn heard(&self) -> bool {
        self.radio.is_loud() && !self.radio.sends_zeros()
    }

    fn muted(&self) -> bool {
        self.radio.log().gain == Some(0.0)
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

    fn state(&self) -> RadioState {
        self.script.state.get().unwrap()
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
fn test_state_tells_of_the_stream_and_the_rf() {
    let mut rig = Rig::armed();
    rig.run_until("on", |rig| rig.state().rf_on == 1);
    let state = rig.state();
    assert!((state.gain - 34.75).abs() < 1e-9);
    assert_eq!((state.muted, state.underruns, state.starved), (0, 0, 0));
    assert_eq!(state.run, 1);
    assert_eq!(state.mark % BLOCK_SAMPLES as u64, 0);
    let lead = LEAD as f64 * 1e-6;
    assert!((0.0..lead).contains(&state.waiting), "{}", state.waiting);
    let leaves = state.leaves.0 - state.timestamp.0;
    assert!(
        (-10_000..LEAD / 1_000 + 10_000).contains(&leaves),
        "{leaves}"
    );
}

#[test]
fn test_a_fault_alarms_until_armed_again() {
    let mut rig = Rig::armed();
    rig.radio.log().event = Some(RadioEvent::Underrun);
    rig.run_until("faulted", |rig| rig.alarmed("+radio.rf_fault"));
    rig.assert_stays_muted();
    assert_eq!(rig.state().underruns, 1);
    assert_eq!(rig.state().muted, 5);

    rig.disarm();
    rig.arm();
    rig.run_until("cleared", |rig| rig.alarmed("-radio.rf_fault"));
    assert_eq!(rig.state().run, 2);
}

#[test]
fn test_not_being_fed_mutes_until_armed_again() {
    let mut rig = Rig::armed();
    rig.script.feed.set(false);
    rig.run_until("starved", |rig| rig.alarmed("+radio.rf_fault"));
    rig.assert_stays_muted();
    assert_eq!(rig.state().starved, 1);

    rig.script.feed.set(true);
    rig.assert_stays_muted();
    rig.disarm();
    rig.arm();
}

#[test]
fn test_a_loud_block_mutes_until_armed_again() {
    let mut rig = Rig::armed();
    rig.script.loud.set(true);
    rig.run_until("loud", |rig| rig.alarmed("+radio.rf_fault"));
    rig.assert_stays_muted();
    assert!(rig.radio.log().last.iter().all(|s| *s == Iq16::default()));

    rig.script.loud.set(false);
    rig.disarm();
    rig.arm();
}

#[test]
fn test_an_invalid_signal_mutes_and_alarms() {
    let mut rig = Rig::armed();
    rig.script.valid.set(false);
    rig.run_until("alarmed", |rig| rig.alarmed("+radio.no_signal"));
    rig.assert_stays_muted();
    assert_eq!(rig.state().muted, 2);
    rig.script.valid.set(true);
    rig.run_until("heard", Rig::heard);
    rig.run_until("cleared", |rig| rig.alarmed("-radio.no_signal"));
}

#[test]
fn test_a_channel_that_starts_by_itself_does_not_arm() {
    let mut rig = Rig::new(RunState::Running);
    rig.run(Duration::from_millis(2_500));
    assert!(rig.muted());
    rig.disarm();
    rig.arm();
}

#[test]
fn test_dropping_the_target_mutes() {
    let Rig {
        coordinator, radio, ..
    } = Rig::armed();
    drop(coordinator);
    assert_eq!(radio.log().gain, Some(0.0));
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
    let mut rig = Rig::build(FakeRadio::default(), RunState::Stopped, params(), open).unwrap();
    rig.run_until("lost", |rig| rig.alarmed("+radio.radio_lost"));
}

#[test]
fn test_bad_params_fail_the_build() {
    let open = |_: &_| Err(String::new());
    let mut unsafe_power = params();
    unsafe_power["attenuation_db"] = 10.0.into();
    let built = Rig::build(FakeRadio::default(), RunState::Stopped, unsafe_power, open);
    let error = built.err().unwrap();
    assert!(error.contains("attenuation"), "{error}");
}

#[test]
fn test_what_the_radio_hears_is_passed_on() {
    let mut rig = Rig::hearing(Hearing::from_blocks(30));
    rig.run_until("heard", |rig| rig.script.received.borrow().len() == 30);
    let block = BLOCK_SAMPLES as u64;
    let expected: Vec<_> = (0..30).map(|n| n * block).collect();
    assert_eq!(*rig.script.received.borrow(), expected);
    rig.run_until("counted", |rig| rig.state().received == 0.03);
    assert_eq!(rig.state().unheard, 0);
    assert!(!rig.radio.is_loud());
}

#[test]
fn test_a_radio_not_asked_to_hear_passes_nothing_on() {
    let mut rig = Rig::new(RunState::Stopped);
    rig.run(Duration::from_millis(300));
    assert!(rig.script.received.borrow().is_empty());
    assert_eq!(rig.state().received, 0.0);
}

#[test]
fn test_a_radio_that_stops_hearing_alarms() {
    let mut hearing = Hearing::from_blocks(3);
    hearing.reads.push_back(Err(RadioError::Driver(5)));
    let mut rig = Rig::hearing(hearing);
    rig.run_until("lost", |rig| rig.alarmed("+radio.receive_lost"));
    assert_eq!(rig.script.received.borrow().len(), 3);
    assert!(!rig.alarmed("+radio.radio_lost"));
}
