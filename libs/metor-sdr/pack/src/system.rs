//! The `radio` cyclic fsw3 system.

use std::fmt::{self, Display};
use std::io;
use std::sync::mpsc::{self, SyncSender, sync_channel};

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, FrameBytes, Input, Log, MakeError, Output, ParamError, Timestamp,
    system,
};
use metor_sdr::radio::{Monitor, RadioError, Receiver, RxRead, Transmitter};
use metor_sdr::realtime::{self, MemoryLock, RealtimePriority};
use metor_sdr::rf_thread::{QueuedBlock, RfReport, RfThread};
use metor_sdr::rx_thread::{HeardBlock, RxCounts, RxThread};
use metor_sdr::sender::{MuteReason, RfState, RunId, SenderInput, Session};
use metor_sdr::timebase::HostTime;
use metor_sdr::{BLOCK_DURATION, BLOCK_SAMPLES, Iq16};
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock, MuteCode, RadioState, RfEnable};
use zerocopy::IntoBytes;

use crate::{OpenedRadio, RadioParams};

const _: () = assert!(BLOCK_BYTES == BLOCK_SAMPLES * size_of::<Iq16>());

/// The radio could not be opened or its TX thread terminated.
const RADIO_LOST: AlarmSpec = AlarmSpec::critical("radio_lost");
/// RF was faulted off and remains muted until re-armed.
const RF_FAULT: AlarmSpec = AlarmSpec::critical("rf_fault");
/// RF is armed, but the signal generator marked its block invalid.
const NO_SIGNAL: AlarmSpec = AlarmSpec::warning("no_signal");
/// RX was enabled, and the receive thread stopped.
const RECEIVE_LOST: AlarmSpec = AlarmSpec::warning("receive_lost");

/// Real-time priorities for the TX thread, RX thread, and cyclic block-producing thread.
const RF_PRIORITY: RealtimePriority = RealtimePriority::new(60).expect("60 is in 1..=99");
const RX_PRIORITY: RealtimePriority = RealtimePriority::new(50).expect("50 is in 1..=99");
const CYCLE_PRIORITY: RealtimePriority = RealtimePriority::new(40).expect("40 is in 1..=99");
/// Buffered startup diagnostic notes from background threads.
const NOTE_QUEUE_LEN: usize = 8;

/// Arming sessions started within this window (µs) after target boot are refused to prevent
/// auto-started channels from radiating unattended.
const BOOT_LOCKOUT_US: i64 = 1_000_000;

/// Deferred starter for the RF thread (runs on first cycle rather than during build).
type RfStarter = Box<dyn FnOnce() -> io::Result<RfThread>>;
/// Poller that spawns the RX thread once the RF thread hands over the receiver half.
type RxPoller = Box<dyn FnMut() -> Option<io::Result<RxThread>>>;

/// Lifecycle state of the RF transmit thread.
enum RfLifecycle {
    Ready(RfStarter),
    Running(RfThread),
    Ended(String),
}

/// Lifecycle state of the optional RX receive thread.
enum RxLifecycle {
    Off,
    Waiting(RxPoller),
    Running(RxThread),
    Ended(String),
}

/// Background diagnostic log entry sent from worker threads to the cyclic log.
enum LogNote {
    Info(String),
    Warn(String),
}

impl LogNote {
    fn emit(self, log: &mut Log) {
        match self {
            Self::Info(msg) => log.info(msg),
            Self::Warn(msg) => log.warn(msg),
        }
    }

    fn from_priority_result(
        thread: &str,
        priority: RealtimePriority,
        result: io::Result<()>,
    ) -> Self {
        match result {
            Ok(()) => Self::Info(format!("{thread} runs at real-time priority {priority}")),
            Err(error) => Self::Warn(format!(
                "{thread} runs at normal priority, so a busy computer may stall it: \
                 real-time priority {priority} needs root or an rtprio limit ({error})"
            )),
        }
    }

    fn from_memory_lock(result: io::Result<MemoryLock>) -> Self {
        match result {
            Ok(MemoryLock::Locked) => Self::Info("the target's memory is locked in RAM".into()),
            Ok(MemoryLock::SkippedUnderLimit) => Self::Warn(
                "the target's memory may be paged out: locking it needs root or an unlimited \
                 memlock limit"
                    .into(),
            ),
            Err(error) => Self::Warn(format!("the target's memory could not be locked: {error}")),
        }
    }
}

