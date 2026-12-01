//! A link's connections over one `Endpoint`: each slot's buffers and the
//! ops that move them, polled once per turn. A listening link listens once
//! and accepts; a dialing link connects.

use core::net::SocketAddr;
use core::time::Duration;

use zerocopy::FromBytes;

use crate::coordinator::MakeError;
use crate::io::{
    Backoff, Buf, Cap, CloseOp, Endpoint, Handle, IoError, IoInit, ListenOp, Listener, Pause,
    Pending, RawAddr, RecvOp, SendOp, Slot, Stream, StreamOp, TimeoutOp,
};

use super::deframe::Deframer;
use super::peer::ConnectionState;

/// The ops `slots` connections have in flight at most: the stream op, a
/// backoff timer, a refused stream's close, a lost listener's close, and
/// per slot a recv, a send, a write timer, and a close.
pub(crate) const fn ops_for(slots: usize) -> Option<usize> {
    match slots.checked_mul(4) {
        Some(n) => n.checked_add(4),
        None => None,
    }
}

/// How a link's connections are sized and run.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConnsConfig {
    /// The most connections open at once. A dialing link has one.
    pub(crate) slots: usize,
    /// The bytes of each connection's receive buffer and of each of its two
    /// send buffers.
    pub(crate) conn_cap: usize,
    /// Whether the endpoint dials. A dialing link opens a stream only into a
    /// free slot, and checks each peer's announce.
    pub(crate) dialing: bool,
    /// How long a send may go without finishing before its connection
    /// closes.
    pub(crate) write_timeout: Duration,
}

impl ConnsConfig {
    /// The slots the connections take: one for a dialer.
    pub(crate) fn slot_count(&self) -> usize {
        if self.dialing { 1 } else { self.slots }
    }
}

/// Socket counters for a link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub(crate) connections: u32,
    pub(crate) bytes_out: u64,
    pub(crate) batches_dropped: u64,
}

/// What happened to a link's connections, for its log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// A stream opened, from this peer when its address is known.
    Opened(Option<SocketAddr>),
    Closed,
    /// A stream arrived with every slot taken, and was closed.
    Refused,
    /// The endpoint failed to listen or open a stream.
    Failed(IoError),
}

/// What one [`Conns::poll`] pass did: the connections it closed, and what
/// became of the stream it reaped.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Turn {
    closed: usize,
    stream: Option<Event>,
}

impl Turn {
    pub(crate) fn events(self) -> impl Iterator<Item = Event> {
        core::iter::repeat_n(Event::Closed, self.closed).chain(self.stream)
    }
}

/// One connection slot.
struct Conn {
    stream: Option<Handle<Stream>>,
    closing: Option<Closing<Stream>>,
    open: bool,
    rx: Option<Pending<RecvOp>>,
    deframe: Deframer,
    state: ConnectionState,
    tx: Tx,
}

/// Two send buffers: the link appends to `filling` while `sending` is out.
struct Tx {
    filling: Buf,
    sending: Slot<SendOp>,
    /// The write timer, and whether it was canceled.
    deadline: Option<(Pending<TimeoutOp>, bool)>,
}

/// A listening link's listener.
enum Listening {
    /// Not listening: before the first listen, or after one failed.
    Down,
    Asked(Pending<ListenOp>),
    Up(Handle<Listener>),
    /// Lost until its close completes.
    Closing(Closing<Listener>),
}

/// Tracks closing a handle until the close operation completes.
enum Closing<K> {
    /// Waiting for room in the submission queue.
    Waiting(Handle<K>),
    Sent(Pending<CloseOp>),
}

/// Arena buffers for a link's connections, allocated during construction: per
/// slot a receive buffer and two send buffers, plus a peer-address buffer for
/// the stream operation.
pub(crate) struct ConnsMem {
    config: ConnsConfig,
    slots: Vec<[Buf; 3]>,
    peer: Buf,
}

/// A link's connection slots and the endpoint they are opened from.
pub(crate) struct Conns {
    ep: Cap<Endpoint>,
    /// Unused by a dialing link.
    listener: Listening,
    next: Slot<StreamOp>,
    pause: Pause,
    /// An accepted stream with no free slot, waiting for its close to complete.
    refused: Option<Closing<Stream>>,
    seed: Box<[u8]>,
    slots: Box<[Conn]>,
    config: ConnsConfig,
    bytes_out: u64,
    batches_dropped: u64,
}

