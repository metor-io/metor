//! The `gps_sim` system.

use std::io;

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, FrameMap, Input, Log, MakeError, Output, ParamError, Timestamp,
    system,
};
use metor_gps_sim::rf_thread::RfThread;
use metor_gps_sim::stream::{self, Muted, Session, Status};
use metor_gps_sim::{Motion, SatelliteView, VehicleState};
use metor_gps_sim_contracts::{GpsSimStatus, GpsSky, GpsTruth, RfEnable, Satellite};
use metor_sdr::radio::{Monitor, Transmitter};
use metor_sdr::timebase::{HostTime, WallTime};

use crate::GpsSimParams;

/// The radio could not be opened, or its thread ended.
const RADIO_LOST: AlarmSpec = AlarmSpec::critical("radio_lost");
/// The RF was cut off until it is armed again.
const RF_FAULT: AlarmSpec = AlarmSpec::critical("rf_fault");
/// The RF is armed, with no vehicle to simulate.
const NO_TRUTH: AlarmSpec = AlarmSpec::warning("no_truth");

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

pub struct GpsSim {
    rf: Rf,
    /// The first cycle.
    boot: Option<Timestamp>,
    /// The last session refused.
    refused: Option<i64>,
    status: Option<Status>,
    radio_lost: AlarmCell,
    rf_fault: AlarmCell,
    no_truth: AlarmCell,
}

impl GpsSim {
    pub(crate) fn new<T, M>(
        params: GpsSimParams,
        open: impl FnOnce(&GpsSimParams) -> Result<(T, M), String> + Send + 'static,
    ) -> Result<Self, MakeError>
    where
        T: Transmitter,
        M: Monitor + 'static,
    {
        let config = params.rf().map_err(ParamError::Decode)?;
        let start = move || RfThread::spawn(config, move || open(&params));
        Ok(Self {
            rf: Rf::Ready(Box::new(start)),
            boot: None,
            refused: None,
            status: None,
            radio_lost: AlarmCell::default(),
            rf_fault: AlarmCell::default(),
            no_truth: AlarmCell::default(),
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
        self.status = None;
    }

    fn send(&self, input: stream::Input) {
        if let Rf::Running(thread) = &self.rf {
            thread.send(input);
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
        let session = Session(enable.session);
        self.send(stream::Input::Armed(session, HostTime::now()));
    }

    /// The RF thread's newest status, if there is one.
    fn poll(&mut self, log: &mut Log) -> Option<Status> {
        let Rf::Running(thread) = &mut self.rf else {
            return None;
        };
        match thread.report() {
            Ok(status) => {
                self.status = status.or(self.status);
                status
            }
            Err(why) => {
                self.end(why, log);
                None
            }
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
        let muted = self.status.and_then(|status| status.radio.rf.err());
        let fault = match muted {
            Some(Muted::Fault(fault)) => Some(fault),
            _ => None,
        };
        alarms.check_with(&mut self.rf_fault, &RF_FAULT, fault.is_some(), |m| {
            fault.map_or(Ok(()), |fault| write!(m, "{fault}"))
        });
        let no_truth = muted == Some(Muted::Invalid);
        alarms.check(&mut self.no_truth, &NO_TRUTH, no_truth);
    }
}

#[system]
/// Makes the GPS signals the vehicle would hear, and sends them to a radio
/// while `gps_arm` runs. It needs a wall clock.
#[allow(clippy::too_many_arguments)]
pub fn gps_sim(
    #[state] s: &mut GpsSim,
    now: Timestamp,
    truth: &mut Input<GpsTruth>,
    rf_enable: &mut Input<RfEnable>,
    sim_status: &mut Output<GpsSimStatus>,
    sky: &mut Output<GpsSky>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    s.boot.get_or_insert(now);
    s.start(log);
    // Only what is new counts: `latest` would give an old word forever.
    if let Some(truth) = truth.drain().flatten().last() {
        s.send(stream::Input::Motion(motion(truth)));
    }
    if let Some(enable) = rf_enable.drain().flatten().last() {
        s.arm(enable, now, log);
    }
    if let Some(status) = s.poll(log) {
        let _ = sim_status.write(&describe(&status, now));
        write_sky(&status, now, sky);
    }
    s.check(alarms);
}

fn motion(truth: &GpsTruth) -> Motion {
    Motion {
        time: WallTime(truth.timestamp.0.saturating_mul(1_000)),
        state: VehicleState {
            pos_ecef: truth.pos_ecef,
            body_to_ecef: truth.q_ecef_b,
        },
        vel_ecef: truth.vel_ecef,
        rate_body: truth.omega_b,
    }
}

fn describe(status: &Status, now: Timestamp) -> GpsSimStatus {
    GpsSimStatus {
        timestamp: now,
        rf_on: status.radio.rf.is_ok().into(),
        muted: match status.radio.rf {
            Ok(()) => 0,
            Err(Muted::NotArmed) => 1,
            Err(Muted::Invalid) => 2,
            Err(Muted::NoClock) => 3,
            Err(Muted::NoStream) => 4,
            Err(Muted::Fault(_)) => 5,
        },
        gain: status.radio.gain,
        underruns: status.radio.underruns,
        sent: status.radio.sent as f64 * 1e-3,
        satellites: status.sky.iter().flatten().count() as u64,
    }
}

fn write_sky(status: &Status, now: Timestamp, out: &mut Output<GpsSky>) {
    let fixed = GpsSky {
        timestamp: now,
        satellites: FrameMap::EMPTY,
    };
    let _ = out.write_with(&fixed, |w| {
        w.map(
            |f| &f.satellites,
            status.sky.len(),
            |m| {
                for view in status.sky.iter().flatten() {
                    m.insert(view.prn.get(), &satellite(view))?;
                }
                Ok(())
            },
        )
    });
}

fn satellite(view: &SatelliteView) -> Satellite {
    Satellite {
        azimuth: view.look.azimuth.to_degrees(),
        elevation: view.look.elevation.to_degrees(),
        cn0: view.cn0,
        range: view.range,
    }
}
