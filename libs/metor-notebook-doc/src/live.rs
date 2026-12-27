//! A notebook several people edit at once.
//!
//! Everyone's changes are [`Batch`]es of [`Op`]s, which the [`Host`] puts in one order. Changes to
//! blocks are made in that order everywhere, so the last one wins. Each block's text is a
//! [`metor_text::Doc`], which comes out the same in any order.
//!
//! A [`Live`] is one person's copy. It shows what the host has confirmed with its own unconfirmed
//! changes made again on top, so they show at once and end up where they do for everyone else.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use metor_text::{BASE, Change, Doc, FIRST_USER, Version};
use serde::{Deserialize, Serialize};

use crate::document::{Cell, CellId, Content, Document, Edit};

/// One change to a live notebook.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    Edit(Edit),
    /// A change to a cell's text.
    Text {
        cell: CellId,
        op: metor_text::Op,
    },
    /// Has everyone run a cell with its text as it was at `version`.
    Commit {
        cell: CellId,
        version: Version,
    },
}

/// Changes made as one: nobody sees a part of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Batch {
    /// Who made it.
    pub replica: u16,
    /// Counts this replica's batches, from 1.
    pub number: u32,
    pub ops: Vec<Op>,
}

/// What depends on the order of batches: all but the texts, which are left as they were first.
#[derive(Clone, Debug, Default)]
struct Blocks {
    document: Document,
    commits: HashMap<CellId, Version>,
    /// Who last added, removed or moved each cell.
    movers: HashMap<CellId, u16>,
}

impl Blocks {
    fn apply(&mut self, op: &Op, replica: u16) {
        match op {
            Op::Edit(edit) => {
                if let Some(id) = placed(edit)
                    && self.has_effect(edit)
                {
                    self.movers.insert(id, replica);
                }
                self.document.apply(edit.clone());
            }
            Op::Commit { cell, version } => {
                self.commits.insert(*cell, version.clone());
            }
            Op::Text { .. } => {}
        }
    }

    fn has_effect(&self, edit: &Edit) -> bool {
        match edit {
            Edit::Insert { cell, .. } => self.document.cell(cell.id).is_none(),
            Edit::Remove { id } | Edit::Move { id, .. } | Edit::SetBeside { id, .. } => {
                self.document.cell(*id).is_some()
            }
            _ => true,
        }
    }
}

/// The cell that `edit` adds, removes or moves.
fn placed(edit: &Edit) -> Option<CellId> {
    match edit {
        Edit::Insert { cell, .. } => Some(cell.id),
        Edit::Remove { id } | Edit::Move { id, .. } | Edit::SetBeside { id, .. } => Some(*id),
        _ => None,
    }
}

/// The texts of a notebook's cells, those of removed ones included.
#[derive(Clone, Debug)]
struct Texts {
    replica: u16,
    docs: HashMap<CellId, Text>,
}

#[derive(Clone, Debug)]
struct Text {
    doc: Doc,
    /// The version that holds just the text the cell came with.
    start: Version,
}

impl Texts {
    fn new(replica: u16, document: &Document) -> Self {
        let mut texts = Self {
            replica,
            docs: HashMap::new(),
        };
        document.cells().iter().for_each(|cell| texts.seed(cell));
        texts
    }

    /// Starts a cell's text, unless it has one, as when it comes back.
    fn seed(&mut self, cell: &Cell) {
        let Some(text) = cell.content.text() else {
            return;
        };
        self.docs.entry(cell.id).or_insert_with(|| {
            // The same ops everywhere.
            let (ops, start) = Doc::snapshot(text, text);
            let mut doc = Doc::new(self.replica);
            doc.apply_all(ops);
            Text { doc, start }
        });
    }

    fn apply(&mut self, op: &Op) -> Option<(CellId, Vec<Change>)> {
        match op {
            Op::Edit(Edit::Insert { cell, .. }) => {
                self.seed(cell);
                None
            }
            Op::Text { cell, op } => {
                let changes = self.docs.get_mut(cell)?.doc.apply(op.clone());
                (!changes.is_empty()).then_some((*cell, changes))
            }
            _ => None,
        }
    }

    fn fill(&self, document: &mut Document) {
        for (id, text) in &self.docs {
            document.set_text(*id, text.doc.text().to_string());
        }
    }
}

