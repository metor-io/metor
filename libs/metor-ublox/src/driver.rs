//! The `ublox` FSW sequence driver.

use std::cell::Cell;
use std::fmt;
use std::time::Duration;

use futures_lite::future;
use metor_fsw_3::io::{Backoff, Buf, Cap, Handle, IoError, Uart};
use metor_fsw_3::{
    FrameMap, IoInit, Log, MakeError, Output, ParamError, Seq, SeqError, Timestamp, sequence,
};
use metor_gnss_contracts::{GnssFix, GnssSatellite, GnssSky};

use crate::nav::{NavSat, Pvt};
use crate::settings::{Settings, UbloxParams};
use crate::ubx::{Ack, Deframer, MAX_PUSH_LEN, Message, MessageId};

/// Maximum time to wait for a `UBX-ACK-ACK`/`NAK` response.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(1);
/// Settling delay after applying constellation changes or issuing a cold start.
const SETTLE_DELAY: Duration = Duration::from_millis(500);
/// Minimum silence duration before a connected receiver is declared lost.
const MIN_QUIET_TIMEOUT: Duration = Duration::from_secs(3);
/// Delay before retrying receiver configuration after a setup failure.
const RETRY_DELAY: Duration = Duration::from_secs(5);

/// Stateful driver for the `ublox` sequence.
pub(crate) struct Ublox {
    settings: Settings,
    quiet_timeout: Duration,
    deframer: Deframer,
    rx: Option<Buf>,
    tx: Option<Buf>,
}

impl fmt::Debug for Ublox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ublox")
            .field("settings", &self.settings)
            .field("quiet_timeout", &self.quiet_timeout)
            .field("deframer", &self.deframer)
            .finish_non_exhaustive()
    }
}

