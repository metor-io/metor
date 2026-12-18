//! Sends the signal from a B200's `TX/RX` port, through an attenuator, to its
//! `RX2` port, and decodes what comes back. Run with `just gps-loopback`.

#[path = "../../../metor-gps-sim/tests/receiver/mod.rs"]
#[allow(dead_code)]
mod receiver;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use metor_gps_sim::consts::L1_HZ;
use metor_gps_sim::{
    Broadcast, Engine, EngineConfig, Epoch, Iq16, Motion, SAMPLE_RATE_HZ, SIGNAL_DBFS,
    STEP_SAMPLES, Signal, Vec3, VehicleState,
};
use metor_sdr::ahead::BlockScheduler;
use metor_sdr::power::{Db, Dbfs, Dbm, PowerPlan};
use metor_sdr::radio::{self, Receiver as _};
use metor_sdr::rf_thread::{QueuedBlock, RfReport, RfThread};
use metor_sdr::sender::{RfState, SenderInput, Session};
use metor_sdr::timebase::HostTime;
use metor_sdr_uhd::{B200, B200Options, B200Receiver};
use receiver::{Scratch, Strengths, decode, observations, read_fixes, read_strengths, site};

const RINEX: &str = include_str!("../../../metor-gps-sim/tests/data/brdc0010.22n");
/// The start of a frame, half an hour into 2022.
const START: f64 = 2190.0 * 604_800.0 + 520_200.0;
const PLACE: [f64; 3] = [35.681298, 139.766247, 10.0];
/// The noise to send the receiver (dBm).
const LEVEL: f64 = -85.0;
/// The receiver's gain (dB), which puts that about 35 dB below full scale.
const RX_GAIN: f64 = 60.0;
const CN0: f64 = 45.0;

/// How long to record before arming, armed, and after.
const BEFORE: Duration = Duration::from_secs(3);
const ARMED: Duration = Duration::from_secs(90);
const AFTER: Duration = Duration::from_secs(3);
const SILENT: Duration = Duration::from_secs(20);

const MIN_FIXES: usize = 20;
/// The largest error allowed in a fix (m), and the share within it.
const TOLERANCE: f64 = 10.0;
const SHARE: f64 = 0.9;
/// The largest error allowed in C/N0 (dB).
const CN0_TOLERANCE: f64 = 3.0;
/// The least the signal must raise what is heard by (dB).
const MIN_RISE: f64 = 3.0;

/// Milliseconds of samples that may wait to be written.
const WAITING: usize = 2_000;
/// How far ahead (ns) of the radio blocks are made, as `gps_sim` makes them.
const LEAD: Duration = Duration::from_millis(80);

/// A simulator, and what it heard itself say. It makes blocks and hands them
/// to the radio as the `gps_sim` and `radio` systems do.
struct Rig {
    rf: RfThread,
    signal: Signal,
    scheduler: BlockScheduler,
    state: VehicleState,
    recording: Recording,
    report: Option<RfReport>,
    began: Instant,
}

impl Rig {
    fn new(power: PowerPlan, out: &Path) -> Self {
        let place = site(PLACE);
        let state = VehicleState {
            pos_ecef: place.to_ecef(),
            body_to_ecef: place.enu_to_ecef(),
        };
        let config = EngineConfig {
            nominal_cn0_db_hz: CN0,
            noise_seed: Some(1),
            ..EngineConfig::default()
        };
        let broadcast = Broadcast::from_rinex(RINEX).unwrap();
        let start = Epoch::from_gpst_seconds(START);
        let engine = Engine::new(config, broadcast, start, &state).unwrap();
        let (radio, monitor, receiver) =
            B200::open_loopback(&B200Options::new(L1_HZ), RX_GAIN).unwrap();
        let recording = Recording::start(receiver, out);
        let open = move || Ok::<_, String>((radio, monitor));
        let motion = still(state, HostTime::now());
        Self {
            rf: RfThread::spawn(power, open).unwrap(),
            signal: Signal::new(engine, motion),
            scheduler: BlockScheduler::new(LEAD),
            state,
            recording,
            report: None,
            began: Instant::now(),
        }
    }