/// What a batch from someone else changed here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct News {
    /// Whether cells were added, removed, moved or set differently.
    pub blocks: bool,
    /// How cells' texts changed, for their editors.
    pub texts: Vec<(CellId, Vec<Change>)>,
    /// The cells to run.
    pub committed: Vec<CellId>,
}

/// Takes one of this person's changes to the layout back.
#[derive(Clone, Debug)]
enum Back {
    Remove(CellId),
    /// Puts a cell back after the first of `before` that is there.
    Insert {
        cell: Cell,
        before: Vec<CellId>,
    },
    Move {
        id: CellId,
        before: Vec<CellId>,
    },
    Beside {
        id: CellId,
        beside: bool,
    },
}

/// One person's copy of a live notebook.
#[derive(Clone, Debug)]
pub struct Live {
    replica: u16,
    /// The last batch number used.
    number: u32,
    /// How many batches the host has sent.
    seen: usize,
    confirmed: Blocks,
    /// The newest confirmed version of the texts that have changed.
    confirmed_texts: HashMap<CellId, Version>,
    /// `confirmed` with `pending` on top, and the texts filled in.
    shown: Blocks,
    texts: Texts,
    pending: VecDeque<Batch>,
    /// The ops of the batch being made.
    open: Option<Vec<Op>>,
    undo: Vec<Vec<Back>>,
    redo: Vec<Vec<Back>>,
}

impl Live {
    /// The notebook that began as `start` and then had `batches`, edited as `replica`.
    pub fn open(replica: u16, start: Document, batches: impl IntoIterator<Item = Batch>) -> Self {
        let texts = Texts::new(replica, &start);
        let confirmed = Blocks {
            document: start,
            ..Blocks::default()
        };
        let mut live = Self {
            replica,
            number: 0,
            seen: 0,
            shown: confirmed.clone(),
            confirmed,
            confirmed_texts: HashMap::new(),
            texts,
            pending: VecDeque::new(),
            open: None,
            undo: Vec::new(),
            redo: Vec::new(),
        };
        for batch in batches {
            live.confirm(&batch);
        }
        live.remake();
        live
    }

    pub fn replica(&self) -> u16 {
        self.replica
    }

    /// The notebook as this person sees it.
    pub fn document(&self) -> &Document {
        &self.shown.document
    }

    /// How many batches the host has sent, from which a new connection goes on.
    pub fn seen(&self) -> usize {
        self.seen
    }

    /// The batches the host has not confirmed, to send again on a new connection.
    pub fn pending(&self) -> impl Iterator<Item = &Batch> {
        self.pending.iter()
    }

    /// The text of a cell that was last committed: what to run.
    pub fn committed(&self, id: CellId) -> Option<String> {
        let text = self.texts.docs.get(&id)?;
        let version = self.shown.commits.get(&id).unwrap_or(&text.start);
        Some(text.doc.text_at(version))
    }

    /// A cell's text, for the anchors of carets in it.
    pub fn text(&self, id: CellId) -> Option<&Doc> {
        self.texts.docs.get(&id).map(|text| &text.doc)
    }