impl ConnsMem {
    /// Allocates every arena buffer the connections use.
    ///
    /// # Errors
    /// Fails if the buffers do not fit the arena.
    pub(crate) fn make(init: &mut IoInit<'_>, config: ConnsConfig) -> Result<Self, MakeError> {
        let cap = config.conn_cap;
        let slots = (0..config.slot_count())
            .map(|_| Ok([init.alloc(cap)?, init.alloc(cap)?, init.alloc(cap)?]))
            .collect::<Result<_, MakeError>>()?;
        Ok(Self {
            config,
            slots,
            peer: init.alloc(RawAddr::LEN)?,
        })
    }
}

impl Conns {
    /// Opens connections from `ep` into `mem`'s slots. Each new connection
    /// is sent `seed` first, and a dialer checks its peer's announce against
    /// `tables` tables.
    ///
    /// # Errors
    /// Fails if `seed` does not fit `conn_cap`, or `ep`'s budget is short of
    /// [`ops_for`] the slots.
    pub(crate) fn new(
        mem: ConnsMem,
        ep: &Cap<Endpoint>,
        seed: &[u8],
        tables: usize,
    ) -> Result<Self, MakeError> {
        let ConnsMem {
            config,
            slots,
            peer,
        } = mem;
        let budget = ep.budget();
        let Some(needed) = ops_for(slots.len()) else {
            return Err(MakeError::IoOps {
                needed: usize::MAX,
                budget,
            });
        };
        if needed > budget {
            return Err(MakeError::IoOps { needed, budget });
        }
        if seed.len() > config.conn_cap {
            let (seed, conn_cap) = (seed.len(), config.conn_cap);
            return Err(MakeError::SeedTooLarge { seed, conn_cap });
        }
        Ok(Self {
            ep: ep.clone(),
            listener: Listening::Down,
            next: Slot::Idle(peer),
            pause: Pause::new(match config.dialing {
                true => Backoff::doubling(),
                false => Backoff::fixed(),
            }),
            refused: None,
            seed: seed.into(),
            slots: slots.into_iter().map(|b| Conn::new(b, tables)).collect(),
            config,
            bytes_out: 0,
            batches_dropped: 0,
        })
    }

    /// One pass over every slot and the stream op. Each whole body read goes
    /// to `on_body`.
    pub(crate) fn poll(&mut self, mut on_body: impl FnMut(&mut ConnectionState, &[u8])) -> Turn {
        let (ep, after) = (&self.ep, self.config.write_timeout);
        let mut closed = 0;
        for conn in &mut self.slots {
            closed += usize::from(conn.poll(ep, after, &mut self.bytes_out, &mut on_body));
        }
        if closed > 0 && self.config.dialing {
            self.pause.start();
        }
        let stream_event = self.take_stream();
        let listener_event = self.step_listener();
        let stream = stream_event.or(listener_event);
        step(&mut self.refused);
        self.ask_stream();
        Turn { closed, stream }
    }

    /// Appends `batch` to every open connection's send buffer and starts
    /// its send. A connection without room counts one dropped batch.
    pub(crate) fn broadcast(&mut self, batch: &[u8]) {
        let (ep, after) = (&self.ep, self.config.write_timeout);
        for conn in self.slots.iter_mut().filter(|c| c.open) {
            if conn.tx.filling.spare() < batch.len() {
                self.batches_dropped += 1;
                continue;
            }
            conn.tx.filling.extend(batch);
            conn.send(ep, after);
        }
    }

    pub(crate) fn stats(&self) -> Stats {
        Stats {
            connections: self.slots.iter().filter(|c| c.open).count() as u32,
            bytes_out: self.bytes_out,
            batches_dropped: self.batches_dropped,
        }
    }

    /// Reaps the stream operation. A new stream takes a free slot or is
    /// closed; a failure triggers backoff (and closes a lost listener). Retries
    /// immediately if the queue was full or if a listener's endpoint rejected a
    /// peer.
    fn take_stream(&mut self) -> Option<Event> {
        let stream = match self.next.poll()? {
            Err(IoError::QueueFull) => return None,
            Err(IoError::Refused) if !self.config.dialing => return None,
            Ok(stream) => stream,
            Err(e) => {
                self.pause.start();
                if e.is_lost() {
                    self.lose_listener();
                }
                return Some(Event::Failed(e));
            }
        };
        self.pause.backoff.reset();
        let peer = RawAddr::read_from_bytes(self.next.bytes())
            .ok()
            .and_then(|addr| SocketAddr::try_from(addr).ok());
        let watch = self.config.dialing;
        let ep = &self.ep;
        let after = self.config.write_timeout;
        match self.slots.iter_mut().find(|c| c.is_free()) {
            Some(conn) => {
                conn.open(stream, &self.seed, watch);
                conn.send(ep, after);
                Some(Event::Opened(peer))
            }
            None => {
                self.refused = Some(Closing::Waiting(stream));
                Some(Event::Refused)
            }
        }
    }

