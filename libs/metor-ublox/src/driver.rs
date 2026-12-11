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
    #[error("only part of a message was sent")]
    Partial,
    #[error("the send buffer is taken")]
    NoBuffer,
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
                let (read, written) = future::zip(reading, writing).await;
                let Some(written) = written else {
                    return Err(SeqError::Failed("the send buffer is lost".into()));
                };
                (rx, tx) = (read, written);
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
    let mut heard = seq.now();
    loop {
        let (read, back) = port.read(rx).await;
        rx = back;
        match read {
            Ok(0) if seconds(heard, seq.now()) > quiet.as_secs_f64() => {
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

fn seconds(from: Timestamp, to: Timestamp) -> f64 {
    (to.0 - from.0) as f64 * 1e-6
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
        let heard = satellites(payload);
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
    tx: Buf,
    settings: &Settings,
    link: &Link,
) -> Option<Buf> {
    let mut sender = Sender { port, tx: Some(tx) };
    while !link.lost.get() {
        match sender.try_set_up(seq, settings, link).await {
            Ok(()) => {
                link.ready.set(true);
                break;
            }
            Err(error) => Log.fault("ublox_setup", error.to_string()),
        }
        let _ = seq.wait_for(RETRY, || link.lost.get()).await;
    }
    sender.tx
}

struct Sender<'a> {
    port: &'a Handle<Uart>,
    /// Absent only while it is being written.
    tx: Option<Buf>,
}

impl Sender<'_> {
    async fn try_set_up(
        &mut self,
        seq: &Seq<'_>,
        settings: &Settings,
        link: &Link,
    ) -> Result<(), SetupError> {
        for message in &settings.answered {
            self.ask(seq, message, link).await?;
            self.pause(seq, SETTLE, link).await?;
        }
        if let Some(restart) = &settings.restart {
            self.send(restart).await?;
            self.pause(seq, SETTLE, link).await?;
        }
        Ok(())
    }

    /// Sends a message, and waits for the receiver to agree to it.
    async fn ask(&mut self, seq: &Seq<'_>, message: &[u8], link: &Link) -> Result<(), SetupError> {
        link.answer.set(None);
        self.send(message).await?;
        let answered = || link.lost.get() || link.answer.get().is_some();
        let _ = seq.wait_for(ANSWER, answered).await;
        match link.answer.get() {
            Some(true) => Ok(()),
            Some(false) => Err(SetupError::Refused),
            None if link.lost.get() => Err(SetupError::Lost),
            None => Err(SetupError::NoAnswer),
        }
    }

    async fn pause(&self, seq: &Seq<'_>, time: Duration, link: &Link) -> Result<(), SetupError> {
        let _ = seq.wait_for(time, || link.lost.get()).await;
        if link.lost.get() {
            return Err(SetupError::Lost);
        }
        Ok(())
    }

    async fn send(&mut self, message: &[u8]) -> Result<(), SetupError> {
        let mut tx = self.tx.take().ok_or(SetupError::NoBuffer)?;
        tx.fill(message);
        let (sent, tx) = self.port.write(tx).await;
        self.tx = Some(tx);
        if sent? < message.len() {
            return Err(SetupError::Partial);
        }
        Ok(())
    }
}
