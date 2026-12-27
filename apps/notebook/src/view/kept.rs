//! Keeps on the server what cells leave, and shows what they left when others ran them.
//!
//! Whoever changes a cell runs it, and stores the result: first its rows, in pieces, and then
//! a [`Ran`] in the notebook's log that says where they are.

use std::collections::HashSet;

use arrow::array::RecordBatch;

use super::*;
use crate::feed::AROUND;
use crate::kept::{self, Packed};
use crate::log::{self, Entry, LogId};
use crate::results::{self, Outcome, Piece, PieceId, Ran};

/// How long after a query couldn't reach the database it is tried again.
const AGAIN: Duration = Duration::from_secs(3);
/// The time range is dragged through many values, so results wait until it rests.
const REST: Duration = Duration::from_secs(1);
/// How long a piece stays that no result needs yet.
const SPARE: Duration = Duration::from_secs(30);
/// How many pieces are asked for at once.
const AT_ONCE: usize = 8;

/// Which run a cell shows.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Run {
    recipe: u64,
    range: Option<(i64, i64)>,
    by: u64,
    at: i64,
    took: u64,
}

impl Run {
    pub fn took(self) -> Duration {
        Duration::from_micros(self.took)
    }

    fn is(self, ran: &Ran) -> bool {
        (self.by, self.at) == (ran.by, ran.at)
    }
}

/// A piece of some result.
struct Held {
    /// Where it is in the log, if it is.
    at: Option<i64>,
    batch: Option<RecordBatch>,
    since: Instant,
}

/// A result on its way to the server.
struct Storing {
    ran: Ran,
    pieces: HashMap<PieceId, Vec<u8>>,
    /// The pieces sent on this connection.
    sent: HashSet<PieceId>,
    /// Whether `ran` was.
    said: bool,
}

/// The stored results of the notebook that is open.
#[derive(Default)]
pub(super) struct Kept {
    /// The last run of each cell.
    latest: HashMap<CellId, Ran>,
    /// The cells whose last run is still to be shown.
    due: HashSet<CellId>,
    held: HashMap<PieceId, Held>,
    /// The pieces asked for, by their times, and how far around those.
    asked: HashMap<i64, (PieceId, i64)>,
    /// Those that aren't where they should be.
    missing: HashSet<PieceId>,
    /// The queries whose every row is needed.
    wanted: HashSet<CellId>,
    outbox: Vec<Storing>,
    /// When the time range last moved here.
    pub moved: Option<Instant>,
}

impl Kept {
    /// Whether there are results that the server lacks.
    pub fn has_unsent(&self) -> bool {
        !self.outbox.is_empty()
    }

    /// Notes that the connection is gone, and with it what was on its way.
    pub fn lose(&mut self) {
        self.asked.clear();
        for storing in &mut self.outbox {
            storing.sent.clear();
            storing.said = false;
        }
    }

    /// The runs that a log to go on in begins with.
    pub fn runs(&self, document: &Document) -> Vec<Entry> {
        let cells = document.cells().iter();
        let runs = cells.filter_map(|cell| self.latest.get(&cell.id));
        runs.cloned().map(Entry::Ran).collect()
    }

    /// Notes that a cell ran here, which is newer than what is stored.
    pub fn ran(&mut self, id: CellId) {
        self.due.remove(&id);
    }

    fn batch(&self, id: PieceId) -> Option<RecordBatch> {
        self.held.get(&id)?.batch.clone()
    }

    fn hold(&mut self, at: Option<i64>, bytes: &[u8]) {
        let id = PieceId::of(bytes);
        let held = self.held.entry(id).or_insert_with(|| Held {
            at: None,
            batch: None,
            since: Instant::now(),
        });
        held.at = at.or(held.at);
        held.since = Instant::now();
        let own = self.outbox.iter().any(|s| s.pieces.contains_key(&id));
        if held.batch.is_none() && !own {
            held.batch = kept::read_piece(bytes);
        }
        self.missing.remove(&id);
    }

    /// The latest time known in the log of pieces.
    fn newest(&self) -> i64 {
        let held = self.held.values().filter_map(|held| held.at);
        let stored = self.latest.values().flat_map(|ran| ran.outcome.pieces());
        let stored = stored.map(|piece| piece.at);
        held.chain(stored).max().unwrap_or(i64::MIN)
    }

