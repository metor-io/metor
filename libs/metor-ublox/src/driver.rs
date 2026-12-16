//! The `ublox` sequence.

use std::cell::Cell;
use std::time::Duration;

use futures_lite::future;
use metor_fsw_3::io::{Backoff, Buf, Cap, Handle, IoError, Uart};
use metor_fsw_3::{
    FrameMap, IoInit, Log, MakeError, Output, ParamError, Seq, SeqError, Timestamp, sequence,
};

use metor_gnss_contracts::{GnssFix, GnssSky};

use crate::frames::{self, fix};
use crate::nav::{Pvt, satellites};
use crate::settings::{Settings, UbloxParams};
use crate::ubx::{ACK, CFG_VALSET, Deframer, MAX_PUSH, Message, NAV_PVT, NAV_SAT};

/// How long the receiver has to answer.
const ANSWER: Duration = Duration::from_secs(1);
/// How long it needs after changing constellations.
const SETTLE: Duration = Duration::from_millis(500);
/// The least time a connected receiver must be silent for to be lost.
const QUIET: Duration = Duration::from_secs(3);
/// How long to wait before setting it up again.
const RETRY: Duration = Duration::from_secs(5);

pub struct Ublox {
    settings: Settings,
    quiet: Duration,
    deframer: Deframer,
    rx: Option<Buf>,
    tx: Option<Buf>,
}

impl Ublox {
    pub(crate) fn new(params: UbloxParams, io: &mut IoInit) -> Result<Self, MakeError> {
        let settings = Settings::new(&params).map_err(ParamError::Decode)?;
        Ok(Self {
            quiet: QUIET.max(3 * Duration::from_millis(params.period_ms.into())),
            deframer: Deframer::default(),
            rx: Some(io.alloc(MAX_PUSH)?),
            tx: Some(io.alloc(settings.longest())?),
            settings,
        })
    }
}

/// What the two halves of a connection tell each other.
#[derive(Default)]
struct Link {
    /// The receiver's last answer, and whether it agreed.
    answer: Cell<Option<bool>>,
    /// The receiver is set up.
    ready: Cell<bool>,
    lost: Cell<bool>,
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
/// Sets the receiver up, then writes each fix and the satellites it hears. A
/// lost port is connected and set up again.
pub async fn ublox(
    #[state] s: &mut Ublox,
    seq: &Seq,
    uart: &Cap<Uart>,
    gnss_fix: &mut Output<GnssFix>,
    gnss_sky: &mut Output<GnssSky>,
) -> Result<(), SeqError> {
    let (Some(mut rx), Some(mut tx)) = (s.rx.take(), s.tx.take()) else {
        return Err(SeqError::Failed("the driver's buffers are taken".into()));
    };
    let mut out = Outputs { gnss_fix, gnss_sky };
    let mut backoff = Backoff::doubling();
    loop {
        match uart.connect().await {
            Ok(port) => {
                let link = Link::default();
                s.deframer.clear();
                let reading = read(seq, &port, rx, &mut s.deframer, &mut out, &link, s.quiet);
                let writing = set_up(seq, &port, tx, &s.settings, &link);
                (rx, tx) = future::zip(reading, writing).await;
                if link.ready.get() {
                    backoff.reset();
                }
                let _ = port.close().await;
            }
            Err(error) => Log.fault("ublox_connect", error),
        }
        let _ = uart.timeout(backoff.next_wait()).await;
    }
}

/// Reads until the port is lost. An idle port may read as empty, and so may an
/// unplugged one, so it is lost once it is `quiet` for so long.
async fn read(
    seq: &Seq<'_>,
    port: &Handle<Uart>,
    mut rx: Buf,
    deframer: &mut Deframer,
    out: &mut Outputs<'_>,
    link: &Link,
    quiet: Duration,
) -> Buf {
    let quiet_us = i64::try_from(quiet.as_micros()).unwrap_or(i64::MAX);
    let mut heard = seq.now();
    loop {
        let (read, back) = port.read(rx).await;
        rx = back;
        let is_quiet = seq.now().0.saturating_sub(heard.0) > quiet_us;
        match read {
            Ok(0) if is_quiet => {
                Log.fault("ublox_quiet", "the receiver has gone quiet");
                break;
            }
            Ok(0) => {
                seq.next_cycle().await;
            }
            Ok(_) => {
                heard = seq.now();
                deframer.push(&rx);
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
                seq.next_cycle().await;
            }
        }
        while let Some(message) = deframer.next_message() {
            hear(&message, seq.now(), out, link);
        }
    }
    link.lost.set(true);
    rx
}

/// Acts on a message. Fixes from before the receiver was set up are not of
/// the sky it will hear.
fn hear(message: &Message, now: Timestamp, out: &mut Outputs<'_>, link: &Link) {
    if message.answers() == Some(CFG_VALSET) {
        link.answer.set(Some(message.kind == ACK));
    }
    if !link.ready.get() {
        return;
    }
    match message.kind {
        NAV_PVT => out.write_fix(message.payload, now),
        NAV_SAT => out.write_sky(message.payload, now),
        _ => {}
    }
}

struct Outputs<'a> {
    gnss_fix: &'a mut Output<GnssFix>,
    gnss_sky: &'a mut Output<GnssSky>,
}

