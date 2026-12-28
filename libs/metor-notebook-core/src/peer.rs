//! Shares a notebook with everyone who has it open on the same server.
//!
//! A [`Peer`] is one of them, whether it has a window or not. It is given all that its [`Feed`]
//! hears, and says what came of it.

use std::collections::HashMap;
use std::time::Duration;

use crate::company::Company;
use crate::document::{CellId, Document, Edit};
use crate::feed::{Feed, Heard, Record};
use crate::live::{Batch, Live, News, Op};
use crate::log::{self, Catalog, Entry, Listing, Log, LogId, Notebook, Said};
use crate::presence::{self, Doing};
use crate::program::Program;
use crate::results;
use crate::shelf::{Place, Shelf};
use crate::store::CATALOG;

/// A notebook goes on in a new log once its own is this long, or opening it would get slow.
const LONG: u32 = 20_000;

/// A notebook, and the server that keeps it if there is one.
pub struct Peer {
    pub live: Live,
    pub shelf: Shelf,
    pub company: Company,
    /// The texts that cells were last committed with.
    committed: HashMap<CellId, String>,
    /// What this agent is called, if it is one.
    name: Option<String>,
    /// What the agents that were here are called.
    names: HashMap<u64, String>,
    server: Option<Server>,
}

/// The connection to a server that keeps notebooks.
struct Server {
    feed: Feed,
    up: bool,
    /// Whether the catalog is as the server has it.
    listed: bool,
    catalog: Catalog,
    room: Option<Room>,
}

/// The shared notebook this one is in.
struct Room {
    /// What the catalog knows it by.
    id: LogId,
    log: LogId,
    /// The name it was made with here, until the server lists it.
    made: Option<String>,
    read: Log,
    /// A random number for this visit.
    person: u64,
    /// Whether this peer began the log, with the notebook as it has it.
    mine: bool,
    /// Whether it was in the log before this one, and may have changes that aren't in it.
    carries: bool,
    joined: bool,
    /// What the log held before this peer joined.
    held: Option<(Document, Vec<Batch>)>,
    /// Whether what is sent now will be heard.
    caught: bool,
    /// The last batch sent on this connection.
    sent: u32,
    /// Whether the log has this agent's name, or was sent it on this connection.
    named: bool,
    /// The log to go on in, once it is stored, and the batches it covers.
    next: Option<(LogId, u32)>,
}

/// What came of something heard.
#[derive(Debug)]
pub enum Happened {
    /// Nothing but what may be drawn, such as who is here.
    Nothing,
    /// The list of notebooks changed.
    Listed,
    /// The notebook has this name now.
    Named(String),
    /// The notebook is no longer on the server, and this says why. [`Peer::leave`] is due.
    Ended(&'static str),
    /// There is more in the notebook's log, for [`Peer::read`].
    Entries(Entries),
    /// Pieces of results came, or can't be found.
    Pieces,
}

/// What is new in the notebook's log.
#[derive(Debug)]
pub struct Entries {
    entries: Vec<(u64, Entry)>,
    /// Whether these are all there are, so that what is sent from now on will be heard.
    all: bool,
}

impl Entries {
    /// Whether they may change more than texts and results. Typing, which is most of what
    /// comes, doesn't.
    pub fn change_blocks(&self) -> bool {
        !self.entries.iter().all(|(_, entry)| match entry {
            Entry::Batch(batch) => batch.ops.iter().all(|op| matches!(op, Op::Text { .. })),
            Entry::Ran(_) => true,
            _ => false,
        })
    }
}

/// What entries changed here.
#[derive(Debug, Default)]
pub struct Read {
    /// Whether the notebook is here since now.
    pub entered: bool,
    pub news: Vec<News>,
    /// The cells that ran elsewhere, whose results are to be shown.
    pub ran: Vec<CellId>,
}

impl Room {
    fn new(id: LogId, log: LogId) -> Self {
        Self {
            id,
            log,
            made: None,
            read: Log::default(),
            person: fastrand::u64(..),
            mine: false,
            carries: false,
            joined: false,
            held: None,
            caught: false,
            sent: 0,
            named: false,
            next: None,
        }
    }
}

impl Server {
    fn enter(&mut self, room: Room, first: Option<Document>) {
        let join = Entry::Join {
            person: room.person,
        };
        let start = first.map(Entry::Start);
        let hello = start.iter().chain([&join]).map(log::write).collect();
        self.feed.follow(room.log, hello);
        self.feed.gather(results::log_of(room.id));
        self.room = Some(room);
    }