    /// Forgets the pieces that nothing needs.
    fn tidy(&mut self) {
        let stored = self.latest.values().flat_map(|ran| ran.outcome.pieces());
        let needed: HashSet<PieceId> = stored.map(|piece| piece.id).collect();
        let sending = |id: &PieceId| self.outbox.iter().any(|s| s.pieces.contains_key(id));
        self.held
            .retain(|id, held| needed.contains(id) || held.since.elapsed() < SPARE || sending(id));
    }
}

/// `outcome` without the places of its pieces.
fn nowhere(outcome: &Outcome) -> Outcome {
    let mut outcome = outcome.clone();
    let rows = outcome.rows_mut().into_iter();
    rows.flat_map(|rows| &mut rows.pieces)
        .for_each(|piece| piece.at = 0);
    outcome
}

fn hash(text: &str) -> u64 {
    PieceId::of(text.as_bytes()).short()
}

fn microseconds() -> i64 {
    metor_proto::types::Timestamp::now().0
}

/// How long ago something was, in words.
fn ago(at: i64) -> String {
    let minutes = (microseconds() - at).max(0) / 60_000_000;
    match minutes {
        0 => "just now".to_string(),
        1..60 => format!("{minutes} min ago"),
        60..2880 => format!("{} h ago", minutes / 60),
        _ => format!("{} days ago", minutes / 1440),
    }
}

impl NotebookView {
    /// What running a cell depends on: its text, what it uses of other cells, and the time
    /// range as it is written. `None` for a cell that doesn't run.
    pub(super) fn recipe(&self, id: CellId) -> Option<u64> {
        match &self.live.document().cell(id)?.content {
            Content::Sql { name, .. } => {
                let queries = self.queries();
                let text = &self.cells.get(&id)?.committed;
                let ranged = query::uses(text, &queries).range;
                let range = if ranged { &self.range[..] } else { "" };
                let query = query::compose(text, &queries, Some(0..0));
                let named = self.named(name) == Some(id);
                Some(hash(&format!("{named} {range} {query:?}")))
            }
            Content::Python { .. } => Some(self.python_recipe()),
            _ => None,
        }
    }

    /// Python cells use each other's definitions, so what one leaves depends on all.
    pub(super) fn python_recipe(&self) -> u64 {
        let cells = self.live.document().cells().iter();
        let cells = cells.filter(|cell| matches!(cell.content, Content::Python { .. }));
        let cells = cells.filter_map(|cell| self.cells.get(&cell.id));
        let mut texts: Vec<_> = cells.map(|cell| &cell.committed[..]).collect();
        texts.sort_unstable();
        hash(&format!("{texts:?}"))
    }

    /// A run that ended here just now.
    pub(super) fn ran_here(&self, recipe: u64, range: Option<(i64, i64)>, took: Duration) -> Run {
        Run {
            recipe,
            range,
            by: self.company.me(),
            at: microseconds(),
            took: took.as_micros() as u64,
        }
    }

    pub(super) fn is_own(&self, run: Run) -> bool {
        run.by == self.company.me()
    }

    /// Notes which of the results shown are of something else than what the cells say now.
    pub(super) fn judge(&mut self) {
        let ids: Vec<CellId> = self.cells.keys().copied().collect();
        for id in ids {
            let recipe = self.recipe(id);
            if let Some(cell) = self.cells.get_mut(&id) {
                cell.outdated = cell.run.is_some_and(|run| Some(run.recipe) != recipe);
            }
        }
    }

    /// Stores the results that are new here.
    pub(super) fn store_results(&mut self) {
        if !self.is_shared() || self.kept.moved.is_some_and(|at| at.elapsed() < REST) {
            return;
        }
        self.kept.moved = None;
        let ids: Vec<CellId> = self.cells.keys().copied().collect();
        for id in ids {
            let Some(cell) = self.cells.get_mut(&id) else {
                continue;
            };
            let Some(run) = cell.run.filter(|_| cell.unstored) else {
                continue;
            };
            if cell.output.running.is_some() {
                continue;
            }
            cell.unstored = false;
            let python = cell.drawn.outcome();
            let packed = match (&cell.output.result, python) {
                (_, Some(outcome)) => kept::pack_python(&outcome),
                (Some(Ok(answer)), _) => kept::pack_rows(Ok(&answer.rows)),
                (Some(Err(err)), _) => kept::pack_rows(Err(err.to_string())),
                (None, None) => continue,
            };
            self.store(id, run, packed);
        }
        self.send_results();
    }

