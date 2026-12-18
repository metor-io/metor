//! Runs the driver against a model receiver, on a pseudo-terminal.
#![cfg(unix)]

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use metor_fsw_3::builtins::register_builtins;
use metor_fsw_3::coordinator::{Coordinator, CoordinatorConfig};
use metor_fsw_3::metor_proto_wkt::LogEvent;
use metor_fsw_3::{Input, Timestamp, system};
use metor_ublox::ubx::{Deframer, Message, MessageId};
use metor_ublox::{GnssFix, GnssSky};
use serde_json::{Value, json};
use tempfile::TempDir;

/// How often the model writes a fix.
const PERIOD: Duration = Duration::from_millis(50);

/// The fixes before the receiver starts over, and those after, by their
/// times of week (ms).
const STALE: u32 = 1_000;
const FRESH: u32 = 2_000;

/// A receiver, as it appears to the computer it is plugged into.
struct Receiver {
    line: File,
    deframer: Deframer,
    mood: Mood,
    /// The messages it was sent.
    heard: Vec<(MessageId, Vec<u8>)>,
    next_fix: Instant,
}

/// How a receiver answers.
#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Agrees,
    Refuses,
    Silent,
}

impl Receiver {
    /// Plugs one in, at `path`.
    fn plug_in(path: &Path, mood: Mood) -> Self {
        let (line, port) = pty();
        let _ = std::fs::remove_file(path);
        symlink(port, path).unwrap();
        Self {
            line,
            deframer: Deframer::default(),
            mood,
            heard: Vec::new(),
            next_fix: Instant::now(),
        }
    }

    fn run(&mut self) {
        self.listen();
        if Instant::now() >= self.next_fix {
            self.next_fix = Instant::now() + PERIOD;
            let restarted = self
                .heard
                .iter()
                .any(|(id, _)| *id == MessageId::CFG_RST);
            let tow = if restarted { FRESH } else { STALE };
            self.say(MessageId::NAV_PVT, &pvt(tow));
            self.say(MessageId::NAV_SAT, &sat());
        }
    }

    fn listen(&mut self) {
        let mut bytes = [0; 256];
        while let Ok(len @ 1..) = self.line.read(&mut bytes) {
            let _ = self.deframer.push(&bytes[..len]);
        }
        let mut asked = Vec::new();
        while let Some(message) = self.deframer.next_message() {
            asked.push((message.id, message.payload.to_vec()));
        }
        for (id, payload) in asked {
            if id == MessageId::CFG_VALSET {
                self.answer(id);
            }
            self.heard.push((id, payload));
        }
    }

    fn answer(&mut self, id: MessageId) {
        let answer = match self.mood {
            Mood::Agrees => MessageId::ACK_ACK,
            Mood::Refuses => MessageId::ACK_NAK,
            Mood::Silent => return,
        };
        self.say(answer, &[id.class, id.id]);
    }

    fn say(&mut self, id: MessageId, payload: &[u8]) {
        let encoded = Message::new(id, payload).encode().unwrap();
        let _ = self.line.write_all(&encoded);
    }

    fn ids(&self) -> Vec<MessageId> {
        self.heard.iter().map(|(id, _)| *id).collect()
    }
}

/// A pseudo-terminal: the end that does not block, and the other's path.
fn pty() -> (File, PathBuf) {
    let null = std::ptr::null_mut();
    let (mut ours, mut theirs) = (0, 0);
    let mut name = [0 as libc::c_char; 128];
    // SAFETY: the descriptors and the name have room for what is written.
    let opened = unsafe {
        let name = name.as_mut_ptr();
        libc::openpty(&mut ours, &mut theirs, name, null as _, null as _)
    };
    assert_eq!(opened, 0);
    // SAFETY: `openpty` wrote a name that ends in NUL, and opened both. Ours
    // is not used elsewhere.
    unsafe {
        libc::close(theirs);
        let file = File::from_raw_fd(ours);
        libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        let name = std::ffi::CStr::from_ptr(name.as_ptr());
        (file, name.to_str().unwrap().into())
    }
}

fn pvt(tow: u32) -> Vec<u8> {
    let mut payload = vec![0; 92];
    payload[..4].copy_from_slice(&tow.to_le_bytes());
    (payload[20], payload[21], payload[23]) = (3, 1, 7);
    payload
}

