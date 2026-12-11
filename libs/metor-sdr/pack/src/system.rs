//! The `radio` system.

use std::io;

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, Input, Log, MakeError, Output, ParamError, Timestamp, system,
};
use metor_sdr::radio::{Monitor, Transmitter};
use metor_sdr::rf_thread::{Queued, Report, RfThread};
use metor_sdr::sender::{Input as RfInput, Muted, Session};
use metor_sdr::timebase::HostTime;
use metor_sdr::{BLOCK_SAMPLES, Iq16};
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock, RadioState, RfEnable};
use zerocopy::IntoBytes;

use crate::RadioParams;

const _: () = assert!(BLOCK_BYTES == BLOCK_SAMPLES * size_of::<Iq16>());

/// The radio could not be opened, or its thread ended.
const RADIO_LOST: AlarmSpec = AlarmSpec::critical("radio_lost");
/// The RF was cut off until it is armed again.
const RF_FAULT: AlarmSpec = AlarmSpec::critical("rf_fault");
/// The RF is armed, and the signal's maker says not to send it.
const NO_SIGNAL: AlarmSpec = AlarmSpec::warning("no_signal");

/// A session that starts this soon (µs) after the target is refused, as it is
/// a channel's that starts by itself.
const BOOT: i64 = 1_000_000;

/// Starts the RF thread.
type Start = Box<dyn FnOnce() -> io::Result<RfThread>>;

/// Where the RF thread is in its life.
enum Rf {
    Ready(Start),
    Running(RfThread),
    Ended(String),
}

pub struct Radio {
    rf: Rf,
    /// The first cycle.
    boot: Option<Timestamp>,
    /// The last session refused.
    refused: Option<i64>,
    report: Option<Report>,
    radio_lost: AlarmCell,
    rf_fault: AlarmCell,
    no_signal: AlarmCell,
}

impl Radio {
    pub(crate) fn new<T, M>(
        params: RadioParams,
        open: impl FnOnce(&RadioParams) -> Result<(T, M), String> + Send + 'static,
    ) -> Result<Self, MakeError>
    where
        T: Transmitter,
        M: Monitor + 'static,
    {
        let plan = params.plan().map_err(ParamError::Decode)?;
        let start = move || RfThread::spawn(plan, move || open(&params));
        Ok(Self {
            rf: Rf::Ready(Box::new(start)),
            boot: None,
            refused: None,
            report: None,
            radio_lost: AlarmCell::default(),
            rf_fault: AlarmCell::default(),
            no_signal: AlarmCell::default(),
        })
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
        let dropped = blocks.filter(|block| !thread.queue(queued(block))).count();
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
    }
}

#[system]
/// Sends the blocks it is given from a radio while `rf_arm` runs, and says
/// which it wants next. Their maker reads `state` a cycle late. It needs a
/// wall clock.
pub fn radio(
    #[state] s: &mut Radio,
    now: Timestamp,
    blocks: &mut Input<IqBlock>,
    rf_enable: &mut Input<RfEnable>,
    state: &mut Output<RadioState>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    s.boot.get_or_insert(now);
    s.start(log);
    s.queue(blocks.drain().flatten(), log);
    // Only what is new counts: `latest` would give an old word forever.
    if let Some(enable) = rf_enable.drain().flatten().last() {
        s.arm(enable, now, log);
    }
    s.poll(log);
    if let Some(report) = &s.report {
        let _ = state.write(&describe(report, now));
    }
    s.check(alarms);
}

fn queued(block: &IqBlock) -> Queued {
    let mut samples = vec![Iq16::default(); BLOCK_SAMPLES];
    samples.as_mut_bytes().copy_from_slice(&block.samples.0);
    Queued {
        run: block.run,
        first: block.first,
        valid: block.valid == 1,
        samples,
    }
}

fn describe(report: &Report, now: Timestamp) -> RadioState {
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
    }
}