    fn store(&mut self, cell: CellId, run: Run, packed: Packed) {
        let Packed { outcome, pieces } = packed;
        // Running Python runs all of its cells, and most leave what they did before.
        let same = |ran: &Ran| ran.recipe == run.recipe && nowhere(&ran.outcome) == outcome;
        let python = matches!(outcome, Outcome::Python { .. });
        if python && self.kept.latest.get(&cell).is_some_and(same) {
            return;
        }
        self.kept.outbox.retain(|storing| storing.ran.cell != cell);
        self.kept.outbox.push(Storing {
            ran: Ran {
                cell,
                recipe: run.recipe,
                range: run.range,
                by: run.by,
                at: run.at,
                took: run.took,
                outcome,
            },
            pieces: pieces.into_iter().collect(),
            sent: HashSet::new(),
            said: false,
        });
    }

    /// Sends what is to be stored: the pieces that aren't yet, and once they are, what they
    /// are of.
    pub(super) fn send_results(&mut self) {
        let Some((feed, id, room)) = self.shared.as_ref().and_then(Shared::ready) else {
            return;
        };
        let pieces = results::log_of(id);
        let after = self.kept.newest();
        let Kept {
            outbox,
            held,
            latest,
            ..
        } = &mut self.kept;
        let stored = latest.values().flat_map(|ran| ran.outcome.pieces());
        let mut places: HashMap<PieceId, i64> = stored.map(|piece| (piece.id, piece.at)).collect();
        places.extend(held.iter().filter_map(|(id, held)| Some((*id, held.at?))));
        for storing in outbox.iter_mut().filter(|storing| !storing.said) {
            let mut whole = true;
            for (id, bytes) in &storing.pieces {
                if !places.contains_key(id) {
                    whole = false;
                    if storing.sent.insert(*id) {
                        feed.put(pieces, after, bytes.clone());
                    }
                }
            }
            if whole {
                let rows = storing.ran.outcome.rows_mut().into_iter();
                for piece in rows.flat_map(|rows| &mut rows.pieces) {
                    piece.at = places[&piece.id];
                }
                storing.said = true;
                feed.push(room, log::write(&Entry::Ran(storing.ran.clone())));
            }
        }
    }

    /// Takes a piece that was stored.
    pub(super) fn take_piece(&mut self, at: Option<i64>, bytes: &[u8], cx: &mut Context<Self>) {
        self.kept.hold(at, bytes);
        self.send_results();
        self.load(cx);
    }

    /// Takes the pieces found around `at`.
    pub(super) fn take_pieces(
        &mut self,
        at: i64,
        found: Vec<(i64, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        for (at, bytes) in found {
            self.kept.hold(Some(at), &bytes);
        }
        if let Some((id, around)) = self.kept.asked.remove(&at)
            && self.kept.batch(id).is_none()
        {
            match AROUND.into_iter().find(|wider| *wider > around) {
                Some(wider) => self.ask_for(Piece { id, at }, wider),
                None => drop(self.kept.missing.insert(id)),
            }
        }
        self.load(cx);
    }

    fn ask_for(&mut self, piece: Piece, around: i64) {
        if let Some((feed, id, _)) = self.shared.as_ref().and_then(Shared::ready) {
            self.kept.asked.insert(piece.at, (piece.id, around));
            feed.fetch(results::log_of(id), piece.at, around);
        }
    }

    /// Takes a run that the notebook's log has.
    pub(super) fn take_run(&mut self, ran: Ran, cx: &mut Context<Self>) {
        let id = ran.cell;
        let outbox = &mut self.kept.outbox;
        let before = outbox.len();
        outbox.retain(|s| (s.ran.cell, s.ran.by, s.ran.at) != (id, ran.by, ran.at));
        let own = outbox.len() < before;
        // What was run here since is stored after it.
        let newer = outbox.iter().any(|storing| storing.ran.cell == id);
        self.kept.latest.insert(id, ran);
        self.kept.wanted.remove(&id);
        if own || newer || self.cells.get(&id).is_some_and(|cell| cell.unstored) {
            return;
        }
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.output.running = None;
        }
        self.kept.due.insert(id);
        self.load(cx);
    }

