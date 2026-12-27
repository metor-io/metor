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
pub(crate) const PART: usize = 200 << 10;

/// How far around its time to look for a piece, in microseconds, until it is found. Times count up
/// by one, and are a little out of order where people stored pieces at once. If they did so as the
/// log began, they counted from when each had connected, hence the last.
pub(crate) const AROUND: [i64; 3] = [0, 64, 86_400_000_000];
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
    /// A message of a log of pieces: its body, and the time to find it by, if it is in order.
    Piece(PacketId, Option<i64>, Vec<u8>),
    /// What there was for [`Feed::fetch`], which was asked for `at`.
    Fetched {
        log: PacketId,
        at: i64,
        pieces: Vec<(i64, Vec<u8>)>,
    },
}

enum Ask {
    Follow {
        log: PacketId,
        hello: Vec<Vec<u8>>,
    },
    Listen(PacketId),
    Leave(PacketId),
    Push(PacketId, Vec<u8>),
    Gather(PacketId),
    Put {
        log: PacketId,
        after: i64,
        body: Vec<u8>,
    },
    Fetch {
        log: PacketId,
        at: i64,
        around: i64,
    },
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

    /// Hears the messages of a log of pieces, which each stand for themselves: what is there
    /// already is only fetched, and some may come twice.
    pub fn gather(&self, log: PacketId) {
        let _ = self.asks.try_send(Ask::Gather(log));
    }

    /// Adds a piece of at most [`PART`] bytes to a log that is gathered. `after` is the latest
    /// time known in it: messages are found by their times, so those have to be in order. One is
    /// sent at a time, and again if someone else's came between.
    pub fn put(&self, log: PacketId, after: i64, body: Vec<u8>) {
        let _ = self.asks.try_send(Ask::Put { log, after, body });
    }