    /// Reaps the listen, and moves a lost listener's close along. A failed
    /// listen waits out the backoff.
    fn step_listener(&mut self) -> Option<Event> {
        match core::mem::replace(&mut self.listener, Listening::Down) {
            Listening::Asked(mut pending) => match pending.poll() {
                None => self.listener = Listening::Asked(pending),
                Some(Ok(listener)) => self.listener = Listening::Up(listener),
                Some(Err(IoError::QueueFull)) => {}
                Some(Err(e)) => {
                    self.pause.start();
                    return Some(Event::Failed(e));
                }
            },
            Listening::Closing(closing) => {
                if let Some(closing) = closing.step() {
                    self.listener = Listening::Closing(closing);
                }
            }
            other => self.listener = other,
        }
        None
    }

    fn lose_listener(&mut self) {
        if let Listening::Up(listener) = core::mem::replace(&mut self.listener, Listening::Down) {
            self.listener = Listening::Closing(Closing::Waiting(listener));
        }
    }

    /// Asks for the next stream, unless one is asked for, the backoff is
    /// running, or a dialer has no free slot. A listening link listens
    /// first.
    fn ask_stream(&mut self) {
        if self.pause.waiting(&self.ep) || self.refused.is_some() {
            return;
        }
        if self.config.dialing && !self.slots.iter().any(Conn::is_free) {
            return;
        }
        let Some(peer) = self.next.take_idle() else {
            return;
        };
        self.next = match (&self.listener, self.config.dialing) {
            (_, true) => Slot::Busy(self.ep.connect(peer)),
            (Listening::Up(listener), false) => Slot::Busy(listener.accept(peer)),
            (Listening::Down, false) => {
                self.listener = Listening::Asked(self.ep.listen());
                Slot::Idle(peer)
            }
            _ => Slot::Idle(peer),
        };
    }
}

impl Conn {
    fn new([rx, filling, sending]: [Buf; 3], tables: usize) -> Self {
        Self {
            stream: None,
            closing: None,
            open: false,
            rx: None,
            deframe: Deframer::new(rx),
            state: ConnectionState::new(tables),
            tx: Tx {
                filling,
                sending: Slot::Idle(sending),
                deadline: None,
            },
        }
    }

    /// Returns `true` if the slot is closed, every operation has completed, and
    /// all buffers have been returned.
    fn is_free(&self) -> bool {
        !self.open
            && self.stream.is_none()
            && self.closing.is_none()
            && !self.deframe.lent()
            && self.rx.is_none()
            && matches!(self.tx.sending, Slot::Idle(_))
            && self.tx.deadline.is_none()
    }

    /// Starts serving `stream`, with `seed` as its first send.
    fn open(&mut self, stream: Handle<Stream>, seed: &[u8], watch: bool) {
        self.deframe.reset();
        self.state.reset(watch);
        self.tx.filling.fill(seed);
        if let Slot::Idle(buf) = &mut self.tx.sending {
            buf.clear();
        }
        self.stream = Some(stream);
        self.open = true;
    }

    /// One pass over the slot. True if the connection closed in it.
    fn poll(
        &mut self,
        ep: &Cap<Endpoint>,
        after: Duration,
        bytes_out: &mut u64,
        on_body: &mut impl FnMut(&mut ConnectionState, &[u8]),
    ) -> bool {
        if !self.open {
            self.drain();
            return false;
        }
        let hung_up = self.recv(on_body);
        let sent = self.tx.reap(bytes_out);
        let stuck = self.tx.stuck(sent == Some(true));
        if hung_up || stuck || sent == Some(false) {
            self.close();
            return true;
        }
        self.send(ep, after);
        false
    }

