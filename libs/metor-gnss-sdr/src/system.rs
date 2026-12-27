//! The `gnss_sdr` FSW system and its status telemetry frame.

use std::fmt;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, UdpSocket};

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, Frame, Input, Log, MakeError, Output, ParamError, Timestamp,
    system,
};
use metor_gnss_contracts::{GnssFix, GnssSky};
use metor_sdr::SAMPLE_RATE_HZ;
use metor_sdr_contracts::IqBlock;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::packets::{MonitorPvt, Sky};
use crate::params::{GnssSdrParams, UdpPorts};
use crate::runner::{Program, Runner, RunnerStatus};

/// Alarm raised while GNSS-SDR is not running (exited, fell behind, or failed to start).
const RECEIVER_DOWN: AlarmSpec = AlarmSpec::warning("receiver_down");
/// Status reporting cadence in microseconds (10 Hz).
const REPORT_PERIOD_US: i64 = 100_000;
/// Maximum UDP datagram buffer size in bytes.
const MAX_PACKET_BYTES: usize = 65_536;
/// Maximum datagrams drained from one UDP socket per cycle to bound loop latency.
const MAX_PACKETS_PER_CYCLE: usize = 1_000;

/// Health and sample-flow telemetry for the `gnss_sdr` receiver process.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[frame(name = "gnss_sdr_status")]
pub struct GnssSdrStatus {
    /// Host timestamp when this status frame was recorded.
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `1` while the GNSS-SDR process is running and accepting samples, `0` otherwise.
    pub running: u64,
    /// Total duration of samples fed to GNSS-SDR, including zero-filled gaps, in seconds.
    #[fsw(unit = "s")]
    pub fed: f64,
    /// Duration of zero samples inserted to pad missing radio blocks, in seconds.
    #[fsw(unit = "s")]
    pub zeros: f64,
    /// Number of radio blocks dropped because GNSS-SDR was behind or restarting.
    pub dropped: u64,
    /// Number of times GNSS-SDR has been restarted.
    pub restarts: u64,
    /// Number of UDP telemetry packets from GNSS-SDR that failed to decode.
    pub bad_packets: u64,
}

impl GnssSdrStatus {
    /// Returns `true` if GNSS-SDR is currently running.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.running != 0
    }
}

/// Lifecycle state of the managed GNSS-SDR subprocess.
#[derive(Debug)]
enum ReceiverLifecycle {
    Ready(GnssSdrParams),
    Running(Runner),
    Failed(String),
}

/// Non-blocking localhost UDP sockets receiving GNSS-SDR fix and sky telemetry.
#[derive(Debug)]
struct TelemetrySockets {
    fix: UdpSocket,
    sky: UdpSocket,
}

impl TelemetrySockets {
    fn bind() -> io::Result<Self> {
        let bind_socket = || {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
            socket.set_nonblocking(true)?;
            Ok::<_, io::Error>(socket)
        };
        Ok(Self {
            fix: bind_socket()?,
            sky: bind_socket()?,
        })
    }

    fn udp_ports(&self) -> io::Result<UdpPorts> {
        Ok(UdpPorts {
            fix: self.fix.local_addr()?.port(),
            sky: self.sky.local_addr()?.port(),
        })
    }
}

/// Stateful `gnss_sdr` FSW system that supervises a GNSS-SDR child process and
/// translates its UDP protobuf streams into [`GnssFix`] and [`GnssSky`] frames.
pub struct GnssSdr {
    lifecycle: ReceiverLifecycle,
    sockets: Option<TelemetrySockets>,
    sky: Sky,
    packet_buf: Box<[u8]>,
    bad_packets: u64,
    /// Number of restarts already emitted to the log.
    logged_restarts: u64,
    last_reported: Option<Timestamp>,
    receiver_down: AlarmCell,
}

impl fmt::Debug for GnssSdr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GnssSdr")
            .field("lifecycle", &self.lifecycle)
            .field("sockets", &self.sockets)
            .field("bad_packets", &self.bad_packets)
            .field("logged_restarts", &self.logged_restarts)
            .field("last_reported", &self.last_reported)
            .finish_non_exhaustive()
    }
}

impl GnssSdr {
    pub(crate) fn new(params: GnssSdrParams) -> Result<Self, MakeError> {
        params
            .validate()
            .map_err(|error| ParamError::Decode(error.to_string()))?;
        Ok(Self {
            lifecycle: ReceiverLifecycle::Ready(params),
            sockets: None,
            sky: Sky::new(),
            packet_buf: vec![0; MAX_PACKET_BYTES].into_boxed_slice(),
            bad_packets: 0,
            logged_restarts: 0,
            last_reported: None,
            receiver_down: AlarmCell::default(),
        })
    }

    /// Starts GNSS-SDR on the first cycle so system construction remains side-effect free.
    fn ensure_started(&mut self, log: &mut Log) {
        let ReceiverLifecycle::Ready(params) = &self.lifecycle else {
            return;
        };
        match Self::launch(params) {
            Ok((runner, sockets)) => {
                self.sockets = Some(sockets);
                self.lifecycle = ReceiverLifecycle::Running(runner);
            }
            Err(reason) => {
                log.fault("receiver_down", reason.clone());
                self.lifecycle = ReceiverLifecycle::Failed(reason);
            }
        }
    }

