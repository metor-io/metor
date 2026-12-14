//! The `gnss_sdr` system.

use std::io;
use std::net::UdpSocket;

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, Frame, FrameMap, Input, Log, MakeError, Output, ParamError,
    Timestamp, system,
};
use metor_gnss_contracts::{GnssFix, GnssSky};
use metor_sdr::SAMPLE_RATE;
use metor_sdr_contracts::IqBlock;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::packets::{self, Sky};
use crate::params::GnssSdrParams;
use crate::runner::{Program, Runner, RunnerStatus};

/// GNSS-SDR is not running, as it exited, fell behind, or could not start.
const RECEIVER_DOWN: AlarmSpec = AlarmSpec::warning("receiver_down");
/// How often (µs) the status is written.
const REPORT_PERIOD: i64 = 100_000;
/// The largest packet GNSS-SDR sends.
const PACKET: usize = 65_536;
/// The most packets read from a port in a cycle, so that a flood cannot hold
/// one up.
const MOST_PACKETS: usize = 1_000;

/// What GNSS-SDR has been given, and how it is.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "gnss_sdr_status")]
pub struct GnssSdrStatus {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `1` while GNSS-SDR runs.
    pub running: u64,
    /// The signal it has been given, zeros and all.
    #[fsw(unit = "s")]
    pub fed: f64,
    /// The zeros given it for samples that went missing.
    #[fsw(unit = "s")]
    pub zeros: f64,
    /// Blocks dropped, as it was behind or being started.
    pub dropped: u64,
    pub restarts: u64,
    /// Packets from it that could not be read.
    pub bad_packets: u64,
}

/// Where GNSS-SDR is in its life.
enum Run {
    Ready(GnssSdrParams),
    Running(Runner),
    Failed(String),
}

/// The ports GNSS-SDR sends to.
struct Ports {
    fix: UdpSocket,
    sky: UdpSocket,
}

impl Ports {
    fn bind() -> io::Result<Self> {
        let bind = || {
            let socket = UdpSocket::bind("127.0.0.1:0")?;
            socket.set_nonblocking(true)?;
            Ok::<_, io::Error>(socket)
        };
        Ok(Self {
            fix: bind()?,
            sky: bind()?,
        })
    }
}

pub struct GnssSdr {
    run: Run,
    ports: Option<Ports>,
    sky: Sky,
    packet: Vec<u8>,
    bad_packets: u64,
    /// The restarts logged.
    restarts: u64,
    reported: Option<Timestamp>,
    receiver_down: AlarmCell,
}

impl GnssSdr {
    pub(crate) fn new(params: GnssSdrParams) -> Result<Self, MakeError> {
        params.validate().map_err(ParamError::Decode)?;
        Ok(Self {
            run: Run::Ready(params),
            ports: None,
            sky: Sky::default(),
            packet: vec![0; PACKET],
            bad_packets: 0,
            restarts: 0,
            reported: None,
            receiver_down: AlarmCell::default(),
        })
    }

    /// Starts GNSS-SDR on the first cycle, so that a build does not.
    fn start(&mut self, log: &mut Log) {
        let Run::Ready(params) = &self.run else {
            return;
        };
        self.run = match self.launch(&params.clone()) {
            Ok(runner) => Run::Running(runner),
            Err(why) => {
                log.fault("receiver_down", why.clone());
                Run::Failed(why)
            }
        };
    }

    fn launch(&mut self, params: &GnssSdrParams) -> Result<Runner, String> {
        let ports = Ports::bind().map_err(|error| format!("no port for GNSS-SDR: {error}"))?;
        let port = |socket: &UdpSocket| socket.local_addr().map(|address| address.port());
        let fix = port(&ports.fix).map_err(|error| error.to_string())?;
        let sky = port(&ports.sky).map_err(|error| error.to_string())?;
        let program = Program {
            path: params.program.clone(),
            config: params.config(fix, sky)?,
        };
        let runner =
            Runner::start(program).map_err(|error| format!("GNSS-SDR could not start: {error}"))?;
        self.ports = Some(ports);
        Ok(runner)
    }