    /// Makes what `change` does one batch.
    pub fn together<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        if self.open.is_some() {
            return change(self);
        }
        self.open = Some(Vec::new());
        let result = change(self);
        let ops = self.open.take().unwrap_or_default();
        if !ops.is_empty() {
            self.number += 1;
            self.pending.push_back(Batch {
                replica: self.replica,
                number: self.number,
                ops,
            });
        }
        result
    }

    fn push(&mut self, op: Op) {
        self.together(|live| live.open.get_or_insert_default().push(op));
    }

    /// Changes blocks, as one step to undo if it changes the layout.
    pub fn edit(&mut self, edits: impl IntoIterator<Item = Edit>) {
        let step = self.together(|live| {
            let edits = edits.into_iter().filter_map(|edit| live.make(edit));
            edits.collect::<Vec<_>>()
        });
        if !step.is_empty() {
            self.undo.push(step);
            self.redo.clear();
        }
    }

    /// Makes one edit, and returns how to take it back.
    fn make(&mut self, edit: Edit) -> Option<Back> {
        if !self.shown.has_effect(&edit) {
            return None;
        }
        let document = &self.shown.document;
        let before = |id: CellId| {
            let ix = document.position(id).unwrap_or(0);
            let before = document.cells()[..ix].iter().rev();
            before.map(|cell| cell.id).collect::<Vec<_>>()
        };
        let back = match &edit {
            Edit::Insert { cell, .. } => Some(Back::Remove(cell.id)),
            Edit::Remove { id } => document.cell(*id).map(|cell| Back::Insert {
                cell: cell.clone(),
                before: before(*id),
            }),
            Edit::Move { id, .. } => Some(Back::Move {
                id: *id,
                before: before(*id),
            }),
            Edit::SetBeside { id, .. } => document.cell(*id).map(|cell| Back::Beside {
                id: *id,
                beside: cell.beside,
            }),
            _ => None,
        };
        let op = Op::Edit(edit);
        self.texts.apply(&op);
        self.shown.apply(&op, self.replica);
        self.push(op);
        back
    }

    /// Undoes this person's last change to the layout, but not what others did to the same cells
    /// since. Returns whether there was anything to undo.
    pub fn undo(&mut self) -> bool {
        while let Some(step) = self.undo.pop() {
            let redo = self.take_back(step);
            if !redo.is_empty() {
                self.redo.push(redo);
                return true;
            }
        }
        false
    }

    /// Does again what was last undone.
    pub fn redo(&mut self) -> bool {
        while let Some(step) = self.redo.pop() {
            let undo = self.take_back(step);
            if !undo.is_empty() {
                self.undo.push(undo);
                return true;
            }
        }
        false
    }

    fn take_back(&mut self, step: Vec<Back>) -> Vec<Back> {
        // Judged before any of it is taken back, which makes this person the last to have moved
        // the cells.
        let mut mine = HashSet::new();
        for back in &step {
            let (Back::Remove(id) | Back::Move { id, .. } | Back::Beside { id, .. }) = back else {
                let Back::Insert { cell, .. } = back else {
                    continue;
                };
                if self.shown.movers.get(&cell.id) == Some(&self.replica) {
                    mine.insert(cell.id);
                }
                continue;
            };
            if self.shown.movers.get(id) == Some(&self.replica) {
                mine.insert(*id);
            }
        }
        self.together(|live| {
            let mut again = Vec::new();
            for back in step.into_iter().rev() {
                let after = |before: Vec<CellId>| {
                    let mut before = before.into_iter();
                    before.find(|id| live.shown.document.position(*id).is_some())
                };
                let (id, edit) = match back {
                    // What someone else wrote in it would go too.
                    Back::Remove(id) if live.others_typed(id) => continue,
                    Back::Remove(id) => (id, Edit::Remove { id }),
                    Back::Insert { cell, before } => {
                        let after = after(before);
                        (cell.id, Edit::Insert { after, cell })
                    }
                    Back::Move { id, before } => {
                        let after = after(before);
                        (id, Edit::Move { id, after })
                    }
                    Back::Beside { id, beside } => (id, Edit::SetBeside { id, beside }),
                };
                if mine.contains(&id) {
                    again.extend(live.make(edit));
                }
            }
            again
        })
    }

    fn others_typed(&self, id: CellId) -> bool {
        self.texts.docs.get(&id).is_some_and(|text| {
            let mut replicas = text.doc.version().iter().map(|(replica, _)| replica);
            replicas.any(|replica| replica != self.replica && replica != BASE)
        })
    }

    /// Makes `edits` in a cell's text, each in the text the ones before left. `now` is a clock
    /// in milliseconds, which tells what to undo as one.
    pub fn type_in(&mut self, id: CellId, edits: &[(Range<usize>, &str)], now: u64) {
        let Some(text) = self.texts.docs.get_mut(&id) else {
            return;
        };
        let ops = text.doc.edit(edits, now);
        self.typed(id, ops);
    }

    /// Undoes this person's last typing in a cell. Returns how its text changed.
    pub fn undo_typing(&mut self, id: CellId) -> Vec<Change> {
        let text = self.texts.docs.get_mut(&id);
        let Some((op, changes)) = text.and_then(|text| text.doc.undo()) else {
            return Vec::new();
        };
        self.typed(id, vec![op]);
        changes
    }

    /// Does again the typing last undone in a cell. Returns how its text changed.
    pub fn redo_typing(&mut self, id: CellId) -> Vec<Change> {
        let text = self.texts.docs.get_mut(&id);
        let Some((op, changes)) = text.and_then(|text| text.doc.redo()) else {
            return Vec::new();
        };
        self.typed(id, vec![op]);
        changes
    }

    fn typed(&mut self, id: CellId, ops: Vec<metor_text::Op>) {
        self.show_text(id);
        self.together(|live| {
            for op in ops {
                live.push(Op::Text { cell: id, op });
            }
        });
    }

    fn show_text(&mut self, id: CellId) {
        if let Some(text) = self.texts.docs.get(&id) {
            let text = text.doc.text().to_string();
            self.shown.document.set_text(id, text);
        }
    }

    /// Has everyone run a cell with its text as it is here.
    pub fn commit(&mut self, id: CellId) {
        let Some(text) = self.texts.docs.get(&id) else {
            return;
        };
        let version = text.doc.version().clone();
        let op = Op::Commit { cell: id, version };
        self.shown.apply(&op, self.replica);
        self.push(op);
    }

    /// Takes the next batch from the host, this person's own included.
    pub fn receive(&mut self, batch: &Batch) -> News {
        if batch.replica == self.replica {
            // It shows already. Only a copy that didn't keep it gets here without it.
            if self
                .pending
                .front()
                .is_some_and(|own| own.number == batch.number)
            {
                self.pending.pop_front();
                self.confirm(batch);
                return News::default();
            }
            self.number = self.number.max(batch.number);
        }
        let before = self.shown.commits.clone();
        let mut news = News {
            blocks: batch.ops.iter().any(|op| matches!(op, Op::Edit(_))),
            texts: self.confirm(batch),
            committed: Vec::new(),
        };
        if news.blocks {
            self.remake();
        } else {
            for op in &batch.ops {
                if let Op::Commit { cell, .. } = op {
                    self.remake_commit(*cell);
                }
            }
            for (id, _) in &news.texts {
                self.show_text(*id);
            }
        }
        let commits = self.shown.commits.iter();
        let new = commits.filter(|(id, version)| before.get(id) != Some(version));
        news.committed = new.map(|(id, _)| *id).collect();
        news
    }

    fn confirm(&mut self, batch: &Batch) -> Vec<(CellId, Vec<Change>)> {
        self.seen += 1;
        let mut changed = Vec::new();
        for op in &batch.ops {
            self.confirmed.apply(op, batch.replica);
            changed.extend(self.texts.apply(op));
            if let Op::Text { cell, op } = op
                && let Some(text) = self.texts.docs.get(cell)
            {
                let version = self.confirmed_texts.entry(*cell);
                version
                    .or_insert_with(|| text.start.clone())
                    .observe(op.id());
            }
        }
        changed
    }

    fn remake_commit(&mut self, id: CellId) {
        let pending = self
            .pending
            .iter()
            .rev()
            .flat_map(|batch| batch.ops.iter().rev());
        let mut pending = pending.filter_map(|op| match op {
            Op::Commit { cell, version } if *cell == id => Some(version),
            _ => None,
        });
        let version = pending.next().or_else(|| self.confirmed.commits.get(&id));
        if let Some(version) = version.cloned() {
            self.shown.commits.insert(id, version);
        }
    }

    /// Makes the unconfirmed changes again on what is confirmed.
    fn remake(&mut self) {
        self.shown = self.confirmed.clone();
        for op in self.pending.iter().flat_map(|batch| &batch.ops) {
            self.shown.apply(op, self.replica);
        }
        self.texts.fill(&mut self.shown.document);
    }

    /// A cell as the host last confirmed it.
    fn confirmed_cell(&self, id: CellId) -> Option<Cell> {
        let mut cell = self.confirmed.document.cell(id)?.clone();
        if let Some(text) = self.confirmed_text(id)
            && let Content::Markdown { text: old }
            | Content::Sql { text: old, .. }
            | Content::Python { text: old } = &mut cell.content
        {
            *old = text;
        }
        Some(cell)
    }

    fn confirmed_text(&self, id: CellId) -> Option<String> {
        let text = self.texts.docs.get(&id)?;
        let version = self.confirmed_texts.get(&id).unwrap_or(&text.start);
        Some(text.doc.text_at(version))
    }

    /// Makes the unconfirmed changes of `old` here, the same notebook in a session begun since.
    /// Cells have other ids in it, so they are found by what they hold.
    pub fn carry(&mut self, old: &Live, now: u64) {
        let was: Vec<Cell> = {
            let ids = old.confirmed.document.cells().iter().map(|cell| cell.id);
            ids.filter_map(|id| old.confirmed_cell(id)).collect()
        };
        let now_is = self.document().clone();
        let mut now_at = matching(&was, now_is.cells());
        self.together(|live| {
            let mut inserted = HashSet::new();
            for op in old.pending.iter().flat_map(|batch| &batch.ops) {
                let Op::Edit(edit) = op else { continue };
                if let Edit::Insert { cell, .. } = edit
                    && !now_at.contains_key(&cell.id)
                {
                    // The host may have taken it before the connection dropped.
                    let known: HashSet<CellId> = now_at.values().copied().collect();
                    let shown = old.any_cell(cell.id).map(|cell| &cell.content);
                    let there = now_is
                        .cells()
                        .iter()
                        .find(|there| Some(&there.content) == shown && !known.contains(&there.id));
                    let id = there.map_or(cell.id, |there| there.id);
                    inserted.insert(id);
                    now_at.insert(cell.id, id);
                }
                if let Edit::Remove { id } = edit
                    && !is_as_it_was(&was, *id, &now_is, &now_at)
                {
                    // Someone changed it, so it stays.
                    continue;
                }
                let Some(mut edit) = with_ids(edit.clone(), &now_at) else {
                    continue;
                };
                if let Edit::Insert { cell, .. } = &mut edit
                    && inserted.contains(&cell.id)
                    && let Some(shown) = old.any_cell(cell.id)
                {
                    cell.content = shown.content.clone();
                }
                live.make(edit);
            }
            for cell in &was {
                let (Some(id), Some(ours)) = (now_at.get(&cell.id), old.text(cell.id)) else {
                    continue;
                };
                let (Some(base), Some(theirs)) = (cell.content.text(), live.text(*id)) else {
                    continue;
                };
                let theirs = theirs.text().to_string();
                let taken = old.text_when(cell.id, &theirs);
                let base = if taken { &theirs } else { base };
                let merged = Doc::merge(base, ours.text(), &theirs);
                let changes = Change::hunks(&theirs, &merged);
                let edits = changes
                    .iter()
                    .map(|change| (change.range.clone(), &*change.text));
                live.type_in(*id, &edits.collect::<Vec<_>>(), now);
            }
            for op in old.pending.iter().flat_map(|batch| &batch.ops) {
                if let Op::Commit { cell, .. } = op
                    && let Some(id) = now_at.get(cell)
                {
                    live.commit(*id);
                }
            }
        });
    }

    /// Whether a cell's text was `text` after some of the unconfirmed changes, which the host
    /// must then have taken before the connection dropped.
    fn text_when(&self, id: CellId, text: &str) -> bool {
        let Some(own) = self.texts.docs.get(&id) else {
            return false;
        };
        let version = self.confirmed_texts.get(&id).unwrap_or(&own.start);
        let mut version = version.clone();
        let mut ops = self.pending.iter().flat_map(|batch| &batch.ops);
        ops.any(|op| match op {
            Op::Text { cell, op } if *cell == id => {
                version.observe(op.id());
                own.doc.text_at(&version) == text
            }
            _ => false,
        })
    }

    /// A cell that is shown or was removed.
    fn any_cell(&self, id: CellId) -> Option<&Cell> {
        let document = &self.shown.document;
        let mut cells = document.cells().iter().chain(document.gone());
        cells.find(|cell| cell.id == id)
    }
}