/// Opaque state for the `radio` fsw3 system registered by [`crate::pack`].
pub struct Radio {
    rf: RfLifecycle,
    rx: RxLifecycle,
    /// Timestamp of the first cyclic step.
    boot: Option<Timestamp>,
    /// Most recent arming session refused due to boot lockout.
    refused_session: Option<i64>,
    report: Option<RfReport>,
    radio_lost: AlarmCell,
    rf_fault: AlarmCell,
    no_signal: AlarmCell,
    receive_lost: AlarmCell,
    notes: mpsc::Receiver<LogNote>,
}

impl fmt::Debug for Radio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Radio")
            .field("boot", &self.boot)
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}

impl Radio {
    pub(crate) fn new<T, M, R, E>(
        params: RadioParams,
        open: impl FnOnce(&RadioParams) -> Result<OpenedRadio<T, M, R>, E> + Send + 'static,
    ) -> Result<Self, MakeError>
    where
        T: Transmitter,
        M: Monitor + 'static,
        R: Receiver + 'static,
        E: Display,
    {
        let plan = params
            .validate()
            .map_err(|error| ParamError::Decode(error.to_string()))?;
        let (note_tx, notes) = sync_channel(NOTE_QUEUE_LEN);
        let _ = note_tx.try_send(LogNote::from_memory_lock(realtime::lock_memory()));
        let (rx_hand_tx, rx_hand_rx) = sync_channel(1);
        let rx = if params.receive {
            RxLifecycle::Waiting(Box::new(move || {
                rx_hand_rx.try_recv().ok().map(RxThread::spawn)
            }))
        } else {
            RxLifecycle::Off
        };
        let open_rf = move || {
            let _ = note_tx.try_send(LogNote::from_priority_result(
                "the RF thread",
                RF_PRIORITY,
                realtime::set_realtime_priority(RF_PRIORITY),
            ));
            let opened = open(&params).map_err(|error| error.to_string())?;
            if let Some(receiver) = opened.receiver {
                let _ = rx_hand_tx.send(PrioritizedReceiver {
                    receiver,
                    note_tx,
                });
            }
            Ok::<_, String>((opened.transmitter, opened.monitor))
        };
        let starter = move || RfThread::spawn(plan, open_rf);
        Ok(Self {
            rf: RfLifecycle::Ready(Box::new(starter)),
            rx,
            boot: None,
            refused_session: None,
            report: None,
            radio_lost: AlarmCell::default(),
            rf_fault: AlarmCell::default(),
            no_signal: AlarmCell::default(),
            receive_lost: AlarmCell::default(),
            notes,
        })
    }

    fn drain_notes(&self, log: &mut Log) {
        for note in self.notes.try_iter() {
            note.emit(log);
        }
    }

    /// Polls received blocks from the RX thread once active and publishes them to `received`.
    fn poll_rx(&mut self, received: &mut Output<IqBlock>, now: Timestamp, log: &mut Log) {
        if let RxLifecycle::Waiting(poll) = &mut self.rx {
            match poll() {
                Some(Ok(thread)) => self.rx = RxLifecycle::Running(thread),
                Some(Err(error)) => self.rx = RxLifecycle::Ended(error.to_string()),
                None => {}
            }
        }
        let RxLifecycle::Running(thread) = &mut self.rx else {
            return;
        };
        for block in thread.drain_blocks() {
            // Output write errors are tracked and logged by the fsw3 runtime.
            let _ = received.write(&heard_block_to_iq_block(&block, now));
            thread.recycle(block.samples);
        }
        if let Some(error) = thread.take_exit_error() {
            let why = error.to_string();
            log.fault("receive_lost", why.clone());
            self.rx = RxLifecycle::Ended(why);
        }
    }

    fn rx_counts(&self) -> Option<RxCounts> {
        match &self.rx {
            RxLifecycle::Running(thread) => Some(thread.counts()),
            RxLifecycle::Off | RxLifecycle::Waiting(_) | RxLifecycle::Ended(_) => None,
        }
    }

    /// Starts the RF thread on the first cycle (deferred out of `new` so builds don't spawn threads).
    fn ensure_started(&mut self, log: &mut Log) {
        if !matches!(self.rf, RfLifecycle::Ready(_)) {
            return;
        }
        let RfLifecycle::Ready(start) =
            std::mem::replace(&mut self.rf, RfLifecycle::Ended(String::new()))
        else {
            return;
        };
        match start() {
            Ok(thread) => self.rf = RfLifecycle::Running(thread),
            Err(error) => self.fail_rf(error.to_string(), log),
        }
    }