    fn leave(&mut self) {
        if let Some(room) = self.room.take() {
            self.feed.leave(room.log);
            self.feed.leave(results::log_of(room.id));
            if let Some((next, _)) = room.next {
                self.feed.leave(next);
            }
        }
    }

    fn list(&self, listing: &Listing) {
        self.feed.push(CATALOG, log::write(listing));
    }

    fn place(&self) -> Option<Place<'_>> {
        let room = self.room.as_ref()?;
        let here = self.up && room.caught && room.joined;
        here.then_some((&self.feed, room.id, room.log))
    }
}

/// The milliseconds a text's undo steps are told apart by.
pub fn now() -> u64 {
    u64::try_from(metor_proto::types::Timestamp::now().0 / 1000).unwrap_or(0)
}

/// A copy of a notebook that is its own.
pub fn copy(document: &Document) -> Live {
    Live::open(metor_text::FIRST_USER, document.clone(), [])
}

impl Peer {
    /// Of the visitor `me`, with an empty notebook of its own. All that `feed` hears is to be
    /// given to [`hear`](Self::hear).
    pub fn new(me: u64, feed: Option<Feed>) -> Self {
        let server = feed.map(|feed| {
            feed.follow(CATALOG, vec![Vec::new()]);
            Server {
                feed,
                up: false,
                listed: false,
                catalog: Catalog::default(),
                room: None,
            }
        });
        Self {
            live: copy(&Document::default()),
            shelf: Shelf::default(),
            company: Company::new(me),
            committed: HashMap::new(),
            name: None,
            names: HashMap::new(),
            server,
        }
    }

    /// Has everyone call this agent `name`.
    pub fn call_me(&mut self, name: String) {
        self.name = Some(name);
    }

    /// What the visitor `me` is called. Of agents with one name who are here at once, those who
    /// came later have a number.
    pub fn name_of(&self, me: u64) -> String {
        let base = |me: u64| self.names.get(&me).cloned();
        let name = base(me).unwrap_or_else(|| presence::name(me));
        if !presence::is_agent(me) {
            return name;
        }
        let others = self.company.people().iter();
        let mut here: Vec<(u16, u64)> = others.map(|person| (person.replica, person.me)).collect();
        here.push((self.live.replica(), self.company.me()));
        here.retain(|(_, other)| self.names.contains_key(other) && base(*other) == base(me));
        here.sort_unstable();
        match here.iter().position(|(_, other)| *other == me) {
            Some(before @ 1..) => format!("{name} {} (agent)", before + 1),
            _ => format!("{name} (agent)"),
        }
    }

    /// The text that a cell was last committed with.
    pub fn committed(&self, id: CellId) -> &str {
        self.committed.get(&id).map_or("", String::as_str)
    }

    /// Has `text` as what a cell was last committed with, for here alone.
    pub fn amend(&mut self, id: CellId, text: String) {
        self.committed.insert(id, text);
    }

    /// What the cells run, with the time range written as `range`.
    pub fn program<'a>(&'a self, range: &'a str) -> Program<'a> {
        Program {
            document: self.live.document(),
            committed: &self.committed,
            range,
        }
    }

    /// Whether the notebook is one that others can open.
    pub fn is_shared(&self) -> bool {
        self.server.as_ref().is_some_and(|s| s.room.is_some())
    }

    /// Whether there are changes that would be lost if this ended now.
    pub fn has_unsent(&self) -> bool {
        self.is_shared() && (self.live.pending().next().is_some() || self.shelf.has_unsent())
    }

    pub fn is_offline(&self) -> bool {
        self.server.as_ref().is_some_and(|server| !server.up)
    }

    /// Whether the catalog is as the server has it.
    pub fn is_listed(&self) -> bool {
        let server = self.server.as_ref();
        server.is_some_and(|server| server.up && server.listed)
    }