/// Two GPS satellites, and one of Galileo's.
fn sat() -> Vec<u8> {
    let mut payload = vec![0, 0, 0, 0, 1, 3, 0, 0];
    payload.extend([0, 5, 44, 30, 90, 0, 0, 0, 0b1000, 0, 0, 0]);
    payload.extend([0, 19, 38, 10, 200, 0, 0, 0, 0, 0, 0, 0]);
    payload.extend([2, 5, 41, 20, 10, 0, 0, 0, 0, 0, 0, 0]);
    payload
}

#[derive(Clone, Default)]
struct Seen {
    /// The time of week of each fix.
    fixes: Rc<RefCell<Vec<f64>>>,
    /// Each GPS satellite's PRN, C/N0, and whether it is used.
    sky: Rc<RefCell<Vec<(u8, f64, u64)>>>,
    others: Rc<Cell<u64>>,
    faults: Rc<RefCell<Vec<String>>>,
}

#[system]
fn watcher(
    #[state] seen: &mut Seen,
    fix: &mut Input<GnssFix>,
    sky: &mut Input<GnssSky>,
    log: &mut Input<LogEvent>,
) {
    let fixes = fix.drain().flatten().map(|fix| fix.tow);
    seen.fixes.borrow_mut().extend(fixes);
    if let Some(sky) = sky.drain().flatten().last() {
        seen.others.set(sky.others);
        let satellites = sky.map(|sky| &sky.gps);
        let gps = satellites.iter().map(|(prn, s)| (prn, s.cn0, s.used));
        *seen.sky.borrow_mut() = gps.collect();
    }
    let faults = log.drain().flatten().map(|line| line.message.to_string());
    seen.faults.borrow_mut().extend(faults);
}

struct Rig {
    coordinator: Coordinator,
    seen: Seen,
    receiver: Option<Receiver>,
    port: PathBuf,
    start: Instant,
    _dir: TempDir,
}

impl Rig {
    fn new(params: Value, mood: Option<Mood>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("receiver");
        let receiver = mood.map(|mood| Receiver::plug_in(&port, mood));
        let seen = Seen::default();
        let coordinator = build(&port, params, &seen).unwrap();
        Self {
            coordinator,
            seen,
            receiver,
            port,
            start: Instant::now(),
            _dir: dir,
        }
    }

    fn simulated(mood: Mood) -> Self {
        Self::new(json!({"cold_start": true, "gps_only": true}), Some(mood))
    }

    fn step(&mut self) {
        if let Some(receiver) = &mut self.receiver {
            receiver.run();
        }
        let now = self.start.elapsed().as_micros() as i64;
        self.coordinator.step(Timestamp(now));
        let ended = self.coordinator.systems().any(|(_, end)| end.is_some());
        assert!(!ended);
        thread::sleep(Duration::from_millis(2));
    }

    fn run_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            let limit = Duration::from_secs(15);
            let faults = &self.seen.faults;
            assert!(start.elapsed() < limit, "never {what}: {faults:?}");
            self.step();
        }
    }

    fn run(&mut self, time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            self.step();
        }
    }

    fn fixes(&self) -> usize {
        self.seen.fixes.borrow().len()
    }

    fn faulted(&self, with: &str) -> bool {
        let faults = self.seen.faults.borrow();
        faults.iter().any(|fault| fault.contains(with))
    }
}

fn build(port: &Path, params: Value, seen: &Seen) -> Result<Coordinator, String> {
    let mut table = metor_ublox::pack();
    register_builtins(&mut table).unwrap();
    let seen = seen.clone();
    table
        .register("watcher", watcher(), move || seen.clone())
        .unwrap();
    let from =
        |port: &str, from: &str| json!({"port": port, "from": [{"system": "rx", "port": from}]});
    let systems = json!([
        {"id": "rx", "ty": "ublox", "params": params, "grants": {"uart": "serial"}},
        {"id": "io_submit", "ty": "fsw.io"},
        {"id": "io_complete", "ty": "fsw.io", "params": {"status": true}},
        {"id": "watcher", "ty": "watcher", "inputs": [
            from("fix", "gnss_fix"), from("sky", "gnss_sky"), from("log", "log"),
        ]},
    ]);
    let tty = json!({"tty": {"path": port, "baud": 115_200}});
    let resources = json!({"serial": {"real": tty}});
    let config = CoordinatorConfig {
        systems: serde_json::from_value(systems).unwrap(),
        resources: serde_json::from_value(resources).unwrap(),
        ..Default::default()
    };
    config.build(&table).map_err(|error| error.to_string())
}