    /// Shows stored results as far as their pieces are here, and asks for those it lacks.
    pub(super) fn load(&mut self, cx: &mut Context<Self>) {
        if !self.opened {
            return;
        }
        let cells = self.live.document().cells().iter();
        let ids: Vec<CellId> = cells.map(|cell| cell.id).collect();
        for id in ids {
            self.load_cell(id, cx);
        }
    }

    fn load_cell(&mut self, id: CellId, cx: &mut Context<Self>) {
        let Some(cell) = self.cells.get(&id) else {
            return;
        };
        let Some(ran) = self.kept.latest.get(&id) else {
            return;
        };
        let shows = cell.run.is_some_and(|run| run.is(ran));
        if !shows && !self.kept.due.contains(&id) {
            return;
        }
        let answer = match &cell.output.result {
            Some(Ok(answer)) => Some(answer),
            _ => None,
        };
        let whole = match (&ran.outcome, answer) {
            (Outcome::Rows(rows), _) => {
                answer.is_some_and(|answer| answer.rows.count == rows.count as usize)
            }
            _ => true,
        };
        if shows && whole {
            self.kept.due.remove(&id);
            return;
        }
        let ran = ran.clone();
        let run = Run {
            recipe: ran.recipe,
            range: ran.range,
            by: ran.by,
            at: ran.at,
            took: ran.took,
        };
        let batch = |id| self.kept.batch(id);
        let mut lacks: Vec<Piece> = ran.outcome.pieces();
        match &ran.outcome {
            Outcome::Rows(stored) => {
                let all = answer.is_some_and(|answer| answer.more.get())
                    || self.kept.wanted.contains(&id)
                    || self.is_plotted(id);
                if !all {
                    lacks.truncate(1);
                }
                let had = answer.filter(|_| shows).map(|answer| answer.rows.count);
                if let Some(rows) = kept::unpack_rows(stored, batch)
                    && had.is_none_or(|had| rows.count > had)
                {
                    self.show_rows(id, run, rows, stored.count as usize, cx);
                }
            }
            Outcome::Failed(err) => {
                if let Some(cell) = self.cells.get_mut(&id) {
                    cell.output.result = Some(Err(err.clone().into()));
                }
                self.show_run(id, run);
                self.answered(id, false, cx);
            }
            Outcome::Python { replays, ran } => {
                if let Some(outcome) = kept::unpack_python(replays, ran.as_ref(), batch) {
                    self.show(id, outcome, cx);
                    self.show_run(id, run);
                    cx.notify();
                }
            }
        }
        lacks.retain(|piece| self.kept.batch(piece.id).is_none());
        if lacks
            .iter()
            .any(|piece| self.kept.missing.contains(&piece.id))
        {
            if let Some(cell) = self.cells.get_mut(&id)
                && !shows
            {
                let said = "The stored rows can't be found. Run it again.";
                cell.output.result = Some(Err(said.into()));
                cell.run = Some(run);
            }
            return;
        }
        for piece in lacks {
            let asked = &self.kept.asked;
            if asked.len() < AT_ONCE && !asked.contains_key(&piece.at) {
                self.ask_for(piece, AROUND[0]);
            }
        }
    }

    /// Shows the first `rows` of a stored result, which has `total`.
    fn show_rows(
        &mut self,
        id: CellId,
        run: Run,
        rows: Rows,
        total: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(cell) = self.cells.get_mut(&id) else {
            return;
        };
        let rows = Arc::new(rows);
        let continues = cell.run == Some(run);
        match &mut cell.output.result {
            // The same rows as before, or more of them: the table stays where it is scrolled.
            Some(Ok(old)) if continues || old.rows.batches == rows.batches => {
                old.took = Some(run.took());
                if old.rows.batches != rows.batches {
                    old.rows = rows.clone();
                    old.more.set(false);
                    old.published = None;
                    old.table.update(cx, |table, cx| {
                        table.delegate_mut().rows = rows;
                        cx.notify();
                    });
                }
                old.total = total;
            }
            result => *result = Some(Ok(Answer::new(rows, total, Some(run.took()), cx))),
        }
        self.show_run(id, run);
        self.answered(id, false, cx);
    }

