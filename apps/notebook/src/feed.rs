//! Follows message logs of a metor-db: all that is in them, in order, with no gaps or repeats,
//! over connections that drop.
//!
//! `SyncMsgs` streams what is new and `GetMsgs` gives what came before. A log's first message on
//! the stream is stored by the time it is sent, so a history asked for after it reaches it. What
//! is in both is known by its connection and number, which every message says.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use futures_lite::future::or;
use metor_proto::types::{IntoLenPacket, LenPacket, Msg, OwnedPacket, PacketId, Timestamp};
use metor_proto_stellar::Client;
use metor_proto_wkt::{
    ErrorResponse, FEATURE_MSG_SYNC, GetDbInfo, GetMsgs, MsgBatch, MsgSource, SyncMsgs,
};
use serde::{Deserialize, Serialize};
use stellarator::struc_con;
use web_time::Instant;

const RETRY_AFTER: Duration = Duration::from_secs(1);
/// How long the server may take to connect, or to stream back what was sent.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The largest body of one message: a log takes no more than 1 MiB at once.
const PART: usize = 200 << 10;
/// How much may be sent before it is heard back. A log that takes in more than 1 MiB faster than it
/// is read refuses the rest.
const WINDOW: usize = 300 << 10;
const SYNC: u8 = 1;
/// The request number of messages to logs that are only listened to. The database refuses messages
/// while someone's connection hangs, and says so under their number.
const LIVE: u8 = 2;

/// What each message holds.
#[derive(Serialize, Deserialize)]
struct Envelope<'a> {
    /// A random number for the connection it came on.
    writer: u64,
    /// Counts the connection's messages, from 1.
    number: u32,
    /// When it was sent, in microseconds since 1970. The message's own time is the database's.
    at: i64,
    /// Which part of an entry this is, and of how many.
    part: u16,
    parts: u16,
    #[serde(borrow)]
    body: &'a [u8],
}

/// One entry of a log.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Tells the connection it came on from others.
    pub writer: u64,
    pub body: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum Heard {
    Connected,
    /// The connection dropped, and is tried again.
    Lost(String),
    /// The server doesn't have what was heard before: it is another database now.
    Gone(PacketId),
    /// All of a log that wasn't heard before, or nothing for one that is only listened to. From here on, what is pushed will be heard.
    Caught(PacketId, Vec<Record>),
    New(PacketId, Record),
}

enum Ask {
    Follow { log: PacketId, hello: Vec<Vec<u8>> },
    Listen(PacketId),
    Leave(PacketId),
    Push(PacketId, Vec<u8>),
}

/// A connection to a server, for as long as this lives.
pub struct Feed {
    asks: Sender<Ask>,
    _thread: struc_con::Thread<Option<()>>,
}

impl Feed {
    pub fn new(addr: SocketAddr) -> (Self, Receiver<Heard>) {
        let (asks, asked) = async_channel::unbounded();
        let (tell, heard) = async_channel::unbounded();
        let thread = struc_con::stellar(move || run(addr, asked, tell));
        let feed = Self {
            asks,
            _thread: thread,
        };
        (feed, heard)
    }

    /// Follows a log. `hello` is written to it first on every connection.
    pub fn follow(&self, log: PacketId, hello: Vec<Vec<u8>>) {
        let _ = self.asks.try_send(Ask::Follow { log, hello });
    }

    /// Hears what others write to a log from now on, once something written here has come back.
    /// What is written to it may be lost, and nothing waits for it.
    pub fn listen(&self, log: PacketId) {
        let _ = self.asks.try_send(Ask::Listen(log));
    }

    pub fn leave(&self, log: PacketId) {
        let _ = self.asks.try_send(Ask::Leave(log));
    }

    /// Adds an entry to a log that is followed. It is lost if the connection is, so what matters is to be sent
    /// again if it isn't heard.
    pub fn push(&self, log: PacketId, body: Vec<u8>) {
        let _ = self.asks.try_send(Ask::Push(log, body));
    }
}

/// How far a log has been read on this connection.
enum Stage {
    /// Nothing came yet.
    Waiting,
    /// Its history was asked for, and these came since.
    Reading(Vec<Vec<u8>>),
    Caught,
}

