//! What a guest knows of the notebook, and does in it.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_channel::Sender;
use futures_lite::future::block_on;
use metor_proto::types::Timestamp;
use metor_text::Bias;
use metor_time::{ParseContext, TimeContext, TimeRangeSpec, parse_range};
use web_time::Instant;

use super::Visitor;
use crate::document::{Cell, CellId, Content, Document, Edit, Landing};
use crate::extent;
use crate::feed::{Feed, Heard};
use crate::kept::{self, Packed};
use crate::live::Live;
use crate::peer::{self, Happened, Peer};
use crate::presence::Doing;
use crate::program::Program;
use crate::python::{self, Checked, Python, Results};
use crate::query;
use crate::results::Outcome;
use crate::shelf::Run;
use crate::sql::{Failure, Rows, Source};

/// How long the caret stays where something was typed.
const CARET: Duration = Duration::from_secs(10);
/// How often to look after the others and the stored results.
const EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub(super) enum State {
    Opening,
    Here,
    /// It isn't in the notebook, or not any more, and this says why.
    Ended(String),
}

/// What a cell has to show.
#[derive(Clone, Debug)]
pub enum Answer {
    /// It never ran, or there is nothing in it to run.
    Never,
    /// It is running, or its result is on its way.
    Waiting,
    Rows(Arc<Rows>),
    Failed(String),
    Python(python::Outcome),
}

/// How a cell stands, without its rows.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Never,
    Running,
    /// How many rows it has, and whether there were more.
    Rows(usize, bool),
    Failed(String),
    /// How many plots it drew, and what went wrong in it.
    Python(usize, Vec<String>),
}

/// Why a text couldn't be replaced.
#[derive(Clone, Debug, PartialEq)]
pub enum Miss {
    /// There is no such cell, or it has no text.
    NoCell,
    /// The cell doesn't have it. This is what it has.
    Absent(String),
    /// The cell has it this many times.
    Several(usize),
}

/// What was undone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Undone {
    /// Something typed in this cell. It isn't run.
    Text(CellId),
    /// A change of blocks.
    Blocks,
}

/// Something that ended elsewhere.
pub(super) enum Done {
    /// When the telemetry is, for queries that use the time range.
    Extent(
        Vec<(CellId, u64)>,
        Result<Option<Range<Timestamp>>, Failure>,
    ),
    Rows {
        id: CellId,
        ticket: u64,
        run: Run,
        result: Result<Rows, Failure>,
    },
    Python {
        python: Box<Python>,
        checked: HashMap<CellId, Checked>,
        outcomes: Option<HashMap<CellId, python::Outcome>>,
        recipe: u64,
        took: Duration,
        store: bool,
    },
}

/// A query that runs.
struct Busy {
    ticket: u64,
    /// What it runs.
    recipe: Option<u64>,
}

type Waiter = Box<dyn FnMut(&mut Desk) -> bool + Send>;

pub struct Desk {
    addr: SocketAddr,
    name: String,
    peer: Peer,
    state: State,
    /// What to begin the notebook with, if it is to be made.
    first: Option<Document>,
    waiters: Vec<Waiter>,
    tell: Sender<Done>,
    /// The end of the telemetry when it was first asked for.
    session: Option<Timestamp>,
    /// What each cell shows, and the run that left it.
    results: HashMap<CellId, (Run, Answer)>,
    /// The queries that couldn't be asked, whose results aren't stored.
    unreached: HashSet<CellId>,
    busy: HashMap<CellId, Busy>,
    tickets: u64,
    /// Away while it runs.
    python: Option<Box<Python>>,
    /// Whether something changed for the Python cells since they last began to run.
    stale: bool,
    /// Ends the current run of the Python cells.
    stop: Arc<AtomicBool>,
    checked: HashMap<CellId, Checked>,
    doing: Doing,
    acted: Instant,
    /// What was changed here, last first to undo.
    steps: Vec<Undone>,
    looked: Instant,
}

