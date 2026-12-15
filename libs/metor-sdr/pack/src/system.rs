//! The `radio` system.

use std::io;
use std::sync::mpsc::{self, SyncSender, sync_channel};

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, FrameBytes, Input, Log, MakeError, Output, ParamError, Timestamp,
    system,
};
use metor_sdr::radio::{Heard, Monitor, RadioError, Receiver, Transmitter};
use metor_sdr::realtime;
use metor_sdr::rf_thread::{Queued, Report, RfThread};
use metor_sdr::rx_thread::{HeardBlock, RxCounts, RxThread};
use metor_sdr::sender::{Input as RfInput, Muted, Session};
use metor_sdr::timebase::HostTime;
use metor_sdr::{BLOCK_SAMPLES, Iq16};
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock, RadioState, RfEnable};
use zerocopy::IntoBytes;

use crate::{Opened, RadioParams};

const _: () = assert!(BLOCK_BYTES == BLOCK_SAMPLES * size_of::<Iq16>());

/// The radio could not be opened, or its thread ended.
const RADIO_LOST: AlarmSpec = AlarmSpec::critical("radio_lost");
/// The RF was cut off until it is armed again.
const RF_FAULT: AlarmSpec = AlarmSpec::critical("rf_fault");
/// The RF is armed, and the signal's maker says not to send it.
const NO_SIGNAL: AlarmSpec = AlarmSpec::warning("no_signal");
/// The radio was asked to hear its `RX2` port, and stopped.
const RECEIVE_LOST: AlarmSpec = AlarmSpec::warning("receive_lost");

/// The RF thread's real-time priority, the receiving thread's, and the
/// target's cycle thread's, which makes the blocks.
const RF_PRIORITY: i32 = 60;
const RX_PRIORITY: i32 = 50;
const CYCLE_PRIORITY: i32 = 40;
/// Notes that may wait to be logged.
const NOTES: usize = 8;

/// A session that starts this soon (µs) after the target is refused, as it is
/// a channel's that starts by itself.
const BOOT: i64 = 1_000_000;

/// Starts the RF thread.
type Start = Box<dyn FnOnce() -> io::Result<RfThread>>;

/// Takes what hears the radio, once the RF thread has opened it.
type Hear = Box<dyn FnMut() -> Option<io::Result<RxThread>>>;

/// Where the RF thread is in its life.
enum Rf {
    Ready(Start),
    Running(RfThread),
    Ended(String),
}

/// Where hearing the radio is in its life.
enum Rx {
    Off,
    Waiting(Hear),
    Running(RxThread),
    Ended(String),
}

pub struct Radio {
    rf: Rf,
    rx: Rx,
    /// The first cycle.
    boot: Option<Timestamp>,
    /// The last session refused.
    refused: Option<i64>,
    report: Option<Report>,
    radio_lost: AlarmCell,
    rf_fault: AlarmCell,
    no_signal: AlarmCell,
    receive_lost: AlarmCell,
    /// What the threads have to say, which is a warning if an error.
    notes: mpsc::Receiver<Note>,
}

/// Something to log: a warning if an error.
type Note = Result<String, String>;

impl Radio {
    pub(crate) fn new<T, M, R>(
        params: RadioParams,
        open: impl FnOnce(&RadioParams) -> Result<Opened<T, M, R>, String> + Send + 'static,
    ) -> Result<Self, MakeError>
    where
        T: Transmitter,
        M: Monitor + 'static,
        R: Receiver + 'static,
    {
        let plan = params.plan().map_err(ParamError::Decode)?;
        let (note, notes) = sync_channel(NOTES);
        let _ = note.try_send(locked(realtime::lock_memory()));
        let (hand, take) = sync_channel(1);
        let rx = if params.receive {
            Rx::Waiting(Box::new(move || take.try_recv().ok().map(RxThread::spawn)))
        } else {
            Rx::Off
        };
        let opened = move || {
            let _ = note.try_send(raised("the RF thread", RF_PRIORITY));
            let (radio, monitor, receiver) = open(&params)?;
            if let Some(receiver) = receiver {
                let _ = hand.send(Raised { receiver, note });
            }
            Ok::<_, String>((radio, monitor))
        };
        let start = move || RfThread::spawn(plan, opened);
        Ok(Self {
            rf: Rf::Ready(Box::new(start)),
            rx,
            boot: None,
            refused: None,
            report: None,
            radio_lost: AlarmCell::default(),
            rf_fault: AlarmCell::default(),
            no_signal: AlarmCell::default(),
            receive_lost: AlarmCell::default(),
            notes,
        })
    }

    fn tell(&self, log: &mut Log) {
        for note in self.notes.try_iter() {
            log_note(note, log);
        }
    }