struct Followed {
    /// Whether only what is new matters.
    live: bool,
    hello: Vec<Vec<u8>>,
    stage: Stage,
    /// The last message heard from each connection.
    seen: HashMap<u64, u32>,
    /// The parts so far of the entry each connection is sending.
    parts: HashMap<u64, Vec<u8>>,
}

impl Followed {
    fn new(live: bool, hello: Vec<Vec<u8>>) -> Self {
        Self {
            live,
            hello,
            stage: Stage::Waiting,
            seen: HashMap::new(),
            parts: HashMap::new(),
        }
    }

    /// Reads a message. Returns the entry it completes, if it is new.
    fn take(&mut self, message: &[u8]) -> Option<Record> {
        let envelope: Envelope = postcard::from_bytes(message).ok()?;
        let writer = envelope.writer;
        let seen = self.seen.entry(writer).or_default();
        if envelope.number <= *seen {
            return None;
        }
        let follows = envelope.number == *seen + 1;
        *seen = envelope.number;
        if envelope.part == 0 {
            self.parts.insert(writer, Vec::new());
        } else if !follows {
            self.parts.remove(&writer);
        }
        self.parts
            .get_mut(&writer)?
            .extend_from_slice(envelope.body);
        if envelope.part + 1 < envelope.parts {
            return None;
        }
        let body = self.parts.remove(&writer)?;
        Some(Record { writer, body })
    }
}

type Logs = HashMap<PacketId, Followed>;

async fn run(addr: SocketAddr, asks: Receiver<Ask>, tell: Sender<Heard>) {
    let mut logs = Logs::new();
    loop {
        let Err(err) = connection(addr, &asks, &tell, &mut logs).await else {
            return;
        };
        if tell.send(Heard::Lost(err)).await.is_err() {
            return;
        }
        let wait = async {
            stellarator::sleep(RETRY_AFTER).await;
            true
        };
        let listen = async {
            while let Ok(ask) = asks.recv().await {
                note(&mut logs, &ask);
            }
            false
        };
        if !or(wait, listen).await {
            return;
        }
    }
}

/// Keeps which logs are followed.
fn note(logs: &mut Logs, ask: &Ask) {
    match ask {
        Ask::Follow { log, hello } => {
            logs.insert(*log, Followed::new(false, hello.clone()));
        }
        Ask::Listen(log) => {
            logs.insert(*log, Followed::new(true, Vec::new()));
        }
        Ask::Leave(log) => drop(logs.remove(log)),
        Ask::Push(..) => {}
    }
}