    /// Reaps the receive operation and submits the next one. Returns `true` if
    /// the peer hung up, failed, or sent a frame exceeding the buffer capacity.
    fn recv(&mut self, on_body: &mut impl FnMut(&mut ConnectionState, &[u8])) -> bool {
        if let Some(pending) = &mut self.rx {
            let Some((result, tail)) = pending.poll() else {
                return false;
            };
            self.rx = None;
            let back = self.deframe.filled(tail).is_ok();
            match result {
                Ok(1..) if back => {
                    while let Some(body) = self.deframe.next() {
                        let Ok(body) = body else {
                            return true;
                        };
                        on_body(&mut self.state, body);
                    }
                }
                Err(IoError::QueueFull) if back => {}
                _ => return true,
            }
        }
        let (Some(stream), Some(tail)) = (&self.stream, self.deframe.spare()) else {
            return true;
        };
        self.rx = Some(stream.recv(tail));
        false
    }

    /// Starts a send of what is waiting, and the write timer over it.
    fn send(&mut self, ep: &Cap<Endpoint>, after: Duration) {
        if let Some(stream) = &self.stream {
            self.tx.start(stream);
        }
        if self.tx.deadline.is_none() && matches!(self.tx.sending, Slot::Busy(_)) {
            self.tx.deadline = Some((ep.timeout(after), false));
        }
    }

    /// Cancels in-flight operations and closes the stream. The slot remains
    /// occupied until every operation completes.
    fn close(&mut self) {
        self.open = false;
        self.closing = self.stream.take().map(Closing::Waiting);
        if let Some(rx) = &self.rx {
            rx.cancel();
        }
        if let Slot::Busy(send) = &self.tx.sending {
            send.cancel();
        }
        self.tx.cancel_deadline();
        self.drain();
    }

    /// Takes back what a closed slot's ops hand back, and moves its close
    /// along.
    fn drain(&mut self) {
        step(&mut self.closing);
        if let Some((_, tail)) = self.rx.as_mut().and_then(Pending::poll) {
            self.rx = None;
            let _ = self.deframe.filled(tail);
        }
        let _ = self.tx.sending.poll();
        if self
            .tx
            .deadline
            .as_mut()
            .is_some_and(|(d, _)| d.poll().is_some())
        {
            self.tx.deadline = None;
        }
    }
}

impl Tx {
    /// Reaps a completed send and advances past the sent bytes. Returns
    /// `Some(false)` if the send failed or wrote zero bytes, or `None` if no
    /// send completed (or the queue was full and will be retried).
    fn reap(&mut self, bytes_out: &mut u64) -> Option<bool> {
        match (self.sending.poll()?, &mut self.sending) {
            (Ok(n @ 1..), Slot::Idle(buf)) => {
                buf.advance(n);
                *bytes_out += n as u64;
                Some(true)
            }
            (Err(IoError::QueueFull), _) => None,
            _ => Some(false),
        }
    }

    /// Returns `true` if the write timer expired with no send completing since
    /// it was armed. Completing a send cancels the timer so the next send arms
    /// a fresh one.
    fn stuck(&mut self, sent: bool) -> bool {
        let Some((deadline, canceled)) = &mut self.deadline else {
            return false;
        };
        let canceled = *canceled;
        let Some(expired) = deadline.poll() else {
            if sent {
                self.cancel_deadline();
            }
            return false;
        };
        self.deadline = None;
        expired.is_ok() && !canceled && !sent && matches!(self.sending, Slot::Busy(_))
    }

    fn cancel_deadline(&mut self) {
        if let Some((deadline, canceled @ false)) = &mut self.deadline {
            deadline.cancel();
            *canceled = true;
        }
    }

    /// Sends the remainder of the previous buffer, or any data queued since.
    fn start(&mut self, stream: &Handle<Stream>) {
        let Slot::Idle(buf) = &mut self.sending else {
            return;
        };
        if buf.is_empty() {
            buf.clear();
            core::mem::swap(buf, &mut self.filling);
        }
        if buf.is_empty() {
            return;
        }
        if let Some(buf) = self.sending.take_idle() {
            self.sending = Slot::Busy(stream.send(buf));
        }
    }
}

impl<K> Closing<K> {
    /// Queues or polls the close operation, returning `None` once it completes.
    fn step(self) -> Option<Self> {
        match self {
            Self::Waiting(stream) => {
                let mut op = stream.close();
                match op.poll() {
                    Some(Err(IoError::QueueFull)) => Some(Self::Waiting(stream)),
                    Some(_) => None,
                    None => Some(Self::Sent(op)),
                }
            }
            Self::Sent(mut op) => op.poll().is_none().then_some(Self::Sent(op)),
        }
    }
}

/// Advances `closing`, clearing it to `None` once the close completes.
fn step<K>(closing: &mut Option<Closing<K>>) {
    *closing = closing.take().and_then(Closing::step);
}

#[cfg(test)]
mod tests;