impl Ublox {
    pub(crate) fn new(params: UbloxParams, io: &mut IoInit) -> Result<Self, MakeError> {
        let settings = Settings::from_params(&params)
            .map_err(|error| ParamError::Decode(error.to_string()))?;
        Ok(Self {
            quiet_timeout: MIN_QUIET_TIMEOUT
                .max(3 * Duration::from_millis(params.period_ms.into())),
            deframer: Deframer::new(),
            rx: Some(io.alloc(MAX_PUSH_LEN)?),
            tx: Some(io.alloc(settings.max_message_len())?),
            settings,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AckStatus {
    #[default]
    Pending,
    Accepted,
    Refused,
}

/// Shared coordination flags between the concurrent read and setup tasks on an
/// open UART connection.
#[derive(Debug, Default)]
struct Link {
    ack: Cell<AckStatus>,
    ready: Cell<bool>,
    lost: Cell<bool>,
}

impl Link {
    fn reset_ack(&self) {
        self.ack.set(AckStatus::Pending);
    }

    fn record_ack(&self, ack: Ack) {
        if ack.target() == MessageId::CFG_VALSET {
            self.ack.set(match ack {
                Ack::Ack(_) => AckStatus::Accepted,
                Ack::Nak(_) => AckStatus::Refused,
            });
        }
    }

    fn ack_status(&self) -> AckStatus {
        self.ack.get()
    }

    fn mark_ready(&self) {
        self.ready.set(true);
    }

    fn is_ready(&self) -> bool {
        self.ready.get()
    }

    fn mark_lost(&self) {
        self.lost.set(true);
    }

    fn is_lost(&self) -> bool {
        self.lost.get()
    }
}

#[derive(Debug, thiserror::Error)]
enum SetupError {
    #[error("the receiver did not answer")]
    NoAnswer,
    #[error("the receiver refused a setting")]
    Refused,
    #[error("the port is lost")]
    Lost,
    #[error("the port took zero bytes")]
    ZeroWrite,
    #[error(transparent)]
    Io(#[from] IoError),
}

#[sequence]
/// Configures a u-blox receiver over UART and publishes its navigation fixes
/// and tracked satellites. Automatically reconnects and reconfigures if the
/// port is lost.
pub(crate) async fn ublox(
    #[state] state: &mut Ublox,
    seq: &Seq,
    uart: &Cap<Uart>,
    gnss_fix: &mut Output<GnssFix>,
    gnss_sky: &mut Output<GnssSky>,
) -> Result<(), SeqError> {
    let (Some(mut rx), Some(mut tx)) = (state.rx.take(), state.tx.take()) else {
        return Err(SeqError::Failed("the driver's buffers are taken".into()));
    };
    let mut outputs = Outputs { gnss_fix, gnss_sky };
    let mut backoff = Backoff::doubling();
    loop {
        match uart.connect().await {
            Ok(port) => {
                let link = Link::default();
                state.deframer.clear();
                let reader = PortReader {
                    seq,
                    port: &port,
                    rx,
                    deframer: &mut state.deframer,
                    outputs: &mut outputs,
                    link: &link,
                    quiet_timeout: state.quiet_timeout,
                };
                let writer = SetupWriter {
                    seq,
                    port: &port,
                    tx: Some(tx),
                    settings: &state.settings,
                    link: &link,
                };
                (rx, tx) = future::zip(reader.run(), writer.run()).await;
                if link.is_ready() {
                    backoff.reset();
                }
                let _ = port.close().await;
            }
            Err(error) => Log.fault("ublox_connect", error),
        }
        let _ = uart.timeout(backoff.next_wait()).await;
    }
}

struct PortReader<'a, 's, 'o> {
    seq: &'a Seq<'s>,
    port: &'a Handle<Uart>,
    rx: Buf,
    deframer: &'a mut Deframer,
    outputs: &'a mut Outputs<'o>,
    link: &'a Link,
    quiet_timeout: Duration,
}

impl PortReader<'_, '_, '_> {
    /// Reads until the port is lost or silent past `quiet_timeout`.
    async fn run(mut self) -> Buf {
        let quiet_us = i64::try_from(self.quiet_timeout.as_micros()).unwrap_or(i64::MAX);
        let mut last_heard = self.seq.now();
        loop {
            let (read, back) = self.port.read(self.rx).await;
            self.rx = back;
            let is_quiet = self.seq.now().0.saturating_sub(last_heard.0) > quiet_us;
            match read {
                Ok(0) if is_quiet => {
                    Log.fault("ublox_quiet", "the receiver has gone quiet");
                    break;
                }
                Ok(0) => {
                    self.seq.next_cycle().await;
                }
                Ok(_) => {
                    last_heard = self.seq.now();
                    let _ = self.deframer.push(&self.rx);
                }
                Err(error) if error.is_lost() => {
                    Log.fault("ublox_lost", error);
                    break;
                }
                Err(error) => {
                    Log.fault("ublox_read", error);
                    if is_quiet {
                        break;
                    }
                    self.seq.next_cycle().await;
                }
            }
            while let Some(message) = self.deframer.next_message() {
                self.outputs
                    .handle_message(self.link, &message, self.seq.now());
            }
        }
        self.link.mark_lost();
        self.rx
    }
}

struct Outputs<'a> {
    gnss_fix: &'a mut Output<GnssFix>,
    gnss_sky: &'a mut Output<GnssSky>,
}

impl Outputs<'_> {
    /// Processes one deframed UBX message. Fixes emitted before configuration
    /// completes are discarded so stale sky state is never published.
    fn handle_message(&mut self, link: &Link, message: &Message<'_>, now: Timestamp) {
        if let Some(ack) = message.as_ack() {
            link.record_ack(ack);
        }
        if !link.is_ready() {
            return;
        }
        match message.id {
            MessageId::NAV_PVT => self.write_fix(message.payload, now),
            MessageId::NAV_SAT => self.write_sky(message.payload, now),
            _ => {}
        }
    }
    fn write_fix(&mut self, payload: &[u8], now: Timestamp) {
        if let Ok(pvt) = Pvt::decode(payload) {
            let _ = self.gnss_fix.write(&pvt.to_gnss_fix(now));
        }
    }

    fn write_sky(&mut self, payload: &[u8], now: Timestamp) {
        let Ok(satellites) = NavSat::decode(payload) else {
            return;
        };
        let mut gps_sats = Vec::new();
        let mut other_count = 0u64;
        for satellite in satellites.filter(|sat| sat.cn0_db_hz > 0) {
            if satellite.is_gps() {
                gps_sats.push((satellite.sv_id, GnssSatellite::from(satellite)));
            } else {
                other_count += 1;
            }
        }
        let fixed = GnssSky {
            timestamp: now,
            others: other_count,
            gps: FrameMap::EMPTY,
        };
        let _ = self.gnss_sky.write_with(&fixed, |w| {
            w.map(
                |f| &f.gps,
                gps_sats.len(),
                |m| {
                    for (prn, satellite) in &gps_sats {
                        m.insert(*prn, satellite)?;
                    }
                    Ok(())
                },
            )
        });
    }
}

struct SetupWriter<'a, 's> {
    seq: &'a Seq<'s>,
    port: &'a Handle<Uart>,
    tx: Option<Buf>,
    settings: &'a Settings,
    link: &'a Link,
}

impl SetupWriter<'_, '_> {
    /// Applies receiver settings, retrying until configuration succeeds or the
    /// port is lost.
    async fn run(mut self) -> Buf {
        while !self.link.is_lost() {
            match self.apply_settings().await {
                Ok(()) => {
                    self.link.mark_ready();
                    break;
                }
                Err(SetupError::Lost) => break,
                Err(error) if !self.link.is_lost() => Log.fault("ublox_setup", error.to_string()),
                Err(_) => break,
            }
            let _ = self.seq.wait_for(RETRY_DELAY, || self.link.is_lost()).await;
        }
        self.tx.expect("TX buffer is always restored after write")
    }