    fn launch(params: &GnssSdrParams) -> Result<(Runner, TelemetrySockets), String> {
        let sockets =
            TelemetrySockets::bind().map_err(|error| format!("no port for GNSS-SDR: {error}"))?;
        let ports = sockets.udp_ports().map_err(|error| error.to_string())?;
        let program = Program {
            path: params.program.clone(),
            config: params
                .render_config(ports)
                .map_err(|error| error.to_string())?,
        };
        let runner =
            Runner::start(program).map_err(|error| format!("GNSS-SDR could not start: {error}"))?;
        Ok((runner, sockets))
    }

    fn feed<'a>(&mut self, blocks: impl Iterator<Item = &'a IqBlock>) {
        if let ReceiverLifecycle::Running(runner) = &mut self.lifecycle {
            for block in blocks {
                runner.feed(block);
            }
        }
    }

    /// Reads pending observable packets from GNSS-SDR and updates tracked satellites.
    fn poll_sky_packets(&mut self, now: Timestamp) {
        let Some(sockets) = &self.sockets else {
            return;
        };
        for _ in 0..MAX_PACKETS_PER_CYCLE {
            let length = match sockets.sky.recv(&mut self.packet_buf) {
                Ok(length) => length,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.bad_packets += 1;
                    break;
                }
            };
            if self.sky.ingest(&self.packet_buf[..length], now).is_err() {
                self.bad_packets += 1;
            }
        }
        self.sky.prune_stale(now);
    }

    /// Reads pending PVT packets from GNSS-SDR and emits [`GnssFix`] + [`GnssSky`] frames.
    fn poll_fix_packets(
        &mut self,
        now: Timestamp,
        fixes: &mut Output<GnssFix>,
        sky: &mut Output<GnssSky>,
    ) {
        let Some(sockets) = &self.sockets else {
            return;
        };
        for _ in 0..MAX_PACKETS_PER_CYCLE {
            let length = match sockets.fix.recv(&mut self.packet_buf) {
                Ok(length) => length,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.bad_packets += 1;
                    break;
                }
            };
            match MonitorPvt::decode_fix(&self.packet_buf[..length], now) {
                Ok(fix) => {
                    let _ = fixes.write(&fix);
                    self.sky.write_frame(now, sky);
                }
                Err(_) => self.bad_packets += 1,
            }
        }
    }

    fn runner_status(&self) -> RunnerStatus {
        match &self.lifecycle {
            ReceiverLifecycle::Running(runner) => runner.status(),
            ReceiverLifecycle::Ready(_) | ReceiverLifecycle::Failed(_) => RunnerStatus::default(),
        }
    }

    /// Publishes [`GnssSdrStatus`] (and non-empty [`GnssSky`]) at 10 Hz.
    fn report(
        &mut self,
        now: Timestamp,
        out: &mut Output<GnssSdrStatus>,
        sky: &mut Output<GnssSky>,
    ) {
        let due = self
            .last_reported
            .is_none_or(|last| now.0 < last.0 || now.0.saturating_sub(last.0) >= REPORT_PERIOD_US);
        if !due {
            return;
        }
        self.last_reported = Some(now);
        let status = self.runner_status();
        let samples_to_seconds = |samples: u64| samples as f64 / SAMPLE_RATE_HZ as f64;
        let _ = out.write(&GnssSdrStatus {
            timestamp: now,
            running: u64::from(status.running),
            fed: samples_to_seconds(status.fed_samples),
            zeros: samples_to_seconds(status.zero_samples),
            dropped: status.dropped_blocks,
            restarts: status.restarts,
            bad_packets: self.bad_packets,
        });
        if !self.sky.is_empty() {
            self.sky.write_frame(now, sky);
        }
    }

    fn update_alarms(&mut self, alarms: &mut Alarms, log: &mut Log) {
        let status = self.runner_status();
        if status.restarts > self.logged_restarts {
            self.logged_restarts = status.restarts;
            let reason = status.stop_reason.as_deref().unwrap_or("it stopped");
            log.warn(format!("GNSS-SDR was started again: {reason}"));
        }
        let down_reason = match &self.lifecycle {
            ReceiverLifecycle::Failed(reason) => Some(reason.as_str()),
            ReceiverLifecycle::Running(_) if !status.running => status.stop_reason.as_deref(),
            ReceiverLifecycle::Running(_) | ReceiverLifecycle::Ready(_) => None,
        };
        alarms.check_with(
            &mut self.receiver_down,
            &RECEIVER_DOWN,
            down_reason.is_some(),
            |m| write!(m, "{}", down_reason.unwrap_or_default()),
        );
    }
}

#[system]
/// Feeds received IQ sample blocks into GNSS-SDR and publishes its navigation
/// fixes and tracked satellites. Short gaps are padded with zeros; process
/// exits or falling more than a second behind trigger an automatic restart.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gnss_sdr(
    #[state] state: &mut GnssSdr,
    now: Timestamp,
    received: &mut Input<IqBlock>,
    gnss_fix: &mut Output<GnssFix>,
    gnss_sky: &mut Output<GnssSky>,
    receiver_status: &mut Output<GnssSdrStatus>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    state.ensure_started(log);
    state.feed(received.drain().flatten());
    state.poll_sky_packets(now);
    state.poll_fix_packets(now, gnss_fix, gnss_sky);
    state.report(now, receiver_status, gnss_sky);
    state.update_alarms(alarms, log);
}