    fn fail_rf(&mut self, why: String, log: &mut Log) {
        log.fault("radio_lost", why.clone());
        self.rf = RfLifecycle::Ended(why);
        self.report = None;
    }

    /// Forwards incoming IQ blocks to the RF thread, logging if the queue overflows.
    fn queue_blocks<'a>(&self, blocks: impl Iterator<Item = &'a IqBlock>, log: &mut Log) {
        let RfLifecycle::Running(thread) = &self.rf else {
            return;
        };
        let mut dropped = 0usize;
        for block in blocks {
            let Some(queued) = iq_block_to_queued(block, thread.take_buffer()) else {
                continue;
            };
            if thread.queue(queued).is_err() {
                dropped += 1;
            }
        }
        if dropped > 0 {
            log.warn(format!("the RF thread had no room for {dropped} blocks"));
        }
    }

    /// Forwards the operator's arming heartbeat unless it started during the boot lockout window.
    fn handle_arm(&mut self, enable: &RfEnable, now: Timestamp, log: &mut Log) {
        if self.refused_session == Some(enable.session) {
            return;
        }
        let boot = self.boot.unwrap_or(now);
        if enable.session.saturating_sub(boot.0) < BOOT_LOCKOUT_US {
            self.refused_session = Some(enable.session);
            log.fault("armed_at_boot", "the RF may not be armed at boot");
            return;
        }
        if let RfLifecycle::Running(thread) = &self.rf
            && thread
                .send(SenderInput::Armed(
                    Session::new(enable.session),
                    HostTime::now(),
                ))
                .is_err()
        {
            log.warn("dropped RF arming heartbeat: RF thread input queue full");
        }
    }

    /// Polls the newest telemetry report from the RF thread.
    fn poll_rf(&mut self, log: &mut Log) {
        let RfLifecycle::Running(thread) = &mut self.rf else {
            return;
        };
        match thread.report() {
            Ok(report) => self.report = report,
            Err(error) => self.fail_rf(error.to_string(), log),
        }
    }

    fn update_alarms(&mut self, alarms: &mut Alarms) {
        let lost = match &self.rf {
            RfLifecycle::Ended(why) => Some(why.as_str()),
            RfLifecycle::Ready(_) | RfLifecycle::Running(_) => None,
        };
        alarms.check_with(&mut self.radio_lost, &RADIO_LOST, lost.is_some(), |m| {
            write!(m, "{}", lost.unwrap_or_default())
        });
        let mute_reason = self.report.and_then(|report| report.radio.rf.mute_reason());
        let fault = match mute_reason {
            Some(MuteReason::Fault(fault)) => Some(fault),
            _ => None,
        };
        alarms.check_with(&mut self.rf_fault, &RF_FAULT, fault.is_some(), |m| {
            fault.map_or(Ok(()), |fault| write!(m, "{fault}"))
        });
        let invalid = mute_reason == Some(MuteReason::Invalid);
        alarms.check(&mut self.no_signal, &NO_SIGNAL, invalid);
        let unheard = match &self.rx {
            RxLifecycle::Ended(why) => Some(why.as_str()),
            RxLifecycle::Off | RxLifecycle::Waiting(_) | RxLifecycle::Running(_) => None,
        };
        alarms.check_with(
            &mut self.receive_lost,
            &RECEIVE_LOST,
            unheard.is_some(),
            |m| write!(m, "{}", unheard.unwrap_or_default()),
        );
    }
}