    /// Whether what is sent now to others in the notebook will be heard.
    pub fn is_ready(&self) -> bool {
        self.place().is_some()
    }

    fn place(&self) -> Option<Place<'_>> {
        self.server.as_ref()?.place()
    }

    /// The names of the notebooks on the server.
    pub fn names(&self) -> Vec<String> {
        let all = self.server.iter().flat_map(|s| s.catalog.notebooks());
        let there = all.filter(|notebook| !notebook.deleted);
        let mut names: Vec<_> = there.map(|notebook| notebook.name.clone()).collect();
        names.sort();
        names
    }

    pub fn is_taken(&self, name: &str) -> bool {
        let server = self.server.as_ref();
        server.is_some_and(|server| server.catalog.named(name).is_some())
    }

    /// The notebooks deleted last, newest first.
    pub fn deleted(&self) -> Vec<Notebook> {
        let all = self.server.iter().flat_map(|s| s.catalog.notebooks());
        let mut deleted: Vec<_> = all.filter(|notebook| notebook.deleted).cloned().collect();
        deleted.reverse();
        deleted
    }

    /// The id of the notebook, if others can open it.
    pub fn id(&self) -> Option<LogId> {
        Some(self.server.as_ref()?.room.as_ref()?.id)
    }

    /// Changes the list of notebooks for everyone. Returns whether it could.
    pub fn list(&self, listing: &Listing) -> bool {
        match &self.server {
            Some(server) if server.up && server.listed => {
                server.list(listing);
                true
            }
            _ => false,
        }
    }

    /// Takes something its feed heard.
    pub fn hear(&mut self, heard: Heard) -> Happened {
        let Some(server) = &mut self.server else {
            return Happened::Nothing;
        };
        let room = server.room.as_mut();
        let here = room.as_ref().map(|room| room.log);
        match heard {
            Heard::Connected => server.up = true,
            Heard::Lost(_) => {
                (server.up, server.listed) = (false, false);
                self.company.lose();
                self.shelf.lose();
                if let Some(room) = room {
                    room.caught = false;
                }
            }
            Heard::Gone(CATALOG) => server.catalog = Catalog::default(),
            Heard::Gone(log) if Some(log) == here => {
                return Happened::Ended(
                    "The server has another database now, without this notebook.",
                );
            }
            Heard::Gone(_) => {}
            Heard::Piece(_, at, bytes) => {
                self.shelf.take_piece(at, &bytes, server.place());
                return Happened::Pieces;
            }
            Heard::Fetched { at, pieces, .. } => {
                self.shelf.take_pieces(at, pieces, server.place());
                return Happened::Pieces;
            }
            Heard::Caught(CATALOG, records) => {
                server.listed = true;
                if let Some(room) = &server.room
                    && let Some(name) = room.made.clone()
                {
                    // It is skipped if it arrived before.
                    server.list(&Listing::Made { id: room.id, name });
                }
                return self.read_catalog(records);
            }
            Heard::New(CATALOG, record) => return self.read_catalog(vec![record]),
            Heard::Caught(log, records) if Some(log) == here => {
                return Happened::Entries(parse(records, true));
            }
            Heard::New(log, record) if Some(log) == here => {
                return Happened::Entries(parse(vec![record], false));
            }
            Heard::Caught(log, _) => {
                self.company.caught(log);
                // A log to go on in is stored now, so this one can end.
                if let Some(room) = room
                    && let Some((next, taken)) = room.next
                    && next == log
                {
                    let end = log::write(&Entry::Next { log, taken });
                    server.feed.push(room.log, end);
                }
            }
            Heard::New(log, record) => self.company.hear(log, &record, now()),
        }
        Happened::Nothing
    }

    fn read_catalog(&mut self, records: Vec<Record>) -> Happened {
        let Some(server) = &mut self.server else {
            return Happened::Nothing;
        };
        for record in records {
            if let Some(listing) = log::parse(&record.body) {
                server.catalog.read(listing);
            }
        }
        let room = server.room.as_ref().map(|room| room.id);
        match room.and_then(|id| server.catalog.get(id)) {
            Some(notebook) if notebook.deleted => {
                Happened::Ended("This notebook was deleted by someone else. Save it to keep it.")
            }
            Some(notebook) => Happened::Named(notebook.name.clone()),
            None => Happened::Listed,
        }
    }

    /// Goes into the notebook called `name`. Returns whether there is one, or `None` if that
    /// isn't known yet or this is in one.
    pub fn enter(&mut self, name: &str) -> Option<bool> {
        let server = self.server.as_mut()?;
        if !server.listed || server.room.is_some() {
            return None;
        }
        let Some(notebook) = server.catalog.named(name) else {
            return Some(false);
        };
        let room = Room::new(notebook.id, notebook.log);
        server.enter(room, None);
        Some(true)
    }

    /// Puts the notebook on the server under `name`, for others to open. One that never had its
    /// time range set gets `range`. Returns whether it could.
    pub fn share(&mut self, name: String, range: &str) -> bool {
        if !self.is_listed() || self.is_shared() {
            return false;
        }
        if self.live.document().range().is_none() {
            let range = Some(range.to_string());
            self.live.edit([Edit::SetRange { range }]);
        }
        let Some(server) = &mut self.server else {
            return false;
        };
        let id = log::new_log();
        let room = Room {
            mine: true,
            made: Some(name.clone()),
            ..Room::new(id, id)
        };
        // All that was done to it here follows, so that it can still be undone.
        server.enter(room, Some(self.live.confirmed().clone()));
        server.list(&Listing::Made { id, name });
        true
    }

    /// Leaves the shared notebook. What is here stays, as a copy of its own.
    pub fn leave(&mut self) {
        if let Some(server) = &mut self.server
            && server.room.is_some()
        {
            self.company.leave(&server.feed);
            server.leave();
            self.shelf = Shelf::default();
            self.open(copy(self.live.document()));
        }
    }

    /// Has `live` in place of the notebook that is here.
    pub fn open(&mut self, live: Live) {
        self.live = live;
        self.committed.clear();
        self.keep_committed(&[]);
    }

    /// Brings the committed texts up to the notebook, in which `new` were committed.
    fn keep_committed(&mut self, new: &[CellId]) {
        let live = &self.live;
        self.committed
            .retain(|id, _| live.document().cell(*id).is_some() && !new.contains(id));
        for cell in live.document().cells() {
            if !self.committed.contains_key(&cell.id)
                && let Some(text) = live.committed(cell.id)
            {
                self.committed.insert(cell.id, text);
            }
        }
    }

    /// Changes the notebook, and sends that.
    pub fn change<R>(&mut self, change: impl FnOnce(&mut Live) -> R) -> R {
        let done = change(&mut self.live);
        self.keep_committed(&[]);
        self.send();
        done
    }

    /// Makes a cell's text, as it is now, the one to run. Returns whether it is another.
    pub fn commit(&mut self, id: CellId) -> bool {
        let text = self.live.document().cell(id).and_then(|c| c.content.text());
        if text.is_none_or(|text| text == self.committed(id)) {
            return false;
        }
        self.live.commit(id);
        self.keep_committed(&[id]);
        self.send();
        true
    }

    /// Sends what was changed here.
    pub fn send(&mut self) {
        let Some(server) = &mut self.server else {
            return;
        };
        if server.place().is_none() {
            return;
        }
        let Some(room) = &mut server.room else { return };
        if let Some(name) = self.name.clone().filter(|_| !room.named) {
            room.named = true;
            let me = self.company.me();
            let entry = log::write(&Entry::Named { me, name });
            server.feed.push(room.log, entry);
        }
        for batch in self.live.pending() {
            if batch.number > room.sent {
                room.sent = batch.number;
                let entry = log::write(&Entry::Batch(batch.clone()));
                server.feed.push(room.log, entry);
            }
        }
        if let Some(place) = server.place() {
            self.shelf.send(place);
        }
    }

    /// Takes what is new in the notebook's log.
    pub fn read(&mut self, Entries { entries, all }: Entries) -> Read {
        let mut read = Read::default();
        let mut next = None;
        let mut named = false;
        for (writer, entry) in entries {
            let room = self.server.as_mut().and_then(|s| s.room.as_mut());
            let Some(room) = room else { return read };
            match room.read.read(writer, entry) {
                Some(Said::Start(start)) if !room.mine => room.held = Some((start, Vec::new())),
                Some(Said::Joined { person, replica }) if person == room.person => {
                    room.joined = true;
                    if let Some((start, batches)) = room.held.take() {
                        let mut live = Live::open(replica, start, batches);
                        if room.carries {
                            live.carry(&self.live, now());
                        }
                        self.open(live);
                        read.entered = true;
                    }
                }
                Some(Said::Batch(batch)) if room.joined => {
                    let types = batch.ops.iter().any(|op| matches!(op, Op::Text { .. }));
                    if types && batch.replica != self.live.replica() {
                        self.company.typed.insert(batch.replica, now());
                    }
                    let news = self.live.receive(&batch);
                    if news.blocks || !news.committed.is_empty() {
                        self.keep_committed(&news.committed);
                    }
                    read.news.push(news);
                }
                Some(Said::Batch(batch)) => {
                    if let Some((_, batches)) = &mut room.held {
                        batches.push(batch);
                    }
                }
                Some(Said::Next(log)) => next = Some(log),
                Some(Said::Named { me, name }) => {
                    named |= me == self.company.me();
                    self.names.insert(me, name);
                }
                Some(Said::Ran(ran)) => {
                    let id = ran.cell;
                    if self.shelf.take_run(ran) {
                        read.ran.push(id);
                    }
                }
                _ => {}
            }
        }
        if let Some(room) = self.server.as_mut().and_then(|s| s.room.as_mut())
            && all
        {
            room.caught = true;
            room.sent = 0;
            room.named = named;
        }
        if let Some(next) = next {
            self.go_on(next);
        } else if read.entered {
            self.shorten();
        }
        self.send();
        read
    }

    /// Follows the notebook into another log.
    fn go_on(&mut self, log: LogId) {
        let Some(server) = &mut self.server else {
            return;
        };
        let Some(old) = &server.room else { return };
        let (id, made) = (old.id, old.made.clone());
        let carries = old.joined || old.carries;
        if old.next.is_some_and(|(next, _)| next == log) {
            server.list(&Listing::Moved { id, log });
        }
        server.leave();
        // What was on its way went to the log that ended.
        self.shelf.lose();
        let room = Room {
            carries,
            made,
            ..Room::new(id, log)
        };
        server.enter(room, None);
    }

    /// Begins a new log if this one is long.
    fn shorten(&mut self) {
        let Some(server) = &mut self.server else {
            return;
        };
        let Some(room) = &mut server.room else { return };
        let taken = room.read.taken();
        if taken > LONG && self.live.pending().next().is_none() {
            let next = log::new_log();
            let document = self.live.document();
            let start = Entry::Start(document.clone());
            let runs = self.shelf.runs(document);
            // Those who are here say theirs there themselves.
            let mut names = self.names.clone();
            names.retain(|me, _| {
                let by = |entry: &Entry| matches!(entry, Entry::Ran(ran) if ran.by == *me);
                runs.iter().any(by)
            });
            let names = names.into_iter();
            let names: Vec<_> = names.map(|(me, name)| Entry::Named { me, name }).collect();
            let hello = std::iter::once(&start).chain(&names).chain(&runs);
            let hello = hello.map(log::write);
            server.feed.follow(next, hello.collect());
            room.next = Some((next, taken));
        }
    }

    /// Asks for the pieces of a result that aren't here. Returns whether one can't be found.
    pub fn need(&mut self, pieces: &[results::Piece]) -> bool {
        let place = self.server.as_ref().and_then(Server::place);
        self.shelf.need(pieces, place)
    }

    /// Tells the others what is done here, if it is new to them. Returns how long to wait before
    /// doing so, if it was too soon.
    pub fn say(&mut self, doing: Doing) -> Option<Duration> {
        let (feed, id, _) = self.server.as_ref()?.place()?;
        let (log, replica) = (presence::log_of(id), self.live.replica());
        let wait = self.company.say(feed, log, replica, doing, now());
        wait.map(Duration::from_millis)
    }
}

fn parse(records: Vec<Record>, all: bool) -> Entries {
    let entries = records.into_iter();
    let entries = entries.filter_map(|record| Some((record.writer, log::parse(&record.body)?)));
    Entries {
        entries: entries.collect(),
        all,
    }
}
