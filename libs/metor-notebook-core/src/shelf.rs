//! The stored results of the notebook that is open, and those on their way to the server.
//!
//! Whoever changes a cell runs it, and stores the result: first its rows, in pieces, and then
//! a [`Ran`] in the notebook's log that says where they are.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use arrow::array::RecordBatch;
use web_time::Instant;

use crate::document::{CellId, Document};
use crate::feed::{AROUND, Feed};
use crate::kept::{self, Packed};
use crate::log::{self, Entry, LogId};
use crate::results::{self, Outcome, Piece, PieceId, Ran};

/// How long a piece stays that no result needs yet.
const SPARE: Duration = Duration::from_secs(30);
/// How many pieces are asked for at once.
const AT_ONCE: usize = 8;

/// The connection, the notebook's id and its log, while what is sent there will be heard.
pub type Place<'a> = (&'a Feed, LogId, LogId);

/// Which run a cell shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Run {
    pub recipe: u64,
    pub range: Option<(i64, i64)>,
    pub by: u64,
    pub at: i64,
    /// In microseconds.
    pub took: u64,
}

impl Run {
    /// One that ended just now.
    pub fn new(recipe: u64, range: Option<(i64, i64)>, by: u64, took: Duration) -> Self {
        Self {
            recipe,
            range,
            by,
            at: metor_proto::types::Timestamp::now().0,
            took: took.as_micros() as u64,
        }
    }

    pub fn of(ran: &Ran) -> Self {
        Self {
            recipe: ran.recipe,
            range: ran.range,
            by: ran.by,
            at: ran.at,
            took: ran.took,
        }
    }

    pub fn took(self) -> Duration {
        Duration::from_micros(self.took)
    }

    pub fn is(self, ran: &Ran) -> bool {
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

#[derive(Default)]
pub struct Shelf {
    /// The last run of each cell.
    latest: HashMap<CellId, Ran>,
    /// The cells whose last run is still to be shown.
    due: HashSet<CellId>,
    /// The cells that ran here, whose results are to be stored.
    unstored: HashSet<CellId>,
    held: HashMap<PieceId, Held>,
    /// The pieces asked for, by their times, and how far around those.
    asked: HashMap<i64, (PieceId, i64)>,
    /// Those that aren't where they should be.
    missing: HashSet<PieceId>,
    outbox: Vec<Storing>,
}

impl Shelf {
    /// Whether there are results that the server lacks.
    pub fn has_unsent(&self) -> bool {
        !self.outbox.is_empty()
    }

    /// The last run of a cell that is stored.
    pub fn latest(&self, id: CellId) -> Option<&Ran> {
        self.latest.get(&id)
    }

    /// The last stored run of a cell, if it is still to be shown.
    pub fn due(&self, id: CellId) -> Option<&Ran> {
        self.latest(id).filter(|_| self.due.contains(&id))
    }

    /// Notes that a cell shows its last stored run.
    pub fn shown(&mut self, id: CellId) {
        self.due.remove(&id);
    }

    /// Notes that a cell ran here, which is newer than what is stored. `store` tells whether
    /// others get the result.
    pub fn ran(&mut self, id: CellId, store: bool) {
        self.due.remove(&id);
        if store {
            self.unstored.insert(id);
        }
    }

    /// Notes that a cell has no result any more, or none that is worth storing.
    pub fn clear(&mut self, id: CellId) {
        self.unstored.remove(&id);
    }

    /// The cells whose results are to be packed and given to [`store`](Self::store).
    pub fn unstored(&self) -> Vec<CellId> {
        self.unstored.iter().copied().collect()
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

    pub fn batch(&self, id: PieceId) -> Option<RecordBatch> {
        self.held.get(&id)?.batch.clone()
    }

    pub fn is_missing(&self, id: PieceId) -> bool {
        self.missing.contains(&id)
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
    pub fn tidy(&mut self) {
        let stored = self.latest.values().flat_map(|ran| ran.outcome.pieces());
        let needed: HashSet<PieceId> = stored.map(|piece| piece.id).collect();
        let sending = |id: &PieceId| self.outbox.iter().any(|s| s.pieces.contains_key(id));
        self.held
            .retain(|id, held| needed.contains(id) || held.since.elapsed() < SPARE || sending(id));
    }

    /// Takes what a cell left here to be sent. `python` tells whether it is a Python cell's:
    /// running one runs all of them, and most leave what they did before, which is stored.
    pub fn store(&mut self, cell: CellId, run: Run, packed: Packed) {
        self.unstored.remove(&cell);
        let Packed { outcome, pieces } = packed;
        let same = |ran: &Ran| ran.recipe == run.recipe && nowhere(&ran.outcome) == outcome;
        let python = matches!(outcome, Outcome::Python { .. });
        if python && self.latest.get(&cell).is_some_and(same) {
            return;
        }
        self.outbox.retain(|storing| storing.ran.cell != cell);
        self.outbox.push(Storing {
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
    pub fn send(&mut self, (feed, id, log): Place) {
        let pieces = results::log_of(id);
        let after = self.newest();
        let Self {
            outbox,
            held,
            latest,
            ..
        } = self;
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
                feed.push(log, log::write(&Entry::Ran(storing.ran.clone())));
            }
        }
    }

    /// Takes a piece that was stored.
    pub fn take_piece(&mut self, at: Option<i64>, bytes: &[u8], place: Option<Place>) {
        self.hold(at, bytes);
        if let Some(place) = place {
            self.send(place);
        }
    }

    /// Takes the pieces found around `at`.
    pub fn take_pieces(&mut self, at: i64, found: Vec<(i64, Vec<u8>)>, place: Option<Place>) {
        for (at, bytes) in found {
            self.hold(Some(at), &bytes);
        }
        let Some((id, around)) = self.asked.remove(&at) else {
            return;
        };
        if self.batch(id).is_some() {
            return;
        }
        match (AROUND.into_iter().find(|wider| *wider > around), place) {
            (Some(wider), Some(place)) => self.ask_for(Piece { id, at }, wider, place),
            (Some(_), None) => {}
            (None, _) => drop(self.missing.insert(id)),
        }
    }

    fn ask_for(&mut self, piece: Piece, around: i64, (feed, id, _): Place) {
        self.asked.insert(piece.at, (piece.id, around));
        feed.fetch(results::log_of(id), piece.at, around);
    }

    /// Asks for the pieces that aren't here. Returns whether one can't be found.
    pub fn need(&mut self, pieces: &[Piece], place: Option<Place>) -> bool {
        let lacks = pieces.iter().filter(|piece| self.batch(piece.id).is_none());
        let lacks: Vec<Piece> = lacks.copied().collect();
        if lacks.iter().any(|piece| self.is_missing(piece.id)) {
            return true;
        }
        if let Some(place) = place {
            for piece in lacks {
                if self.asked.len() < AT_ONCE && !self.asked.contains_key(&piece.at) {
                    self.ask_for(piece, AROUND[0], place);
                }
            }
        }
        false
    }

    /// Takes a run that the notebook's log has. Returns whether it is to be shown.
    pub fn take_run(&mut self, ran: Ran) -> bool {
        let id = ran.cell;
        let before = self.outbox.len();
        self.outbox
            .retain(|s| (s.ran.cell, s.ran.by, s.ran.at) != (id, ran.by, ran.at));
        let own = self.outbox.len() < before;
        // What was run here since is stored after it.
        let newer = self.outbox.iter().any(|storing| storing.ran.cell == id);
        self.latest.insert(id, ran);
        if own || newer || self.unstored.contains(&id) {
            return false;
        }
        self.due.insert(id);
        true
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