impl Outputs<'_> {
    fn write_fix(&mut self, payload: &[u8], now: Timestamp) {
        if let Some(pvt) = Pvt::decode(payload) {
            let _ = self.gnss_fix.write(&fix(now, &pvt));
        }
    }

    fn write_sky(&mut self, payload: &[u8], now: Timestamp) {
        let Some(heard) = satellites(payload) else {
            return;
        };
        let gps = || heard.clone().filter(|satellite| satellite.gps);
        let fixed = GnssSky {
            timestamp: now,
            others: heard.clone().filter(|satellite| !satellite.gps).count() as u64,
            gps: FrameMap::EMPTY,
        };
        let _ = self.gnss_sky.write_with(&fixed, |w| {
            w.map(
                |f| &f.gps,
                gps().count(),
                |m| {
                    for satellite in gps() {
                        m.insert(satellite.id, &frames::satellite(satellite))?;
                    }
                    Ok(())
                },
            )
        });
    }
}

/// Sets the receiver up, trying until it works or the port is lost.
async fn set_up(
    seq: &Seq<'_>,
    port: &Handle<Uart>,
    mut tx: Buf,
    settings: &Settings,
    link: &Link,
) -> Buf {
    while !link.lost.get() {
        let result;
        (result, tx) = try_set_up(seq, port, tx, settings, link).await;
        match result {
            Ok(()) => {
                link.ready.set(true);
                break;
            }
            Err(SetupError::Lost) => break,
            Err(error) if !link.lost.get() => Log.fault("ublox_setup", error.to_string()),
            Err(_) => break,
        }
        let _ = seq.wait_for(RETRY, || link.lost.get()).await;
    }
    tx
}

async fn try_set_up(
    seq: &Seq<'_>,
    port: &Handle<Uart>,
    mut tx: Buf,
    settings: &Settings,
    link: &Link,
) -> (Result<(), SetupError>, Buf) {
    for message in &settings.answered {
        let result;
        (result, tx) = ask(seq, port, tx, message, link).await;
        if let Err(error) = result {
            return (Err(error), tx);
        }
        if let Err(error) = pause(seq, SETTLE, link).await {
            return (Err(error), tx);
        }
    }
    if let Some(restart) = &settings.restart {
        let result;
        (result, tx) = send(seq, port, tx, restart, link).await;
        if let Err(error) = result {
            return (Err(error), tx);
        }
        if let Err(error) = pause(seq, SETTLE, link).await {
            return (Err(error), tx);
        }
    }
    (Ok(()), tx)
}

/// Sends a message, and waits for the receiver to agree to it.
async fn ask(
    seq: &Seq<'_>,
    port: &Handle<Uart>,
    tx: Buf,
    message: &[u8],
    link: &Link,
) -> (Result<(), SetupError>, Buf) {
    link.answer.set(None);
    let (sent, tx) = send(seq, port, tx, message, link).await;
    if let Err(error) = sent {
        return (Err(error), tx);
    }
    let answered = || link.lost.get() || link.answer.get().is_some();
    let _ = seq.wait_for(ANSWER, answered).await;
    let result = match link.answer.get() {
        Some(true) => Ok(()),
        Some(false) => Err(SetupError::Refused),
        None if link.lost.get() => Err(SetupError::Lost),
        None => Err(SetupError::NoAnswer),
    };
    (result, tx)
}

async fn pause(seq: &Seq<'_>, time: Duration, link: &Link) -> Result<(), SetupError> {
    let _ = seq.wait_for(time, || link.lost.get()).await;
    if link.lost.get() {
        return Err(SetupError::Lost);
    }
    Ok(())
}

/// Sends every byte of `message`, canceling cleanly if the port is lost.
async fn send(
    seq: &Seq<'_>,
    port: &Handle<Uart>,
    mut tx: Buf,
    mut rest: &[u8],
    link: &Link,
) -> (Result<(), SetupError>, Buf) {
    while !rest.is_empty() {
        tx.fill(rest);
        let mut pending = port.write(tx);
        let (sent, back) = loop {
            if let Some(done) = pending.poll() {
                break done;
            }
            if link.lost.get() {
                pending.cancel();
            }
            seq.next_cycle().await;
        };
        tx = back;
        match sent {
            Ok(0) => return (Err(SetupError::ZeroWrite), tx),
            Ok(n) => rest = &rest[n.min(rest.len())..],
            Err(_) if link.lost.get() => return (Err(SetupError::Lost), tx),
            Err(error) => return (Err(error.into()), tx),
        }
    }
    (Ok(()), tx)
}