impl Desk {
    pub(super) fn new(
        addr: SocketAddr,
        feed: Feed,
        name: String,
        who: Visitor,
        first: Option<Document>,
        tell: Sender<Done>,
    ) -> Self {
        let mut peer = Peer::new(who.me, Some(feed));
        if let Some(name) = who.name {
            peer.call_me(name);
        }
        Self {
            addr,
            name,
            peer,
            state: State::Opening,
            first,
            waiters: Vec::new(),
            tell,
            session: None,
            results: HashMap::new(),
            unreached: HashSet::new(),
            busy: HashMap::new(),
            tickets: 0,
            python: Some(Box::default()),
            stale: false,
            stop: Arc::default(),
            checked: HashMap::new(),
            doing: Doing::Reading(None),
            acted: Instant::now(),
            steps: Vec::new(),
            looked: Instant::now(),
        }
    }

    pub(super) fn state(&self) -> &State {
        &self.state
    }

    /// Why this is no longer in the notebook, if it isn't.
    pub fn ended(&self) -> Option<&str> {
        match &self.state {
            State::Ended(why) => Some(why),
            _ => None,
        }
    }

    /// The notebook's name, which others may change.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn document(&self) -> &Document {
        self.peer.live.document()
    }

    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    /// The notebook's time range, as it is written.
    pub fn range(&self) -> String {
        let range = self.document().range().map(str::to_string);
        range.unwrap_or_else(|| TimeRangeSpec::default().to_string())
    }

    /// Whether a cell was edited since it last ran.
    pub fn is_edited(&self, id: CellId) -> bool {
        match self.document().cell(id).map(|cell| &cell.content) {
            Some(Content::Sql { text, .. } | Content::Python { text }) => {
                text != self.peer.committed(id)
            }
            _ => false,
        }
    }

    /// How a cell stands. This asks for nothing.
    pub fn status(&self, id: CellId) -> Status {
        if self.busy.contains_key(&id) {
            return Status::Running;
        }
        match self.results.get(&id).map(|(_, answer)| answer) {
            Some(Answer::Rows(rows)) => return Status::Rows(rows.count, rows.truncated),
            Some(Answer::Failed(why)) => return Status::Failed(why.clone()),
            Some(Answer::Python(outcome)) => {
                let replays = outcome.replays.iter();
                let mut wrong: Vec<String> = replays
                    .filter_map(|(name, done)| failed(name, done.rows.as_ref().err()?))
                    .collect();
                let ran = outcome.ran.iter();
                wrong.extend(ran.clone().flat_map(|ran| ran.errors.clone()));
                return Status::Python(ran.map(|ran| ran.charts.len()).sum(), wrong);
            }
            _ => {}
        }
        match self.peer.shelf.latest(id).map(|ran| &ran.outcome) {
            None => Status::Never,
            Some(Outcome::Rows(rows)) => Status::Rows(rows.count as usize, rows.truncated),
            Some(Outcome::Failed(why)) => Status::Failed(why.clone()),
            Some(Outcome::Python { replays, ran }) => {
                let replays = replays.iter();
                let mut wrong: Vec<String> = replays
                    .filter_map(|replay| failed(&replay.name, replay.rows.as_ref().err()?))
                    .collect();
                let ran = ran.iter();
                wrong.extend(ran.clone().flat_map(|ran| ran.errors.clone()));
                Status::Python(ran.map(|ran| ran.charts.len()).sum(), wrong)
            }
        }
    }

    /// The run that left what a cell shows.
    pub fn shown_run(&self, id: CellId) -> Option<Run> {
        let shown = self.results.get(&id).map(|(run, _)| *run);
        shown.or_else(|| self.peer.shelf.latest(id).map(Run::of))
    }

    /// Whether what a cell shows is of something else than what it, and those it uses, say now.
    /// So it is after an edit that isn't run, and after Python that didn't compile.
    pub fn is_outdated(&self, id: CellId) -> bool {
        let range = self.range();
        let now = self.peer.program(&range).recipe(id);
        self.shown_run(id)
            .is_some_and(|run| Some(run.recipe) != now)
    }

    /// What the compiler said of a Python cell when it last ran here.
    pub fn checked(&self, id: CellId) -> Option<&Checked> {
        self.checked.get(&id)
    }

    /// Whether there are changes that the server lacks.
    pub fn has_unsent(&self) -> bool {
        self.peer.has_unsent()
    }

    /// Whether nothing runs, and all of it is stored.
    pub fn is_settled(&self) -> bool {
        self.busy.is_empty() && !self.stale && self.python.is_some() && !self.has_unsent()
    }

    pub(super) fn wait(&mut self, waiter: Waiter) {
        self.waiters.push(waiter);
    }

    pub(super) fn leave(&mut self) {
        self.peer.leave();
        self.stop.store(true, Ordering::Relaxed);
        if self.ended().is_none() {
            self.state = State::Ended("It was left.".into());
        }
    }

    // What is heard.

    pub(super) fn hear(&mut self, heard: Heard) {
        match self.peer.hear(heard) {
            Happened::Nothing | Happened::Pieces => {}
            Happened::Named(name) => self.name = name,
            Happened::Ended(why) => {
                self.leave();
                self.state = State::Ended(why.into());
            }
            Happened::Listed => self.enter(),
            Happened::Entries(entries) => {
                let read = self.peer.read(entries);
                if read.entered {
                    self.steps.clear();
                }
                for id in read.ran {
                    self.busy.remove(&id);
                    self.results.remove(&id);
                }
                self.forget_others();
            }
        }
    }

    fn enter(&mut self) {
        if self.state != State::Opening || !self.peer.is_listed() || self.peer.is_shared() {
            return;
        }
        let name = self.name.clone();
        if let Some(first) = &self.first {
            if self.peer.is_taken(&name) {
                self.state = State::Ended(format!("There is already a notebook called {name}."));
                return;
            }
            self.peer.open(peer::copy(first));
            self.peer.share(name, &TimeRangeSpec::default().to_string());
        } else if self.peer.enter(&name) == Some(false) {
            let names = self.peer.names().join(", ");
            let there = match names.is_empty() {
                true => "There are none.".to_string(),
                false => format!("There are: {names}."),
            };
            self.state = State::Ended(format!("There is no notebook called {name}. {there}"));
        }
    }

    /// Drops what was of cells that are gone, and runs that others' changes overtook: whoever
    /// makes a change runs it.
    fn forget_others(&mut self) {
        let range = self.range();
        let program = self.peer.program(&range);
        let there = |id: &CellId| program.document.cell(*id).is_some();
        self.busy
            .retain(|id, busy| there(id) && program.recipe(*id) == busy.recipe);
        self.results.retain(|id, _| there(id));
        self.checked.retain(|id, _| there(id));
    }

    /// Does what is due.
    pub(super) fn tend(&mut self) {
        if self.state == State::Opening && self.peer.is_ready() {
            self.state = State::Here;
            if self.first.take().is_some() {
                self.start_all();
            }
        }
        if self.state == State::Here {
            self.run_python();
            if self.looked.elapsed() >= EVERY {
                self.looked = Instant::now();
                self.peer.company.greet_again();
                self.peer.company.forget_silent(peer::now());
                self.peer.shelf.tidy();
            }
            if let Doing::Typing { cell, .. } = self.doing
                && self.acted.elapsed() >= CARET
            {
                self.doing = Doing::Reading(Some(cell));
            }
            // What is said too soon is said at the next tick.
            self.peer.say(self.doing.clone());
        }
        let mut waiters = std::mem::take(&mut self.waiters);
        waiters.retain_mut(|waiter| !waiter(self));
        self.waiters.append(&mut waiters);
    }

    // What is changed.

    fn point_at(&mut self, doing: Doing) {
        self.doing = doing;
        self.acted = Instant::now();
    }

    /// Shows the others that this looks at a cell. If it just typed there, the caret stays.
    pub fn look_at(&mut self, id: CellId) {
        if matches!(self.doing, Doing::Typing { cell, .. } if cell == id) {
            return;
        }
        self.point_at(Doing::Reading(Some(id)));
    }

    /// Replaces `old`, which a cell has to have once, with `new`. An empty cell has the empty
    /// text once. What was typed runs only with [`run`](Self::run).
    pub fn replace(&mut self, id: CellId, old: &str, new: &str) -> Result<(), Miss> {
        let text = self.document().cell(id).and_then(|c| c.content.text());
        let text = text.ok_or(Miss::NoCell)?;
        let at = match text.matches(old).count() {
            _ if old.is_empty() && !text.is_empty() => return Err(Miss::Absent(text.into())),
            0 => return Err(Miss::Absent(text.into())),
            1 => text.find(old).unwrap_or(0),
            several => return Err(Miss::Several(several)),
        };
        if old == new {
            return Ok(());
        }
        // Only what differs is typed, so that others' carets and changes in the rest hold.
        let same = |a: &str, b: &str| {
            let pairs = a.chars().zip(b.chars());
            pairs
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a.len_utf8())
                .sum::<usize>()
        };
        let head = same(old, new);
        let (rest, typed) = (&old[head..], &new[head..]);
        let pairs = rest.chars().rev().zip(typed.chars().rev());
        let tail: usize = pairs
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        let range = at + head..at + old.len() - tail;
        let typed = typed[..typed.len() - tail].to_string();
        let end = range.start + typed.len();
        self.peer.change(|live| {
            live.end_typing(id);
            live.type_in(id, &[(range, &typed)], peer::now());
            live.end_typing(id);
        });
        self.steps.push(Undone::Text(id));
        self.show_caret(id, end);
        Ok(())
    }

    fn show_caret(&mut self, cell: CellId, at: usize) {
        if let Some(doc) = self.peer.live.text(cell) {
            let head = doc.anchor(at, Bias::Left);
            let tail = head;
            self.point_at(Doing::Typing { cell, tail, head });
        }
    }

    /// Changes blocks, and runs what that changes something for. Returns whether it did
    /// anything.
    fn change<R>(&mut self, change: impl FnOnce(&mut Live) -> R) -> bool {
        let (document, before) = (self.document().clone(), self.recipes());
        self.peer.change(change);
        if *self.document() == document {
            return false;
        }
        self.forget_others();
        let after = self.recipes();
        let changed = after.iter().filter(|(id, now)| before.get(id) != Some(now));
        let changed: Vec<CellId> = changed.map(|(id, _)| *id).collect();
        self.stale |= before != after;
        self.start(changed);
        true
    }

    /// Adds a block after `after`, or first, and runs it.
    pub fn add(
        &mut self,
        after: Option<CellId>,
        beside: bool,
        content: Content,
    ) -> Result<CellId, String> {
        if let Content::Sql { name, .. } = &content {
            if !query::is_name(name) {
                return Err(format!("{name:?} can't be the name of a result."));
            }
            let range = self.range();
            let program = self.peer.program(&range);
            if program.named(name).is_some() || program.replays().contains_key(name) {
                return Err(format!("There is already a result called {name}."));
            }
        }
        if after.is_some_and(|id| self.document().cell(id).is_none()) {
            return Err("The cell to add it after is gone.".into());
        }
        let beside = beside && after.is_some();
        let cell = Cell {
            beside,
            ..Cell::new(content)
        };
        let id = cell.id;
        self.change(|live| live.edit([Edit::Insert { after, cell }]));
        self.steps.push(Undone::Blocks);
        self.look_at(id);
        Ok(id)
    }

    /// Deletes blocks, as one step to undo. Returns whether any was there.
    pub fn remove(&mut self, ids: &[CellId]) -> bool {
        self.rearrange(|document| {
            let layout = document.layout().into_iter();
            let rows =
                layout.map(|row| row.into_iter().filter(|cell| !ids.contains(cell)).collect());
            rows.filter(|row: &Vec<CellId>| !row.is_empty()).collect()
        })
    }

    /// Moves blocks. Returns whether that changed anything.
    pub fn move_to(&mut self, ids: &[CellId], to: Landing) -> bool {
        let moved = self.rearrange(|document| document.moved(ids, to));
        if moved && let Some(id) = ids.first() {
            self.look_at(*id);
        }
        moved
    }

    fn rearrange(&mut self, rows: impl FnOnce(&Document) -> Vec<Vec<CellId>>) -> bool {
        let document = self.document();
        let edits = document.arrange(&rows(document), &[]);
        let changed = !edits.is_empty() && self.change(|live| live.edit(edits));
        if changed {
            self.steps.push(Undone::Blocks);
        }
        changed
    }

    /// Takes back the last change made here, but not what others did since.
    pub fn undo(&mut self) -> Option<Undone> {
        while let Some(step) = self.steps.pop() {
            let undone = match step {
                Undone::Text(id) => {
                    let changes = self.peer.change(|live| live.undo_typing(id));
                    if let Some(last) = changes.last() {
                        self.show_caret(id, last.range.start + last.text.len());
                    }
                    !changes.is_empty()
                }
                Undone::Blocks => self.change(|live| live.undo()),
            };
            if undone {
                return Some(step);
            }
        }
        None
    }

    // What runs.

    fn recipes(&self) -> HashMap<CellId, u64> {
        let range = self.range();
        let program = self.peer.program(&range);
        let cells = program.document.cells().iter();
        let recipes = cells.filter_map(|cell| Some((cell.id, program.recipe(cell.id)?)));
        recipes.collect()
    }

    /// Runs a cell with its text as it is now, and those that use its result. Returns whether
    /// it is one that runs.
    pub fn run(&mut self, id: CellId) -> bool {
        let range = self.range();
        let mut ids = vec![id];
        match self.document().cell(id).map(|cell| &cell.content) {
            Some(Content::Sql { .. }) => {
                self.peer.commit(id);
                ids.extend(self.peer.program(&range).users(id));
            }
            Some(Content::Python { .. }) => {
                self.peer.commit(id);
                self.stale = true;
                self.stop.store(true, Ordering::Relaxed);
            }
            _ => return false,
        }
        self.look_at(id);
        self.start(ids);
        true
    }

    /// Runs every cell with its text as it is now.
    pub fn run_all(&mut self) {
        let ids: Vec<CellId> = self.document().cells().iter().map(|cell| cell.id).collect();
        for id in ids {
            self.peer.commit(id);
        }
        self.start_all();
    }

    fn start_all(&mut self) {
        let ids = self.document().cells().iter().map(|cell| cell.id);
        self.start(ids.collect());
        self.stale = true;
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Runs those of `ids` that are queries.
    fn start(&mut self, ids: Vec<CellId>) {
        let range = self.range();
        let program = self.peer.program(&range);
        let queries = program.picked(|id, text| ids.contains(&id) && !text.trim().is_empty());
        let empty = program.picked(|id, text| ids.contains(&id) && text.trim().is_empty());
        let ranged = program.ranged();
        let recipes: Vec<_> = queries.iter().map(|id| program.recipe(*id)).collect();
        for id in empty {
            self.busy.remove(&id);
            self.results.remove(&id);
            self.peer.shelf.clear(id);
        }
        let mut tickets = Vec::new();
        for (id, recipe) in queries.into_iter().zip(recipes) {
            self.tickets += 1;
            let ticket = self.tickets;
            self.busy.insert(id, Busy { ticket, recipe });
            tickets.push((id, ticket));
        }
        if !tickets.iter().any(|(id, _)| ranged.contains(id)) {
            return self.launch(tickets, None);
        }
        let (addr, tell) = (self.addr, self.tell.clone());
        stellarator::spawn(async move {
            let _ = tell.try_send(Done::Extent(tickets, extent::fetch(addr).await));
        });
    }

    fn holds(&self, id: CellId, ticket: u64) -> bool {
        self.busy.get(&id).is_some_and(|busy| busy.ticket == ticket)
    }

    /// The time range now, for telemetry in `extent`.
    fn resolve(&mut self, extent: Option<Range<Timestamp>>) -> Option<Range<i64>> {
        let end = extent.as_ref().map(|extent| extent.end);
        self.session = self.session.or(end);
        let context = TimeContext {
            extent,
            live: end.or_else(|| Some(Timestamp::now())),
            session: self.session,
            ..TimeContext::default()
        };
        let range = parse_range(&self.range(), &ParseContext::utc()).ok()?;
        let range = range.resolve(&context).ok()?;
        Some(range.start.0..range.end.0)
    }

    fn launch(&mut self, tickets: Vec<(CellId, u64)>, resolved: Option<Range<i64>>) {
        for (id, ticket) in tickets {
            if !self.holds(id, ticket) {
                continue;
            }
            let range = self.range();
            let program = self.peer.program(&range);
            let recipe = program.recipe(id).unwrap_or_default();
            let query = program.query(id, resolved.clone());
            let ranged = !matches!(query, Ok((_, false)));
            let used = resolved.clone().filter(|_| ranged);
            let used = used.map(|range| (range.start, range.end));
            let me = self.peer.company.me();
            let run = move |took| Run::new(recipe, used, me, took);
            let query = match query {
                Ok((query, _)) => query,
                Err(err) => {
                    self.busy.remove(&id);
                    self.take_rows(id, run(Duration::ZERO), Err(Failure::Refused(err)));
                    continue;
                }
            };
            let (source, tell) = (Source::Remote(self.addr), self.tell.clone());
            stellarator::spawn(async move {
                let began = Instant::now();
                let result = source.run(query).await;
                let run = run(began.elapsed());
                let _ = tell.try_send(Done::Rows {
                    id,
                    ticket,
                    run,
                    result,
                });
            });
        }
    }

    pub(super) fn done(&mut self, done: Done) {
        match done {
            Done::Extent(tickets, Ok(extent)) => {
                let range = self.resolve(extent);
                self.launch(tickets, range);
            }
            Done::Extent(tickets, Err(failure)) => {
                let why = String::from(failure);
                for (id, ticket) in tickets {
                    if self.holds(id, ticket) {
                        self.busy.remove(&id);
                        let run = Run::new(0, None, self.peer.company.me(), Duration::ZERO);
                        self.take_rows(id, run, Err(Failure::Unreached(why.clone())));
                    }
                }
            }
            Done::Rows {
                id,
                ticket,
                run,
                result,
            } => {
                if self.holds(id, ticket) {
                    self.busy.remove(&id);
                    self.take_rows(id, run, result);
                }
            }
            Done::Python {
                python,
                checked,
                outcomes,
                recipe,
                took,
                store,
            } => {
                self.python = Some(python);
                self.checked = checked;
                let run = Run::new(recipe, None, self.peer.company.me(), took);
                for (id, outcome) in outcomes.into_iter().flatten() {
                    if self.document().cell(id).is_some() {
                        let packed = store.then(|| kept::pack_python(&outcome));
                        self.take(id, run, Answer::Python(outcome), packed);
                    }
                }
                self.peer.send();
            }
        }
    }

    fn take_rows(&mut self, id: CellId, run: Run, result: Result<Rows, Failure>) {
        self.unreached.remove(&id);
        let (answer, packed) = match result {
            Ok(rows) => {
                let packed = kept::pack_rows(Ok(&rows));
                (Answer::Rows(Arc::new(rows)), Some(packed))
            }
            Err(Failure::Refused(why)) => {
                let packed = kept::pack_rows(Err(why.clone()));
                (Answer::Failed(why), Some(packed))
            }
            // It says nothing of the query, so nobody else is to see it.
            Err(Failure::Unreached(why)) => {
                self.unreached.insert(id);
                (Answer::Failed(why), None)
            }
        };
        self.take(id, run, answer, packed);
        self.peer.send();
        let range = self.range();
        let read = self.peer.program(&range).read_by_python();
        self.stale |= read.contains(&id);
    }

    fn take(&mut self, id: CellId, run: Run, answer: Answer, packed: Option<Packed>) {
        self.results.insert(id, (run, answer));
        self.peer.shelf.ran(id, packed.is_some());
        if let Some(packed) = packed {
            self.peer.shelf.store(id, run, packed);
        }
    }

    /// Runs the Python cells if something changed for them, and the rows they need are here.
    fn run_python(&mut self) {
        if !self.stale || self.python.is_none() {
            return;
        }
        let range = self.range();
        let program = self.peer.program(&range);
        let texts = program.python().map(|(id, text)| (id, text.to_string()));
        let texts: Vec<(CellId, String)> = texts.collect();
        if texts.is_empty() {
            self.stale = false;
            return;
        }
        let recipe = program.python_recipe();
        let read = program.read_by_python();
        let mut results = Results::new();
        let (mut waits, mut never) = (false, Vec::new());
        for id in &read {
            let Some(Content::Sql { name, .. }) = self.document().cell(*id).map(|c| &c.content)
            else {
                continue;
            };
            let name = name.clone();
            let result = match self.answer(*id) {
                Answer::Rows(rows) => Ok(rows),
                Answer::Failed(_) | Answer::Python(_) => Err(format!("{name} has an error.")),
                Answer::Never => {
                    if !self.peer.committed(*id).trim().is_empty() {
                        never.push(*id);
                    }
                    Err(format!("Waiting for {name}."))
                }
                Answer::Waiting => {
                    waits = true;
                    continue;
                }
            };
            results.entry(name).or_insert(result);
        }
        if !never.is_empty() {
            return self.start(never);
        }
        if waits {
            return;
        }
        let Some(mut python) = self.python.take() else {
            return;
        };
        self.stale = false;
        self.stop = Arc::default();
        let store = !read.iter().any(|id| self.unreached.contains(id));
        let (stop, tell) = (self.stop.clone(), self.tell.clone());
        // It computes for long, and the others are to be heard meanwhile.
        std::thread::spawn(move || {
            let began = Instant::now();
            let cells: Vec<_> = texts.iter().map(|(id, text)| (*id, &text[..])).collect();
            let checked = python.check(&cells, &results);
            let turn = || std::future::ready(());
            let outcomes = block_on(python.run(&cells, &results, &stop, turn));
            let _ = tell.try_send(Done::Python {
                python,
                checked,
                outcomes,
                recipe,
                took: began.elapsed(),
                store,
            });
        });
    }

    /// What a cell shows. What others left is asked for, and is there once it came.
    pub fn answer(&mut self, id: CellId) -> Answer {
        if self.busy.contains_key(&id) {
            return Answer::Waiting;
        }
        if let Some((_, answer)) = self.results.get(&id) {
            return answer.clone();
        }
        let Some(ran) = self.peer.shelf.latest(id).cloned() else {
            return Answer::Never;
        };
        let batch = |id| self.peer.shelf.batch(id);
        let answer = match &ran.outcome {
            Outcome::Failed(why) => Some(Answer::Failed(why.clone())),
            Outcome::Rows(stored) => kept::unpack_rows(stored, batch)
                .filter(|rows| rows.count == stored.count as usize)
                .map(|rows| Answer::Rows(Arc::new(rows))),
            Outcome::Python { replays, ran } => {
                kept::unpack_python(replays, ran.as_ref(), batch).map(Answer::Python)
            }
        };
        let answer = match answer {
            Some(answer) => answer,
            None if self.peer.need(&ran.outcome.pieces()) => {
                Answer::Failed("The stored rows can't be found. Run it again.".into())
            }
            None => return Answer::Waiting,
        };
        self.peer.shelf.shown(id);
        self.results.insert(id, (Run::of(&ran), answer.clone()));
        answer
    }

    /// What the cells run.
    pub fn program<'a>(&'a self, range: &'a str) -> Program<'a> {
        self.peer.program(range)
    }
}

fn failed(replay: &str, why: &str) -> Option<String> {
    Some(format!("{replay}: {why}"))
}