#[test]
fn test_a_simulated_sky_is_set_up_then_fixed_in() {
    let mut rig = Rig::simulated(Mood::Agrees);
    rig.run_until("fixed", |rig| rig.fixes() >= 3);
    let receiver = rig.receiver.as_ref().unwrap();
    assert_eq!(
        receiver.ids(),
        [
            MessageId::CFG_VALSET,
            MessageId::CFG_VALSET,
            MessageId::CFG_RST
        ]
    );
    let fixes = rig.seen.fixes.borrow();
    assert!(fixes.iter().all(|tow| *tow == f64::from(FRESH) / 1_000.0));
    assert_eq!(*rig.seen.sky.borrow(), [(5, 44.0, 1), (19, 38.0, 0)]);
    assert_eq!(rig.seen.others.get(), 1);
    assert!(rig.seen.faults.borrow().is_empty(), "{:?}", rig.seen.faults);
}

#[test]
fn test_a_receiver_of_the_real_sky_is_not_restarted() {
    let mut rig = Rig::new(json!({}), Some(Mood::Agrees));
    rig.run_until("fixed", |rig| rig.fixes() >= 3);
    let receiver = rig.receiver.as_ref().unwrap();
    assert_eq!(
        receiver.ids(),
        [MessageId::CFG_VALSET, MessageId::CFG_VALSET]
    );
}

#[test]
fn test_it_comes_back_when_plugged_in_again() {
    let mut rig = Rig::simulated(Mood::Agrees);
    rig.run_until("fixed", |rig| rig.fixes() >= 3);
    rig.receiver = None;
    rig.run(Duration::from_millis(700));
    let before = rig.fixes();
    rig.run(Duration::from_millis(300));
    assert_eq!(rig.fixes(), before);

    rig.receiver = Some(Receiver::plug_in(&rig.port, Mood::Agrees));
    rig.run_until("fixed again", |rig| rig.fixes() >= before + 3);
    let receiver = rig.receiver.as_ref().unwrap();
    assert_eq!(
        receiver.ids(),
        [
            MessageId::CFG_VALSET,
            MessageId::CFG_VALSET,
            MessageId::CFG_RST
        ]
    );
}

#[test]
fn test_a_quiet_receiver_is_connected_again() {
    let mut rig = Rig::simulated(Mood::Agrees);
    rig.run_until("fixed", |rig| rig.fixes() >= 3);
    let mut receiver = rig.receiver.take();
    rig.run_until("quiet", |rig| rig.faulted("quiet"));
    let before = rig.fixes();
    receiver.as_mut().unwrap().heard.clear();
    rig.receiver = receiver;
    rig.run_until("fixed again", |rig| rig.fixes() > before + 3);
}

#[test]
fn test_one_plugged_in_late_is_found() {
    let mut rig = Rig::new(json!({}), None);
    rig.run(Duration::from_millis(700));
    assert!(!rig.seen.faults.borrow().is_empty());
    rig.receiver = Some(Receiver::plug_in(&rig.port, Mood::Agrees));
    rig.run_until("fixed", |rig| rig.fixes() > 0);
}

#[test]
fn test_unplugging_during_setup_is_survived() {
    let mut rig = Rig::simulated(Mood::Agrees);
    let half = |rig: &Rig| rig.receiver.as_ref().unwrap().heard.len() == 1;
    rig.run_until("half set up", half);
    rig.receiver = Some(Receiver::plug_in(&rig.port, Mood::Agrees));
    rig.run_until("fixed", |rig| rig.fixes() > 0);
}

#[test]
fn test_a_refusal_is_a_fault() {
    let mut rig = Rig::simulated(Mood::Refuses);
    rig.run_until("faulted", |rig| rig.faulted("refused"));
    rig.run(Duration::from_millis(300));
    assert_eq!(rig.fixes(), 0);
}

/// It is tried again, as it may have been slow to start.
#[test]
fn test_silence_is_a_fault_until_it_answers() {
    let mut rig = Rig::simulated(Mood::Silent);
    rig.run_until("faulted", |rig| rig.faulted("did not answer"));
    assert_eq!(rig.fixes(), 0);
    rig.receiver.as_mut().unwrap().mood = Mood::Agrees;
    rig.run_until("fixed", |rig| rig.fixes() > 0);
}

#[test]
fn test_bad_params_fail_the_build() {
    let port = Path::new("/nowhere");
    let built = build(port, json!({"period_ms": 5}), &Seen::default());
    let error = built.err().unwrap();
    assert!(error.contains("period_ms"), "{error}");
}