/// Whether the cell that was `id` still holds what it did in the document `now`.
fn is_as_it_was(
    was: &[Cell],
    id: CellId,
    now: &Document,
    now_at: &HashMap<CellId, CellId>,
) -> bool {
    let Some(was) = was.iter().find(|cell| cell.id == id) else {
        return true;
    };
    let now = now_at.get(&id).and_then(|id| now.cell(*id));
    now.is_some_and(|now| now.content == was.content)
}

/// Which of the cells `now` each of `was` is: one that holds the same, else a query with the same
/// name, else one of the same kind that follows the same cell.
fn matching(was: &[Cell], now: &[Cell]) -> HashMap<CellId, CellId> {
    let mut found = HashMap::new();
    let mut taken = HashSet::new();
    let name = |cell: &Cell| match &cell.content {
        Content::Sql { name, .. } => Some(name.clone()),
        _ => None,
    };
    let same_name = |a: &Cell, b: &Cell| name(a).is_some() && name(a) == name(b);
    let same_content = |a: &Cell, b: &Cell| a.content == b.content;
    for by_name in [false, true] {
        let same = |a: &Cell, b: &Cell| match by_name {
            true => same_name(a, b),
            false => same_content(a, b),
        };
        for a in was {
            if found.contains_key(&a.id) {
                continue;
            }
            if let Some(b) = now.iter().find(|b| !taken.contains(&b.id) && same(a, b)) {
                found.insert(a.id, b.id);
                taken.insert(b.id);
            }
        }
    }
    for (ix, a) in was.iter().enumerate() {
        if found.contains_key(&a.id) {
            continue;
        }
        let next = match ix.checked_sub(1) {
            None => Some(0),
            Some(ix) => found.get(&was[ix].id).and_then(|before| {
                let ix = now.iter().position(|cell| cell.id == *before)?;
                Some(ix + 1)
            }),
        };
        let kind = std::mem::discriminant(&a.content);
        if let Some(b) = next.and_then(|ix| now.get(ix))
            && !taken.contains(&b.id)
            && std::mem::discriminant(&b.content) == kind
        {
            found.insert(a.id, b.id);
            taken.insert(b.id);
        }
    }
    found
}