/// Serves one connection. Returns once nobody asks any more.
async fn connection(
    addr: SocketAddr,
    asks: &Receiver<Ask>,
    tell: &Sender<Heard>,
    logs: &mut Logs,
) -> Result<(), String> {
    let connect = async {
        let mut client = Client::connect(addr).await.map_err(said)?;
        let info = client.request(&GetDbInfo).await.map_err(said)?;
        if info.features & FEATURE_MSG_SYNC == 0 {
            return Err("its metor-db is too old to share notebooks".to_string());
        }
        Ok((client, info.last_updated))
    };
    let late = async {
        stellarator::sleep(TIMEOUT).await;
        Err("no answer".to_string())
    };
    let (client, newest) = or(connect, late).await?;
    let Client { tx, mut rx, .. } = client;
    let (out, outgoing) = async_channel::unbounded();
    let (freed, room) = async_channel::unbounded();
    let line = Line {
        writer: fastrand::u64(..),
        // Messages move the database's newest time, which others take for now. A recording's
        // stays where it is.
        time: newest.unwrap_or_else(Timestamp::now),
        out,
        logs: RefCell::new(logs),
        sent: RefCell::default(),
        unheard: RefCell::default(),
        freed,
        asked: RefCell::default(),
        requests: Cell::new(LIVE),
        alive: Cell::new(Instant::now()),
    };
    line.ask(
        (&SyncMsgs {
            source: MsgSource::Storage,
        })
            .with_request_id(SYNC),
    );
    let followed: Vec<PacketId> = line.logs.borrow().keys().copied().collect();
    followed.into_iter().for_each(|log| line.begin(log));
    let _ = tell.send(Heard::Connected).await;

    let write = async {
        while let Ok((sent, packet)) = outgoing.recv().await {
            if let Some(sent) = sent {
                while line.unheard_size() > WINDOW {
                    let _ = room.recv().await;
                }
                line.mark(sent);
            }
            tx.send(packet).await.0.map_err(|err| err.to_string())?;
        }
        Ok(())
    };
    let ask = async {
        while let Ok(ask) = asks.recv().await {
            note(&mut line.logs.borrow_mut(), &ask);
            match ask {
                Ask::Follow { log, .. } => line.begin(log),
                Ask::Listen(_) => {}
                Ask::Push(log, body) => line.push(log, &body),
                Ask::Leave(log) => line.asked.borrow_mut().retain(|_, asked| *asked != log),
            }
        }
        Ok(())
    };
    let read = async {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let packet = rx.next_grow(buf).await.map_err(said)?;
            if let OwnedPacket::Msg(message) = &packet {
                let id = message.id;
                if id == ErrorResponse::ID && message.req_id == LIVE {
                    buf = packet.into_buf().into_inner();
                    continue;
                }
                if id == ErrorResponse::ID {
                    let error = message.parse::<ErrorResponse>();
                    return Err(error.map_or_else(|err| err.to_string(), |err| err.to_string()));
                }
                let heard = match id == MsgBatch::ID {
                    true => {
                        let batch: MsgBatch = message.parse().map_err(|err| err.to_string())?;
                        line.history(message.req_id, batch)
                    }
                    false => line.message(id, &message.buf).into_iter().collect(),
                };
                for heard in heard {
                    if tell.send(heard).await.is_err() {
                        return Ok(());
                    }
                }
            }
            buf = packet.into_buf().into_inner();
        }
    };
    let watch = async {
        loop {
            stellarator::sleep(RETRY_AFTER).await;
            if line.is_silent() {
                return Err("no answer".to_string());
            }
        }
    };
    or(or(write, ask), or(read, watch)).await
}

/// A message on its way to a log.
struct Sent {
    log: PacketId,
    number: u32,
    size: usize,
}

/// One connection's side of the logs. Nothing in it is borrowed while waiting.
struct Line<'a> {
    writer: u64,
    time: Timestamp,
    /// What to send, and what is known of it if it goes to a log.
    out: Sender<(Option<Sent>, LenPacket)>,
    logs: RefCell<&'a mut Logs>,
    /// How many messages went to each log.
    sent: RefCell<HashMap<PacketId, u32>>,
    unheard: RefCell<VecDeque<Sent>>,
    /// Told when something sent was heard.
    freed: Sender<()>,
    /// The logs whose history was asked for, by request.
    asked: RefCell<HashMap<u8, PacketId>>,
    /// The last request's number.
    requests: Cell<u8>,
    /// When something this connection sent was last heard, or sent when there was nothing out.
    alive: Cell<Instant>,
}