    /// Reads the pieces of a log whose times are within `around` microseconds of `at`.
    pub fn fetch(&self, log: PacketId, at: i64, around: i64) {
        let _ = self.asks.try_send(Ask::Fetch { log, at, around });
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

/// What matters of a log.
#[derive(Clone, Copy, PartialEq)]
enum Want {
    All,
    /// Only what is new, and it may be lost.
    New,
    /// Each message by itself.
    Pieces,
}

struct Followed {
    want: Want,
    hello: Vec<Vec<u8>>,
    stage: Stage,
    /// The last message heard from each connection.
    seen: HashMap<u64, u32>,
    /// The parts so far of the entry each connection is sending.
    parts: HashMap<u64, Vec<u8>>,
}

impl Followed {
    fn new(want: Want, hello: Vec<Vec<u8>>) -> Self {
        Self {
            want,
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
            logs.insert(*log, Followed::new(Want::All, hello.clone()));
        }
        Ask::Listen(log) => {
            logs.insert(*log, Followed::new(Want::New, Vec::new()));
        }
        Ask::Gather(log) => {
            logs.insert(*log, Followed::new(Want::Pieces, Vec::new()));
        }
        Ask::Leave(log) => drop(logs.remove(log)),
        Ask::Push(..) | Ask::Put { .. } | Ask::Fetch { .. } => {}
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
        latest: RefCell::default(),
        puts: RefCell::default(),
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
        while let Ok((sent, message)) = outgoing.recv().await {
            if let Some(sent) = sent {
                while line.unheard_size() > WINDOW {
                    let _ = room.recv().await;
                }
                line.mark(sent);
            }
            let packet = match message {
                Outgoing::Ready(packet) => packet,
                Outgoing::Piece { log, after, bytes } => line.stamp(log, after, &bytes),
            };
            tx.send(packet).await.0.map_err(|err| err.to_string())?;
        }
        Ok(())
    };
    let ask = async {
        while let Ok(ask) = asks.recv().await {
            note(&mut line.logs.borrow_mut(), &ask);
            match ask {
                Ask::Follow { log, .. } => line.begin(log),
                Ask::Listen(_) | Ask::Gather(_) => {}
                Ask::Put { log, after, body } => line.put(log, after, body),
                Ask::Fetch { log, at, around } => line.fetch(log, at, around),
                Ask::Push(log, body) => line.push(log, &body),
                Ask::Leave(log) => {
                    line.asked
                        .borrow_mut()
                        .retain(|_, asked| asked.log() != log);
                    line.puts.borrow_mut().remove(&log);
                }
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
                // There is no such log, so it has no pieces.
                let asked = line.asked.borrow().get(&message.req_id).copied();
                if id == ErrorResponse::ID
                    && let Some(Asked::Pieces { log, at }) = asked
                {
                    line.asked.borrow_mut().remove(&message.req_id);
                    let pieces = Vec::new();
                    if tell.send(Heard::Fetched { log, at, pieces }).await.is_err() {
                        return Ok(());
                    }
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
                    false => {
                        let at = message.timestamp.map_or(0, |time| time.0);
                        line.message(id, at, &message.buf).into_iter().collect()
                    }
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

/// Something to send.
enum Outgoing {
    Ready(LenPacket),
    /// It gets its time as it is sent, so that those of a log are in order.
    Piece {
        log: PacketId,
        after: i64,
        bytes: Vec<u8>,
    },
}

/// The pieces to send to a log.
#[derive(Default)]
struct Puts {
    /// Each with the time it comes after. The first is on its way.
    queue: VecDeque<(i64, Vec<u8>)>,
    /// The number that the first was last sent with.
    number: u32,
}

/// What a request was for.
#[derive(Clone, Copy)]
enum Asked {
    History(PacketId),
    Pieces { log: PacketId, at: i64 },
}

impl Asked {
    fn log(self) -> PacketId {
        match self {
            Self::History(log) | Self::Pieces { log, .. } => log,
        }
    }
}

/// One connection's side of the logs. Nothing in it is borrowed while waiting.
struct Line<'a> {
    writer: u64,
    time: Timestamp,
    /// What to send, and what is known of it if it goes to a log.
    out: Sender<(Option<Sent>, Outgoing)>,
    logs: RefCell<&'a mut Logs>,
    /// How many messages went to each log.
    sent: RefCell<HashMap<PacketId, u32>>,
    unheard: RefCell<VecDeque<Sent>>,
    /// The latest time known in each log of pieces.
    latest: RefCell<HashMap<PacketId, i64>>,
    puts: RefCell<HashMap<PacketId, Puts>>,
    /// Told when something sent was heard.
    freed: Sender<()>,
    /// What was asked for and hasn't come, by request.
    asked: RefCell<HashMap<u8, Asked>>,
    /// The last request's number.
    requests: Cell<u8>,
    /// When something this connection sent was last heard, or sent when there was nothing out.
    alive: Cell<Instant>,
}

impl Line<'_> {
    fn ask(&self, packet: LenPacket) {
        let _ = self.out.try_send((None, Outgoing::Ready(packet)));
    }

    /// Asks for the messages of a log, and notes what for.
    fn get(&self, asked: Asked, range: std::ops::Range<Timestamp>) {
        let mut request = self.requests.get();
        loop {
            request = request.checked_add(1).unwrap_or(LIVE + 1);
            if !self.asked.borrow().contains_key(&request) {
                break;
            }
        }
        self.requests.set(request);
        self.asked.borrow_mut().insert(request, asked);
        let get = GetMsgs {
            msg_id: asked.log(),
            range,
            limit: None,
        };
        self.ask((&get).with_request_id(request));
    }

    fn fetch(&self, log: PacketId, at: i64, around: i64) {
        let range = Timestamp(at.saturating_sub(around))..Timestamp(at.saturating_add(around));
        self.get(Asked::Pieces { log, at }, range);
    }

    /// Wraps a body as this connection's next message to `log`.
    fn wrap(&self, log: PacketId, body: &[u8], part: u16, parts: u16) -> (Sent, Vec<u8>) {
        let mut sent = self.sent.borrow_mut();
        let number = sent.entry(log).or_default();
        *number += 1;
        let envelope = Envelope {
            writer: self.writer,
            number: *number,
            at: Timestamp::now().0,
            part,
            parts,
            body,
        };
        let bytes = postcard::to_allocvec(&envelope).expect("envelopes are plain data");
        let sent = Sent {
            log,
            number: *number,
            size: bytes.len(),
        };
        (sent, bytes)
    }

    fn put(&self, log: PacketId, after: i64, body: Vec<u8>) {
        if !self.logs.borrow().contains_key(&log) {
            return;
        }
        let mut puts = self.puts.borrow_mut();
        let puts = puts.entry(log).or_default();
        puts.queue.push_back((after, body));
        if puts.queue.len() == 1 {
            self.put_first(log, puts);
        }
    }

    fn put_first(&self, log: PacketId, puts: &mut Puts) {
        if let Some((after, body)) = puts.queue.front() {
            let (sent, bytes) = self.wrap(log, body, 0, 1);
            puts.number = sent.number;
            let after = *after;
            let piece = Outgoing::Piece { log, after, bytes };
            let _ = self.out.try_send((Some(sent), piece));
        }
    }

    /// Gives a piece a time after those known in its log, near the database's own.
    fn stamp(&self, log: PacketId, after: i64, bytes: &[u8]) -> LenPacket {
        let latest = self.latest.borrow().get(&log).copied().unwrap_or(i64::MIN);
        let time = self.time.0.max(after.max(latest).saturating_add(1));
        let mut packet = LenPacket::msg_with_timestamp(log, Timestamp(time), bytes.len());
        packet.extend_from_slice(bytes);
        packet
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
            Some(followed) => followed.want == Want::New,
            None => return,
        };
        let bodies: Vec<&[u8]> = match body.is_empty() {
            true => vec![body],
            false => body.chunks(PART).collect(),
        };
        for (part, chunk) in bodies.iter().enumerate() {
            let (sent, bytes) = self.wrap(log, chunk, part as u16, bodies.len() as u16);
            let mut packet = LenPacket::msg_with_timestamp(log, self.time, bytes.len());
            packet.extend_from_slice(&bytes);
            let _ = self.out.try_send(match live {
                true => (None, Outgoing::Ready(packet.with_request_id(LIVE))),
                false => (Some(sent), Outgoing::Ready(packet)),
            });
        }
    }

    fn is_silent(&self) -> bool {
        !self.unheard.borrow().is_empty() && self.alive.get().elapsed() > TIMEOUT
    }

    /// Takes a message from the stream.
    fn message(&self, log: PacketId, at: i64, message: &[u8]) -> Option<Heard> {
        let mut logs = self.logs.borrow_mut();
        let followed = logs.get_mut(&log)?;
        let envelope = postcard::from_bytes::<Envelope>(message).ok();
        let own = envelope
            .as_ref()
            .filter(|envelope| envelope.writer == self.writer);
        if let Some(own) = own {
            self.returned(log, own.number);
        }
        if followed.want == Want::Pieces {
            let before = self.latest.borrow_mut().insert(log, at);
            let in_order = before.is_none_or(|before| at >= before);
            if let Some(before) = before.filter(|_| !in_order) {
                self.latest.borrow_mut().insert(log, before);
            }
            if let Some(puts) = self.puts.borrow_mut().get_mut(&log) {
                let first = own.is_some_and(|own| own.number == puts.number);
                if first && in_order {
                    puts.queue.pop_front();
                }
                // A log is heard from its last message on, so if the first one heard is
                // someone else's, what was sent before it never comes.
                if first || (own.is_none() && before.is_none()) {
                    self.put_first(log, puts);
                }
            }
            let body = envelope?.body.to_vec();
            return Some(Heard::Piece(log, in_order.then_some(at), body));
        }
        match &mut followed.stage {
            // The stream begins with the last message there was, however old.
            Stage::Waiting if followed.want == Want::New => {
                own?;
                followed.stage = Stage::Caught;
                Some(Heard::Caught(log, Vec::new()))
            }
            Stage::Waiting => {
                followed.stage = Stage::Reading(vec![message.to_vec()]);
                let all = Timestamp(i64::MIN)..Timestamp(i64::MAX);
                self.get(Asked::History(log), all);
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
        let log = match self.asked.borrow_mut().remove(&request) {
            None => return Vec::new(),
            Some(Asked::History(log)) => log,
            Some(Asked::Pieces { log, at }) => {
                let pieces = batch.data.iter().filter_map(|(time, message)| {
                    let envelope = postcard::from_bytes::<Envelope>(message).ok()?;
                    Some((time.0, envelope.body.to_vec()))
                });
                let pieces = pieces.collect();
                return vec![Heard::Fetched { log, at, pieces }];
            }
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