/// `edit` for the cells `ids` says, or `None` if the cell it changes has none.
fn with_ids(edit: Edit, ids: &HashMap<CellId, CellId>) -> Option<Edit> {
    let now = |id: CellId| ids.get(&id).copied();
    // One that isn't there leaves the cell last.
    let after = |id: Option<CellId>| id.map(|id| now(id).unwrap_or(id));
    Some(match edit {
        Edit::Insert { after: at, cell } => Edit::Insert {
            after: after(at),
            cell: Cell {
                id: now(cell.id)?,
                ..cell
            },
        },
        Edit::Remove { id } => Edit::Remove { id: now(id)? },
        Edit::Move { id, after: at } => Edit::Move {
            id: now(id)?,
            after: after(at),
        },
        Edit::SetName { id, name } => Edit::SetName { id: now(id)?, name },
        Edit::SetRefresh { id, refresh } => Edit::SetRefresh {
            id: now(id)?,
            refresh,
        },
        Edit::SetBeside { id, beside } => Edit::SetBeside {
            id: now(id)?,
            beside,
        },
        Edit::SetConfig { id, config } => Edit::SetConfig {
            id: now(id)?,
            config,
        },
        Edit::SetSource { id, source } => Edit::SetSource {
            id: now(id)?,
            source,
        },
        Edit::SetRange { range } => Edit::SetRange { range },
    })
}