    /// Runs for a while, armed or not, and returns the average power heard
    /// in all but its first second.
    fn run(&mut self, time: Duration, session: Option<Session>) -> f64 {
        let start = Instant::now();
        let mut settled = None;
        while start.elapsed() < time {
            self.step(session);
            if settled.is_none() && start.elapsed() > Duration::from_secs(1) {
                settled = Some(self.recording.heard());
            }
        }
        let from = settled.unwrap();
        mean_power(from, self.recording.heard())
    }

    /// A 10 ms cycle.
    fn step(&mut self, session: Option<Session>) {
        let now = HostTime::now();
        self.signal.update_motion(still(self.state, now));
        if let Some(session) = session {
            let _ = self.rf.send(SenderInput::Armed(session, now));
        }
        self.report = self.rf.report().unwrap().or(self.report);
        if let Some(mark) = self.report.and_then(|report| report.mark) {
            while let Some(next) = self.scheduler.next_block(mark, now.wall) {
                let block = self.signal.next_block(now.wall, &next);
                self.rf
                    .queue(QueuedBlock {
                        run: block.run,
                        first_sample: block.first_sample,
                        valid: block.valid,
                        samples: block.samples.to_vec(),
                    })
                    .unwrap();
            }
        }
        let radio = self.report.map(|report| report.radio);
        if session.is_some() && self.began.elapsed() > Duration::from_secs(10) {
            assert_eq!(
                radio.map(|radio| radio.rf),
                Some(RfState::Active),
                "the RF is not on"
            );
        }
        let ran_out = radio.map_or(0, |radio| radio.underruns + radio.starved);
        assert_eq!(ran_out, 0, "the radio ran out of signal");
        thread::sleep(Duration::from_millis(10));
    }

    /// Stops sending, and waits for what was heard to be written.
    fn finish(self) {
        drop(self.rf);
        self.recording.finish();
    }
}

/// A vehicle at `state`, standing still, as of `now`.
fn still(state: VehicleState, now: HostTime) -> Motion {
    Motion {
        time: now.wall,
        state,
        vel_ecef: Vec3::zeros(),
        rate_body: Vec3::zeros(),
    }
}

/// The sum of the samples' powers, and how many there are.
type Heard = (f64, u64);

fn mean_power(from: Heard, to: Heard) -> f64 {
    (to.0 - from.0) / (to.1 - from.1) as f64
}