    async fn apply_settings(&mut self) -> Result<(), SetupError> {
        for message in &self.settings.answered {
            self.send_and_await_ack(message).await?;
            self.wait_or_lost(SETTLE_DELAY).await?;
        }
        if let Some(restart) = &self.settings.restart {
            self.write_all(restart).await?;
            self.wait_or_lost(SETTLE_DELAY).await?;
        }
        Ok(())
    }

    /// Transmits `message` and waits for an `ACK`/`NAK` response.
    async fn send_and_await_ack(&mut self, message: &[u8]) -> Result<(), SetupError> {
        self.link.reset_ack();
        self.write_all(message).await?;
        let answered = || self.link.is_lost() || self.link.ack_status() != AckStatus::Pending;
        let _ = self.seq.wait_for(ANSWER_TIMEOUT, answered).await;
        match self.link.ack_status() {
            AckStatus::Accepted => Ok(()),
            AckStatus::Refused => Err(SetupError::Refused),
            AckStatus::Pending if self.link.is_lost() => Err(SetupError::Lost),
            AckStatus::Pending => Err(SetupError::NoAnswer),
        }
    }

    async fn wait_or_lost(&self, duration: Duration) -> Result<(), SetupError> {
        let _ = self.seq.wait_for(duration, || self.link.is_lost()).await;
        if self.link.is_lost() {
            return Err(SetupError::Lost);
        }
        Ok(())
    }

    /// Writes every byte of `message`, canceling cleanly if the port is lost.
    async fn write_all(&mut self, mut remaining: &[u8]) -> Result<(), SetupError> {
        while !remaining.is_empty() {
            let mut tx = self.tx.take().expect("TX buffer present before write");
            tx.fill(remaining);
            let mut pending = self.port.write(tx);
            let (sent, back) = loop {
                if let Some(done) = pending.poll() {
                    break done;
                }
                if self.link.is_lost() {
                    pending.cancel();
                }
                self.seq.next_cycle().await;
            };
            self.tx = Some(back);
            match sent {
                Ok(0) => return Err(SetupError::ZeroWrite),
                Ok(n) => remaining = &remaining[n.min(remaining.len())..],
                Err(_) if self.link.is_lost() => return Err(SetupError::Lost),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}
