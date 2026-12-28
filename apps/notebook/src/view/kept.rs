//! Stores what cells leave when they run here, and shows what they left when others ran them.
//! [`Shelf`](crate::shelf::Shelf) has what is stored.

use super::*;
use crate::kept;
use crate::results::{Outcome, Piece};
use crate::shelf::Run;

/// How long after a query couldn't reach the database it is tried again.
const AGAIN: Duration = Duration::from_secs(3);
/// The time range is dragged through many values, so results wait until it rests.
const REST: Duration = Duration::from_secs(1);
/// How long ago something was, in words.
fn ago(at: i64) -> String {
    let minutes = (metor_proto::types::Timestamp::now().0 - at).max(0) / 60_000_000;
    match minutes {
        0 => "just now".to_string(),
        1..60 => format!("{minutes} min ago"),
        60..2880 => format!("{} h ago", minutes / 60),
        _ => format!("{} days ago", minutes / 1440),
    }
}

impl NotebookView {
    pub(super) fn is_own(&self, run: Run) -> bool {
        run.by == self.peer.company.me()
    }

    /// Notes which of the results shown are of something else than what the cells say now.
    pub(super) fn judge(&mut self) {
        let ids: Vec<CellId> = self.cells.keys().copied().collect();
        for id in ids {
            let recipe = self.program().recipe(id);
            if let Some(cell) = self.cells.get_mut(&id) {
                cell.outdated = cell.run.is_some_and(|run| Some(run.recipe) != recipe);
            }
        }
    }

    /// Stores the results that are new here.
    pub(super) fn store_results(&mut self) {
        if !self.peer.is_shared() || self.moved.is_some_and(|at| at.elapsed() < REST) {
            return;
        }
        self.moved = None;
        for id in self.peer.shelf.unstored() {
            let Some(cell) = self.cells.get(&id) else {
                continue;
            };
            let Some(run) = cell.run else {
                continue;
            };
            if cell.output.running.is_some() {
                continue;
            }
            let python = cell.drawn.outcome();
            let packed = match (&cell.output.result, python) {
                (_, Some(outcome)) => kept::pack_python(&outcome),
                (Some(Ok(answer)), _) => kept::pack_rows(Ok(&answer.rows)),
                (Some(Err(err)), _) => kept::pack_rows(Err(err.to_string())),
                (None, None) => continue,
            };
            self.peer.shelf.store(id, run, packed);
        }
        self.peer.send();
    }

    /// Shows stored results as far as their pieces are here, and asks for those it lacks.
    pub(super) fn load(&mut self, cx: &mut Context<Self>) {
        if !self.opened {
            return;
        }
        let cells = self.peer.live.document().cells().iter();
        let ids: Vec<CellId> = cells.map(|cell| cell.id).collect();
        for id in ids {
            self.load_cell(id, cx);
        }
    }

    fn load_cell(&mut self, id: CellId, cx: &mut Context<Self>) {
        let Some(cell) = self.cells.get(&id) else {
            return;
        };
        let Some(ran) = self.peer.shelf.latest(id) else {
            return;
        };
        let shows = cell.run.is_some_and(|run| run.is(ran));
        if !shows && self.peer.shelf.due(id).is_none() {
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
            self.peer.shelf.shown(id);
            return;
        }
        let ran = ran.clone();
        let run = Run::of(&ran);
        let batch = |id| self.peer.shelf.batch(id);
        let mut lacks: Vec<Piece> = ran.outcome.pieces();
        match &ran.outcome {
            Outcome::Rows(stored) => {
                let all = answer.is_some_and(|answer| answer.more.get())
                    || self.wanted.contains(&id)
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
        if self.peer.need(&lacks)
            && !shows
            && let Some(cell) = self.cells.get_mut(&id)
        {
            let said = "The stored rows can't be found. Run it again.";
            cell.output.result = Some(Err(said.into()));
            cell.run = Some(run);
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
        let recipe = self.program().recipe(id);
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.run = Some(run);
            cell.unreached = false;
            cell.outdated = Some(run.recipe) != recipe;
            cell.output.ended = Some(Instant::now());
        }
        self.peer.shelf.shown(id);
    }

    /// Whether a plot shows a query's result.
    fn is_plotted(&self, id: CellId) -> bool {
        let cells = self.peer.live.document().cells();
        let Some(Content::Sql { name, .. }) =
            self.peer.live.document().cell(id).map(|c| &c.content)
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
        let partial = self.program().read_by_python().into_iter().filter(|id| {
            match self.cells.get(id).map(|cell| &cell.output.result) {
                Some(Some(Ok(answer))) => answer.rows.count < answer.total,
                // It isn't here yet, but it is stored.
                Some(None) => self.peer.shelf.latest(*id).is_some(),
                _ => false,
            }
        });
        let partial: Vec<CellId> = partial.collect();
        if partial.is_empty() || !self.peer.is_shared() {
            return true;
        }
        self.wanted.extend(partial);
        self.load(cx);
        false
    }

    /// Shows what is stored of the notebook, and runs the cells that never ran.
    pub(super) fn open_results(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
        let ran = |id: CellId| self.peer.shelf.latest(id).is_some();
        let program = self.program();
        let python = program.python().any(|(id, _)| !ran(id));
        for id in program.picked(|id, _| !ran(id)) {
            self.run(id, true, cx);
        }
        if python {
            self.run_python(true, true, cx);
        }
    }

    /// Does what is due every second.
    pub(super) fn tend_results(&mut self, cx: &mut Context<Self>) {
        if self.peer.is_ready() {
            let due = self.cells.iter().filter(|(_, cell)| {
                let rested = cell.output.ended.is_none_or(|at| at.elapsed() >= AGAIN);
                cell.unreached && rested && cell.output.running.is_none()
            });
            let due: Vec<CellId> = due.map(|(id, _)| *id).collect();
            due.into_iter().for_each(|id| self.run(id, true, cx));
        }
        self.store_results();
        self.peer.shelf.tidy();
        self.load(cx);
    }

    /// Whose run a cell shows, and whether it still holds.
    pub(super) fn run_label(&self, live: &CellView) -> Option<SharedString> {
        let run = live.run.filter(|_| self.peer.is_shared())?;
        let when = match self.is_own(run) {
            true => format!("ran {}", ago(run.at)),
            false => format!("{} ran it {}", crate::presence::name(run.by), ago(run.at)),
        };
        Some(match live.outdated {
            true => format!("Out of date: {when}").into(),
            false => when.into(),
        })
    }
}