/// Writes what a receiver hears to a file, until it is finished.
struct Recording {
    stop: Arc<AtomicBool>,
    heard: Arc<std::sync::Mutex<Heard>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl Recording {
    fn start(receiver: B200Receiver, out: &Path) -> Self {
        let out = BufWriter::new(File::create(out).unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let heard = Arc::default();
        let (filled, full) = sync_channel(WAITING);
        let stopped = stop.clone();
        let reader = thread::spawn(move || read(receiver, &filled, &stopped));
        let total = Arc::clone(&heard);
        let writer = thread::spawn(move || write(&full, out, &total));
        Self {
            stop,
            heard,
            reader,
            writer,
        }
    }

    fn heard(&self) -> Heard {
        *self.heard.lock().unwrap()
    }

    fn finish(self) {
        self.stop.store(true, Ordering::Relaxed);
        self.reader.join().expect("no samples should be lost");
        self.writer.join().unwrap();
    }
}

fn read(mut receiver: B200Receiver, filled: &SyncSender<Vec<Iq16>>, stop: &AtomicBool) {
    receiver.start().unwrap();
    while !stop.load(Ordering::Relaxed) {
        let mut iq = vec![Iq16::ZERO; STEP_SAMPLES];
        let heard = receiver.read(&mut iq).unwrap();
        let radio::RxRead::Samples { count, .. } = heard else {
            panic!("the radio should hear every sample, not {heard:?}");
        };
        iq.truncate(count);
        filled.try_send(iq).unwrap();
    }
}

fn write(full: &Receiver<Vec<Iq16>>, mut out: impl Write, heard: &std::sync::Mutex<Heard>) {
    for iq in full {
        Iq16::write_slice_ne(&iq, &mut out).unwrap();
        let power: f64 = iq.iter().map(power).sum();
        let mut heard = heard.lock().unwrap();
        heard.0 += power;
        heard.1 += iq.len() as u64;
    }
    out.flush().unwrap();
}

fn power(iq: &Iq16) -> f64 {
    f64::from(iq.i).powi(2) + f64::from(iq.q).powi(2)
}

fn db(ratio: f64) -> f64 {
    10.0 * ratio.log10()
}

/// Against a full-scale tone (dB).
fn level(power: f64) -> f64 {
    db(power / 32_768f64.powi(2))
}

fn scratch(name: &str) -> (Scratch, PathBuf) {
    let dir = Scratch::new(name);
    let file = dir.0.join("signal.bin");
    (dir, file)
}

/// The radio sends and hears at once. It sends only zeros, with no gain.
#[test]
#[ignore = "needs a B200"]
fn test_silent_loopback_keeps_up() {
    let (_dir, file) = scratch("silent");
    // It is never armed, so the gain stays at zero.
    let plan = PowerPlan::new(Db(30.0), Dbm(LEVEL), Dbfs(SIGNAL_DBFS)).unwrap();
    let mut rig = Rig::new(plan, &file);
    let power = rig.run(SILENT, None);
    println!("heard {:.1} dB below full scale", -level(power));
    rig.finish();
    let samples = file.metadata().unwrap().len() / 4;
    let seconds = samples as f64 / SAMPLE_RATE_HZ as f64;
    println!("heard {seconds:.1} s of signal");
    assert!(seconds > SILENT.as_secs_f64() - 1.0);
}

/// Transmits. `METOR_GPS_ATTENUATION` is the attenuation fitted (dB).
#[test]
#[ignore = "needs a B200, an attenuator, and GNSS-SDR"]
fn test_loopback_is_decoded() {
    let fitted = std::env::var("METOR_GPS_ATTENUATION");
    let attenuation = fitted
        .ok()
        .and_then(|db| db.parse().ok())
        .expect("METOR_GPS_ATTENUATION should say what is fitted (dB)");
    let plan = PowerPlan::new(Db(attenuation), Dbm(LEVEL), Dbfs(SIGNAL_DBFS)).unwrap();
    let gain = plan.gain().as_f64();
    println!("sending with a gain of {gain:.1} dB");

    let (dir, file) = scratch("loopback");
    let mut rig = Rig::new(plan, &file);
    let before = rig.run(BEFORE, None);
    let during = rig.run(ARMED, Some(Session::new(1)));
    let after = rig.run(AFTER, None);
    rig.finish();
    check_levels(before, during, after);
    let printed = decode(&dir.0, 5_000);
    check_fixes(&printed);
    check_strengths(&read_strengths(&observations(&dir.0), 0));
}

/// Asserts that the signal was heard while armed, and only then.
fn check_levels(before: f64, during: f64, after: f64) {
    let [quiet, loud, muted] = [before, during, after].map(level);
    println!("heard {quiet:.1}, then {loud:.1}, then {muted:.1} dB of full scale");
    assert!(loud < -10.0, "the receiver is near its limit");
    assert!(loud - quiet > MIN_RISE, "the signal is not heard");
    assert!((muted - quiet).abs() < 1.0, "it is still heard when muted");
}

fn check_fixes(printed: &str) {
    let fixes = read_fixes(printed);
    let truth = site(PLACE).to_ecef();
    let error = |fix: &Vec3| -> f64 { (*fix - truth).norm().into_buf() };
    let errors: Vec<f64> = fixes.values().map(error).collect();
    let close = errors.iter().filter(|error| **error <= TOLERANCE).count();
    let worst = errors.iter().copied().fold(0.0, f64::max);
    let all = errors.len();
    println!("{close} of {all} fixes within {TOLERANCE} m, the worst {worst:.1} m off");
    assert!(all >= MIN_FIXES, "only {all} fixes");
    assert!(close as f64 >= SHARE * all as f64);
}

/// Every satellite is sent alike.
fn check_strengths(heard: &Strengths) {
    let mut each: BTreeMap<_, Vec<f64>> = BTreeMap::new();
    for ((prn, _), cn0) in heard {
        each.entry(*prn).or_default().push(*cn0);
    }
    assert!(each.len() >= 4, "only {} satellites", each.len());
    for (prn, cn0s) in each {
        let mean = cn0s.iter().sum::<f64>() / cn0s.len() as f64;
        println!("{prn}: {mean:.1} dB-Hz over {} s", cn0s.len());
        assert!((mean - CN0).abs() < CN0_TOLERANCE, "{prn}: {mean:.1} dB-Hz");
    }
}