    fn show_run(&mut self, id: CellId, run: Run) {
        let recipe = self.recipe(id);
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.run = Some(run);
            cell.unreached = false;
            cell.outdated = Some(run.recipe) != recipe;
            cell.output.ended = Some(Instant::now());
        }
        self.kept.due.remove(&id);
    }

    /// Whether a plot shows a query's result.
    fn is_plotted(&self, id: CellId) -> bool {
        let cells = self.live.document().cells();
        let Some(Content::Sql { name, .. }) = self.live.document().cell(id).map(|c| &c.content)
        else {
            return false;
        };
        cells.iter().any(|cell| match &cell.content {
            Content::Panel { source, .. } => source.as_ref() == Some(name),
            _ => false,
        })
    }

    /// Has every row loaded of the queries that Python uses. Returns whether they are here.
    pub(super) fn load_for_python(&mut self, cx: &mut Context<Self>) -> bool {
        let document = self.live.document();
        let python = document.cells().iter().filter_map(|cell| {
            let runs = matches!(cell.content, Content::Python { .. });
            self.cells.get(&cell.id).filter(|_| runs)
        });
        let texts: Vec<&str> = python.map(|cell| &cell.committed[..]).collect();
        let partial = document.cells().iter().filter(|cell| {
            let Content::Sql { name, .. } = &cell.content else {
                return false;
            };
            let result = self.cells.get(&cell.id).map(|cell| &cell.output.result);
            let waits = match result {
                Some(Some(Ok(answer))) => answer.rows.count < answer.total,
                // It isn't here yet, but it is stored.
                Some(None) => self.kept.latest.contains_key(&cell.id),
                _ => false,
            };
            waits && texts.iter().any(|text| text.contains(&name[..]))
        });
        let partial: Vec<CellId> = partial.map(|cell| cell.id).collect();
        if partial.is_empty() || !self.is_shared() {
            return true;
        }
        self.kept.wanted.extend(partial);
        self.load(cx);
        false
    }

    /// Shows what is stored of the notebook, and runs the cells that never ran.
    pub(super) fn open_results(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
        let ran: HashSet<CellId> = self.kept.latest.keys().copied().collect();
        self.run_where(|id, _| !ran.contains(&id), true, cx);
        let mut cells = self.live.document().cells().iter();
        if cells.any(|c| matches!(c.content, Content::Python { .. }) && !ran.contains(&c.id)) {
            self.run_python(true, true, cx);
        }
    }

    /// Does what is due every second.
    pub(super) fn tend_results(&mut self, cx: &mut Context<Self>) {
        if self.shared.as_ref().and_then(Shared::ready).is_some() {
            let due = self.cells.iter().filter(|(_, cell)| {
                let rested = cell.output.ended.is_none_or(|at| at.elapsed() >= AGAIN);
                cell.unreached && rested && cell.output.running.is_none()
            });
            let due: Vec<CellId> = due.map(|(id, _)| *id).collect();
            due.into_iter().for_each(|id| self.run(id, true, cx));
        }
        self.store_results();
        self.kept.tidy();
        self.load(cx);
    }

    /// Whose run a cell shows, and whether it still holds.
    pub(super) fn run_label(&self, live: &CellView) -> Option<SharedString> {
        let run = live.run.filter(|_| self.is_shared())?;
        let when = match run.by == self.company.me() {
            true => format!("ran {}", ago(run.at)),
            false => format!("{} ran it {}", crate::presence::name(run.by), ago(run.at)),
        };
        Some(match live.outdated {
            true => format!("Out of date: {when}").into(),
            false => when.into(),
        })
    }
}

impl Shared {
    /// The connection, the notebook's id and its log, while what is sent there will be heard.
    fn ready(&self) -> Option<(&Feed, LogId, LogId)> {
        let (id, log) = self.place()?;
        Some((self.feed(), id, log))
    }
}