impl Line<'_> {
    fn ask(&self, packet: LenPacket) {
        let _ = self.out.try_send((None, packet));
    }

    fn unheard_size(&self) -> usize {
        self.unheard.borrow().iter().map(|sent| sent.size).sum()
    }

    /// Notes that a message is being sent.
    fn mark(&self, sent: Sent) {
        let mut unheard = self.unheard.borrow_mut();
        if unheard.is_empty() {
            self.alive.set(Instant::now());
        }
        unheard.push_back(sent);
    }

    /// Notes that a message to `log` came back, and with it those before.
    fn returned(&self, log: PacketId, number: u32) {
        self.alive.set(Instant::now());
        let mut unheard = self.unheard.borrow_mut();
        unheard.retain(|sent| sent.log != log || sent.number > number);
        let _ = self.freed.try_send(());
    }

    fn begin(&self, log: PacketId) {
        let mut logs = self.logs.borrow_mut();
        let Some(followed) = logs.get_mut(&log) else {
            return;
        };
        followed.stage = Stage::Waiting;
        let hello = followed.hello.clone();
        drop(logs);
        hello.iter().for_each(|body| self.push(log, body));
    }

    fn push(&self, log: PacketId, body: &[u8]) {
        let live = match self.logs.borrow().get(&log) {
            Some(followed) => followed.live,
            None => return,
        };
        let mut sent = self.sent.borrow_mut();
        let sent = sent.entry(log).or_default();
        let bodies: Vec<&[u8]> = match body.is_empty() {
            true => vec![body],
            false => body.chunks(PART).collect(),
        };
        for (part, chunk) in bodies.iter().enumerate() {
            *sent += 1;
            let envelope = Envelope {
                writer: self.writer,
                number: *sent,
                at: Timestamp::now().0,
                part: part as u16,
                parts: bodies.len() as u16,
                body: chunk,
            };
            let bytes = postcard::to_allocvec(&envelope).expect("envelopes are plain data");
            let mut packet = LenPacket::msg_with_timestamp(log, self.time, bytes.len());
            packet.extend_from_slice(&bytes);
            let sent = Sent {
                log,
                number: *sent,
                size: bytes.len(),
            };
            let _ = self.out.try_send(match live {
                true => (None, packet.with_request_id(LIVE)),
                false => (Some(sent), packet),
            });
        }
    }

    fn is_silent(&self) -> bool {
        !self.unheard.borrow().is_empty() && self.alive.get().elapsed() > TIMEOUT
    }

    /// Takes a message from the stream.
    fn message(&self, log: PacketId, message: &[u8]) -> Option<Heard> {
        let mut logs = self.logs.borrow_mut();
        let followed = logs.get_mut(&log)?;
        let envelope = postcard::from_bytes::<Envelope>(message).ok();
        let own = envelope.filter(|envelope| envelope.writer == self.writer);
        if let Some(own) = &own {
            self.returned(log, own.number);
        }
        match &mut followed.stage {
            // The stream begins with the last message there was, however old.
            Stage::Waiting if followed.live => {
                own?;
                followed.stage = Stage::Caught;
                Some(Heard::Caught(log, Vec::new()))
            }
            Stage::Waiting => {
                followed.stage = Stage::Reading(vec![message.to_vec()]);
                let request = self.requests.get().checked_add(1).unwrap_or(LIVE + 1);
                self.requests.set(request);
                self.asked.borrow_mut().insert(request, log);
                let get = GetMsgs {
                    msg_id: log,
                    range: Timestamp(i64::MIN)..Timestamp(i64::MAX),
                    limit: None,
                };
                self.ask((&get).with_request_id(request));
                None
            }
            Stage::Reading(since) => {
                since.push(message.to_vec());
                None
            }
            Stage::Caught => followed.take(message).map(|record| Heard::New(log, record)),
        }
    }

    /// Takes the answer to a request for a history.
    fn history(&self, request: u8, batch: MsgBatch) -> Vec<Heard> {
        let Some(log) = self.asked.borrow_mut().remove(&request) else {
            return Vec::new();
        };
        let mut logs = self.logs.borrow_mut();
        let Some(followed) = logs.get_mut(&log) else {
            return Vec::new();
        };
        let Stage::Reading(since) = std::mem::replace(&mut followed.stage, Stage::Caught) else {
            return Vec::new();
        };
        let messages: Vec<Vec<u8>> = batch
            .data
            .into_iter()
            .map(|(_, message)| message)
            .chain(since)
            .collect();
        let known = |message: &Vec<u8>| {
            let envelope = postcard::from_bytes::<Envelope>(message).ok();
            envelope.is_some_and(|envelope| followed.seen.contains_key(&envelope.writer))
        };
        let mut heard = Vec::new();
        if !followed.seen.is_empty() && !messages.iter().any(known) {
            followed.seen.clear();
            followed.parts.clear();
            heard.push(Heard::Gone(log));
        }
        let records = messages.iter().filter_map(|message| followed.take(message));
        heard.push(Heard::Caught(log, records.collect()));
        heard
    }
}

fn said(err: metor_proto_stellar::Error) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests;