#[system]
/// Streams incoming `blocks` to a software-defined radio while `rf_arm` is active, and
/// publishes stream timing on `state` (read by the signal producer a cycle late). When
/// `receive` is enabled, also publishes RX blocks on `received`.
///
/// Where permitted, elevates the RF, RX, and cyclic threads to real-time priority (using
/// `SCHED_RESET_ON_FORK` on the cyclic thread so forked child processes run at normal
/// priority) and locks process memory into RAM.
#[allow(clippy::too_many_arguments)]
pub(crate) fn radio(
    #[state] radio: &mut Radio,
    now: Timestamp,
    blocks: &mut Input<IqBlock>,
    rf_enable: &mut Input<RfEnable>,
    state: &mut Output<RadioState>,
    received: &mut Output<IqBlock>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    if radio.boot.is_none() {
        LogNote::from_priority_result(
            "the target's cycle thread",
            CYCLE_PRIORITY,
            realtime::set_realtime_priority_reset_on_fork(CYCLE_PRIORITY),
        )
        .emit(log);
    }
    radio.boot.get_or_insert(now);
    radio.ensure_started(log);
    radio.drain_notes(log);
    radio.queue_blocks(blocks.drain().flatten(), log);
    // Only newly arrived heartbeats count: `latest` would replay a stale arm forever.
    if let Some(enable) = rf_enable.drain().flatten().last() {
        radio.handle_arm(enable, now, log);
    }
    radio.poll_rf(log);
    radio.poll_rx(received, now, log);
    if let Some(report) = &radio.report {
        // Output write errors are tracked and logged by the fsw3 runtime.
        let _ = state.write(&report_to_radio_state(report, radio.rx_counts(), now));
    }
    radio.update_alarms(alarms);
}

/// Wraps a [`Receiver`] to elevate its background thread's priority upon [`Receiver::start`].
struct PrioritizedReceiver<R> {
    receiver: R,
    note_tx: SyncSender<LogNote>,
}

impl<R: Receiver> Receiver for PrioritizedReceiver<R> {
    fn start(&mut self) -> Result<(), RadioError> {
        let _ = self.note_tx.try_send(LogNote::from_priority_result(
            "the receiving thread",
            RX_PRIORITY,
            realtime::set_realtime_priority(RX_PRIORITY),
        ));
        self.receiver.start()
    }

    fn read(&mut self, samples: &mut [Iq16]) -> Result<RxRead, RadioError> {
        self.receiver.read(samples)
    }
}

fn iq_block_to_queued(block: &IqBlock, mut samples: Vec<Iq16>) -> Option<QueuedBlock> {
    let run = RunId::new(block.run)?;
    samples.as_mut_bytes().copy_from_slice(&block.samples.0);
    Some(QueuedBlock {
        run,
        first_sample: block.first,
        valid: block.is_valid(),
        samples,
    })
}

/// Converts a received 1 ms block into a contract [`IqBlock`] on stream 1.
fn heard_block_to_iq_block(block: &HeardBlock, now: Timestamp) -> IqBlock {
    let mut frame = IqBlock {
        timestamp: now,
        run: 1,
        first: block.first_sample,
        valid: 1,
        samples: FrameBytes([0; BLOCK_BYTES]),
    };
    let bytes = block.samples.as_bytes();
    let len = bytes.len().min(BLOCK_BYTES);
    frame.samples.0[..len].copy_from_slice(&bytes[..len]);
    frame
}

fn report_to_radio_state(
    report: &RfReport,
    rx: Option<RxCounts>,
    now: Timestamp,
) -> RadioState {
    let rx = rx.unwrap_or_default();
    let radio = &report.radio;
    let (run, mark, leaves_us) = match report.mark {
        Some(mark) => (
            mark.run.get(),
            mark.sample,
            mark.leaves_at.as_nanos().div_euclid(1_000),
        ),
        None => (0, 0, 0),
    };
    let mute_code = match radio.rf {
        RfState::Active => MuteCode::None,
        RfState::Muted(MuteReason::NotArmed) => MuteCode::NotArmed,
        RfState::Muted(MuteReason::Invalid) => MuteCode::InvalidSignal,
        RfState::Muted(MuteReason::NoClock) => MuteCode::NoClock,
        RfState::Muted(MuteReason::NoStream) => MuteCode::NoStream,
        RfState::Muted(MuteReason::Fault(_)) | RfState::Muted(_) => MuteCode::Fault,
    };
    let block_secs = BLOCK_DURATION.as_secs_f64();
    RadioState {
        timestamp: now,
        run,
        mark,
        leaves: Timestamp(leaves_us),
        waiting: report.buffered_nanos.map_or(f64::NAN, |ns| ns as f64 * 1e-6),
        rf_on: u64::from(radio.rf.is_active()),
        muted: u64::from(mute_code),
        gain: radio.gain_db,
        underruns: radio.underruns,
        starved: radio.starved,
        sent: radio.blocks_sent as f64 * block_secs,
        received: rx.heard as f64 * block_secs,
        unheard: rx.lost + rx.dropped,
    }
}