    /// Passes on what the radio heard, once it hears.
    fn hear(&mut self, received: &mut Output<IqBlock>, now: Timestamp, log: &mut Log) {
        if let Rx::Waiting(take) = &mut self.rx {
            match take() {
                Some(Ok(thread)) => self.rx = Rx::Running(thread),
                Some(Err(error)) => self.rx = Rx::Ended(error.to_string()),
                None => {}
            }
        }
        let Rx::Running(thread) = &mut self.rx else {
            return;
        };
        for block in thread.take() {
            let _ = received.write(&heard(&block, now));
            thread.recycle(block.samples);
        }
        if let Some(why) = thread.ended() {
            log.fault("receive_lost", why.clone());
            self.rx = Rx::Ended(why);
        }
    }

    fn rx_counts(&self) -> Option<RxCounts> {
        match &self.rx {
            Rx::Running(thread) => Some(thread.counts()),
            Rx::Off | Rx::Waiting(_) | Rx::Ended(_) => None,
        }
    }

    /// Starts the RF thread on the first cycle, so that a build does not.
    fn start(&mut self, log: &mut Log) {
        if !matches!(self.rf, Rf::Ready(_)) {
            return;
        }
        let Rf::Ready(start) = std::mem::replace(&mut self.rf, Rf::Ended(String::new())) else {
            return;
        };
        match start() {
            Ok(thread) => self.rf = Rf::Running(thread),
            Err(error) => self.end(error.to_string(), log),
        }
    }

    fn end(&mut self, why: String, log: &mut Log) {
        log.fault("radio_lost", why.clone());
        self.rf = Rf::Ended(why);
        self.report = None;
    }

    /// Hands blocks to the RF thread, and says if it had no room for some.
    fn queue<'a>(&self, blocks: impl Iterator<Item = &'a IqBlock>, log: &mut Log) {
        let Rf::Running(thread) = &self.rf else {
            return;
        };
        let dropped = blocks
            .filter(|block| !thread.queue(queued(block, thread.take_buffer())))
            .count();
        if dropped > 0 {
            log.warn(format!("the RF thread had no room for {dropped} blocks"));
        }
    }

    /// Passes on the operator's word, unless it was given at boot.
    fn arm(&mut self, enable: &RfEnable, now: Timestamp, log: &mut Log) {
        if self.refused == Some(enable.session) {
            return;
        }
        let boot = self.boot.unwrap_or(now);
        if enable.session.saturating_sub(boot.0) < BOOT {
            self.refused = Some(enable.session);
            log.fault("armed_at_boot", "the RF may not be armed at boot");
            return;
        }
        if let Rf::Running(thread) = &self.rf {
            thread.send(RfInput::Armed(Session(enable.session), HostTime::now()));
        }
    }

    /// Takes the RF thread's newest report, if there is one.
    fn poll(&mut self, log: &mut Log) {
        let Rf::Running(thread) = &mut self.rf else {
            return;
        };
        match thread.report() {
            Ok(report) => self.report = report,
            Err(why) => self.end(why, log),
        }
    }

    fn check(&mut self, alarms: &mut Alarms) {
        let lost = match &self.rf {
            Rf::Ended(why) => Some(why.as_str()),
            Rf::Ready(_) | Rf::Running(_) => None,
        };
        alarms.check_with(&mut self.radio_lost, &RADIO_LOST, lost.is_some(), |m| {
            write!(m, "{}", lost.unwrap_or_default())
        });
        let muted = self.report.and_then(|report| report.radio.rf.err());
        let fault = match muted {
            Some(Muted::Fault(fault)) => Some(fault),
            _ => None,
        };
        alarms.check_with(&mut self.rf_fault, &RF_FAULT, fault.is_some(), |m| {
            fault.map_or(Ok(()), |fault| write!(m, "{fault}"))
        });
        let invalid = muted == Some(Muted::Invalid);
        alarms.check(&mut self.no_signal, &NO_SIGNAL, invalid);
        let unheard = match &self.rx {
            Rx::Ended(why) => Some(why.as_str()),
            Rx::Off | Rx::Waiting(_) | Rx::Running(_) => None,
        };
        let lost = &mut self.receive_lost;
        alarms.check_with(lost, &RECEIVE_LOST, unheard.is_some(), |m| {
            write!(m, "{}", unheard.unwrap_or_default())
        });
    }
}