    fn feed<'a>(&mut self, blocks: impl Iterator<Item = &'a IqBlock>) {
        if let Run::Running(runner) = &mut self.run {
            blocks.for_each(|block| runner.feed(block));
        }
    }

    /// Reads what GNSS-SDR has said of the satellites.
    fn hear(&mut self, now: Timestamp) {
        let Some(ports) = &self.ports else {
            return;
        };
        for _ in 0..MOST_PACKETS {
            let Ok(length) = ports.sky.recv(&mut self.packet) else {
                break;
            };
            let packet = self.packet.get(..length).unwrap_or_default();
            if !self.sky.hear(packet, now) {
                self.bad_packets += 1;
            }
        }
        self.sky.forget(now);
    }

    /// Writes each fix GNSS-SDR has sent, and the sky with it.
    fn fix(&mut self, now: Timestamp, fixes: &mut Output<GnssFix>, sky: &mut Output<GnssSky>) {
        let Some(ports) = &self.ports else {
            return;
        };
        for _ in 0..MOST_PACKETS {
            let Ok(length) = ports.fix.recv(&mut self.packet) else {
                break;
            };
            let packet = self.packet.get(..length).unwrap_or_default();
            match packets::fix(packet, now) {
                Some(fix) => {
                    let _ = fixes.write(&fix);
                    write_sky(&self.sky, now, sky);
                }
                None => self.bad_packets += 1,
            }
        }
    }

    fn status(&self) -> RunnerStatus {
        match &self.run {
            Run::Running(runner) => runner.status(),
            Run::Ready(_) | Run::Failed(_) => RunnerStatus::default(),
        }
    }

    /// Writes the status and tracked sky ten times a second.
    fn report(
        &mut self,
        now: Timestamp,
        out: &mut Output<GnssSdrStatus>,
        sky: &mut Output<GnssSky>,
    ) {
        let due = self
            .reported
            .is_none_or(|last| now.0 < last.0 || now.0.saturating_sub(last.0) >= REPORT_PERIOD);
        if !due {
            return;
        }
        self.reported = Some(now);
        let status = self.status();
        let seconds = |samples: u64| samples as f64 / SAMPLE_RATE as f64;
        let _ = out.write(&GnssSdrStatus {
            timestamp: now,
            running: status.running.into(),
            fed: seconds(status.fed),
            zeros: seconds(status.zeros),
            dropped: status.dropped,
            restarts: status.restarts,
            bad_packets: self.bad_packets,
        });
        if self.sky.gps().len() > 0 || self.sky.others() > 0 {
            write_sky(&self.sky, now, sky);
        }
    }

    fn check(&mut self, alarms: &mut Alarms, log: &mut Log) {
        let status = self.status();
        if status.restarts > self.restarts {
            self.restarts = status.restarts;
            let why = status.why.as_deref().unwrap_or("it stopped");
            log.warn(format!("GNSS-SDR was started again: {why}"));
        }
        let down = match &self.run {
            Run::Failed(why) => Some(why.as_str()),
            Run::Running(_) if !status.running => status.why.as_deref(),
            Run::Running(_) | Run::Ready(_) => None,
        };
        alarms.check_with(
            &mut self.receiver_down,
            &RECEIVER_DOWN,
            down.is_some(),
            |m| write!(m, "{}", down.unwrap_or_default()),
        );
    }
}

fn write_sky(heard: &Sky, now: Timestamp, out: &mut Output<GnssSky>) {
    let fixed = GnssSky {
        timestamp: now,
        others: heard.others(),
        gps: FrameMap::EMPTY,
    };
    let _ = out.write_with(&fixed, |w| {
        w.map(
            |f| &f.gps,
            heard.gps().len(),
            |m| {
                for (prn, satellite) in heard.gps() {
                    m.insert(prn, &satellite)?;
                }
                Ok(())
            },
        )
    });
}

#[system]
/// Hears what a radio heard with GNSS-SDR, and writes its fixes and the
/// satellites it tracks. Samples that went missing are given it as zeros,
/// and it is started again if it exits or falls a second behind.
#[allow(clippy::too_many_arguments)]
pub fn gnss_sdr(
    #[state] s: &mut GnssSdr,
    now: Timestamp,
    received: &mut Input<IqBlock>,
    gnss_fix: &mut Output<GnssFix>,
    gnss_sky: &mut Output<GnssSky>,
    receiver_status: &mut Output<GnssSdrStatus>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    s.start(log);
    s.feed(received.drain().flatten());
    s.hear(now);
    s.fix(now, gnss_fix, gnss_sky);
    s.report(now, receiver_status, gnss_sky);
    s.check(alarms, log);
}