/// The notebook where its order is made.
#[derive(Clone, Debug)]
pub struct Host {
    start: Document,
    log: Vec<Batch>,
    blocks: Blocks,
    texts: Texts,
    /// The last batch number taken from each replica.
    taken: HashMap<u16, u32>,
    replicas: u16,
}

impl Host {
    /// Begins a session with the notebook `start`.
    pub fn new(start: Document) -> Self {
        Self {
            texts: Texts::new(BASE, &start),
            blocks: Blocks {
                document: start.clone(),
                ..Blocks::default()
            },
            start,
            log: Vec::new(),
            taken: HashMap::new(),
            replicas: FIRST_USER,
        }
    }

    /// The number for one more person, or `None` when they have run out.
    pub fn join(&mut self) -> Option<u16> {
        let replica = self.replicas;
        self.replicas = self.replicas.checked_add(1)?;
        Some(replica)
    }

    /// The notebook the session began with.
    pub fn start(&self) -> &Document {
        &self.start
    }

    /// Every batch since, in order.
    pub fn log(&self) -> &[Batch] {
        &self.log
    }

    /// Takes a batch from the person `replica`. Returns whether to send it to everyone: not if
    /// it came before, or is not theirs to send.
    pub fn receive(&mut self, replica: u16, batch: Batch) -> bool {
        let taken = self.taken.get(&replica).copied().unwrap_or(0);
        let forged = batch.ops.iter().any(|op| match op {
            Op::Text { op, .. } => op.id().replica != replica,
            _ => false,
        });
        if batch.replica != replica || batch.number != taken + 1 || forged {
            return false;
        }
        self.taken.insert(replica, batch.number);
        for op in &batch.ops {
            self.blocks.apply(op, replica);
            self.texts.apply(op);
        }
        self.log.push(batch);
        true
    }

    /// The notebook as it is now.
    pub fn document(&self) -> Document {
        let mut document = self.blocks.document.clone();
        self.texts.fill(&mut document);
        document
    }
}

#[cfg(test)]
mod tests;