#[system]
/// Sends the blocks it is given from a radio while `rf_arm` runs, and says
/// which it wants next. Their maker reads `state` a cycle late. With
/// `receive`, it passes on what the radio hears. It needs a wall clock.
///
/// Where it may, it runs its threads at real-time priority, and the target's
/// cycle thread too, as the blocks are made there, and locks the target's
/// memory.
#[allow(clippy::too_many_arguments)]
pub fn radio(
    #[state] s: &mut Radio,
    now: Timestamp,
    blocks: &mut Input<IqBlock>,
    rf_enable: &mut Input<RfEnable>,
    state: &mut Output<RadioState>,
    received: &mut Output<IqBlock>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    if s.boot.is_none() {
        log_note(raised_alone("the target's cycle thread", CYCLE_PRIORITY), log);
    }
    s.boot.get_or_insert(now);
    s.start(log);
    s.tell(log);
    s.queue(blocks.drain().flatten(), log);
    // Only what is new counts: `latest` would give an old word forever.
    if let Some(enable) = rf_enable.drain().flatten().last() {
        s.arm(enable, now, log);
    }
    s.poll(log);
    s.hear(received, now, log);
    if let Some(report) = &s.report {
        let _ = state.write(&describe(report, s.rx_counts(), now));
    }
    s.check(alarms);
}

/// A receiver that raises its thread's priority as it starts.
struct Raised<R> {
    receiver: R,
    note: SyncSender<Note>,
}

impl<R: Receiver> Receiver for Raised<R> {
    fn start(&mut self) -> Result<(), RadioError> {
        let _ = self
            .note
            .try_send(raised("the receiving thread", RX_PRIORITY));
        self.receiver.start()
    }

    fn read(&mut self, iq: &mut [Iq16]) -> Result<Heard, RadioError> {
        self.receiver.read(iq)
    }
}

fn log_note(note: Note, log: &mut Log) {
    match note {
        Ok(note) => log.info(note),
        Err(note) => log.warn(note),
    }
}

/// Raises the calling thread's priority, and says how that went. Threads it
/// starts inherit it.
fn raised(thread: &str, priority: i32) -> Note {
    said(thread, priority, realtime::raise(priority))
}

/// As [`raised`], but what it starts does not inherit it.
fn raised_alone(thread: &str, priority: i32) -> Note {
    said(thread, priority, realtime::raise_alone(priority))
}

fn said(thread: &str, priority: i32, result: io::Result<()>) -> Note {
    match result {
        Ok(()) => Ok(format!("{thread} runs at real-time priority {priority}")),
        Err(error) => Err(format!(
            "{thread} runs at normal priority, so a busy computer may stall it: \
             real-time priority {priority} needs root or an rtprio limit ({error})"
        )),
    }
}

/// Says how locking memory went.
fn locked(result: io::Result<bool>) -> Note {
    match result {
        Ok(true) => Ok("the target's memory is locked in RAM".into()),
        Ok(false) => Err(
            "the target's memory may be paged out: locking it needs root or an unlimited \
             memlock limit"
                .into(),
        ),
        Err(error) => Err(format!("the target's memory could not be locked: {error}")),
    }
}

fn queued(block: &IqBlock, mut samples: Vec<Iq16>) -> Queued {
    samples.as_mut_bytes().copy_from_slice(&block.samples.0);
    Queued {
        run: block.run,
        first: block.first,
        valid: block.valid == 1,
        samples,
    }
}

/// What the radio heard, as a block of its one stream.
fn heard(block: &HeardBlock, now: Timestamp) -> IqBlock {
    let mut heard = IqBlock {
        timestamp: now,
        run: 1,
        first: block.first,
        valid: 1,
        samples: FrameBytes([0; BLOCK_BYTES]),
    };
    let bytes = block.samples.as_bytes();
    let length = bytes.len().min(BLOCK_BYTES);
    heard.samples.0[..length].copy_from_slice(&bytes[..length]);
    heard
}

fn describe(report: &Report, rx: Option<RxCounts>, now: Timestamp) -> RadioState {
    let rx = rx.unwrap_or_default();
    let radio = &report.radio;
    let (run, mark, leaves) = match report.mark {
        Some(mark) => (mark.run, mark.sample, mark.leaves.0.div_euclid(1_000)),
        None => (0, 0, 0),
    };
    RadioState {
        timestamp: now,
        run,
        mark,
        leaves: Timestamp(leaves),
        waiting: report.waiting.map_or(f64::NAN, |ns| ns as f64 * 1e-6),
        rf_on: radio.rf.is_ok().into(),
        muted: match radio.rf {
            Ok(()) => 0,
            Err(Muted::NotArmed) => 1,
            Err(Muted::Invalid) => 2,
            Err(Muted::NoClock) => 3,
            Err(Muted::NoStream) => 4,
            Err(Muted::Fault(_)) => 5,
        },
        gain: radio.gain,
        underruns: radio.underruns,
        starved: radio.starved,
        sent: radio.sent as f64 * 1e-3,
        received: rx.heard as f64 * 1e-3,
        unheard: rx.lost + rx.dropped,
    }
}
