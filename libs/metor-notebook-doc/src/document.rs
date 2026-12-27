//! A notebook in memory: a list of cells, changed only through [`Edit`]s and by setting texts.
//!
//! Cells are named by id rather than position, and every change is a value, so edits can be
//! sent to other people and applied there. [`live`](crate::live) does that, and merges texts.

use serde::{Deserialize, Serialize};

/// Names a cell for as long as the document lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CellId(u64);

impl CellId {
    /// A random id, so that two people adding cells apart don't pick the same one. It stays
    /// below 2^53, which every JSON reader holds exactly.
    pub fn random() -> Self {
        Self(fastrand::u64(1..1 << 53))
    }

    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// What a cell holds. Results are not stored: they are computed again from this.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Content {
    Markdown {
        text: String,
    },
    /// A query, whose result other cells know by `name`.
    Sql {
        name: String,
        text: String,
        /// Seconds between runs, for a query that repeats.
        refresh: Option<u32>,
    },
    Python {
        text: String,
    },
    /// A panel view: its widget kind and the config the panel saves for it.
    Panel {
        widget: String,
        config: String,
        /// The result it shows; `None` for a view of telemetry.
        source: Option<String>,
    },
}

impl Content {
    /// The text its editor holds; `None` for a cell without one.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Markdown { text } | Self::Sql { text, .. } | Self::Python { text } => Some(text),
            Self::Panel { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    pub id: CellId,
    /// Whether it sits to the right of the cell before it rather than below.
    pub beside: bool,
    pub content: Content,
}

impl Cell {
    pub fn new(content: Content) -> Self {
        Self {
            id: CellId::random(),
            beside: false,
            content,
        }
    }
}

/// One change to a document. A removed cell can't be moved, but it keeps the settings it is
/// given, for when it comes back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Edit {
    /// Adds `cell` after `after`, or first when that is `None`. One that was removed comes back
    /// with the content it has now, not the one in `cell`.
    Insert {
        after: Option<CellId>,
        cell: Cell,
    },
    Remove {
        id: CellId,
    },
    /// Moves a cell after `after`, or first when that is `None`.
    Move {
        id: CellId,
        after: Option<CellId>,
    },
    /// Names a query's result.
    SetName {
        id: CellId,
        name: String,
    },
    SetRefresh {
        id: CellId,
        refresh: Option<u32>,
    },
    SetBeside {
        id: CellId,
        beside: bool,
    },
    SetConfig {
        id: CellId,
        config: String,
    },
    /// Points a panel view at a result.
    SetSource {
        id: CellId,
        source: Option<String>,
    },
    /// Sets the notebook's time range, as the panel writes it.
    SetRange {
        range: Option<String>,
    },
}

/// Where moved cells go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Landing {
    /// On rows of their own, before the row that starts with this cell, or last.
    Row(Option<CellId>),
    /// In the row that starts with `row`, before `before`, or last in it.
    Beside { row: CellId, before: Option<CellId> },
}

/// The cells of a document, row by row.
pub type Layout = Vec<Vec<CellId>>;

/// A notebook. Two are equal if they show the same, whatever was removed from them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Document {
    cells: Vec<Cell>,
    range: Option<String>,
    /// The removed cells.
    gone: Vec<Cell>,
}

impl PartialEq for Document {
    fn eq(&self, other: &Self) -> bool {
        self.cells == other.cells && self.range == other.range
    }
}

impl Document {
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// The time range its queries and views share, if it was ever set.
    pub fn range(&self) -> Option<&str> {
        self.range.as_deref()
    }

    pub fn cell(&self, id: CellId) -> Option<&Cell> {
        self.cells.iter().find(|cell| cell.id == id)
    }

    pub fn position(&self, id: CellId) -> Option<usize> {
        self.cells.iter().position(|cell| cell.id == id)
    }

    /// The cells by the rows they are drawn in.
    pub fn layout(&self) -> Layout {
        let mut rows = Layout::new();
        for cell in &self.cells {
            match rows.last_mut() {
                Some(row) if cell.beside => row.push(cell.id),
                _ => rows.push(vec![cell.id]),
            }
        }
        rows
    }

    /// The layout once `moved` are at `to`. Those in one row stay side by side on it.
    pub fn moved(&self, moved: &[CellId], to: Landing) -> Layout {
        let is_moved = |id: &CellId| moved.contains(id);
        let old = self.layout();
        let at = |id: CellId| old.iter().position(|row| row.contains(&id));
        let target = match to {
            Landing::Row(before) => before.and_then(at),
            Landing::Beside { row, .. } => at(row),
        };
        let mut rows = Layout::new();
        let mut taken = Layout::new();
        let mut landing = None;
        for (ix, row) in old.iter().enumerate() {
            let (out, mut left): (Vec<_>, Vec<_>) = row.iter().copied().partition(is_moved);
            if !out.is_empty() {
                taken.push(out);
            }
            if target == Some(ix) {
                landing = Some(rows.len());
                if let Landing::Beside { before, .. } = to {
                    let ahead = row.iter().take_while(|id| Some(**id) != before);
                    let slot = ahead.filter(|id| !is_moved(id)).count();
                    let all = old.iter().flatten().copied().filter(is_moved);
                    left.splice(slot..slot, all);
                }
            }
            if !left.is_empty() {
                rows.push(left);
            }
        }
        if let Landing::Row(_) = to {
            let landing = landing.unwrap_or(rows.len());
            rows.splice(landing..landing, taken);
        }
        rows
    }

    /// The edits that give the document the layout `rows`: cells that are not in it go, and
    /// those of `new` that are come.
    pub fn arrange(&self, rows: &Layout, new: &[Cell]) -> Vec<Edit> {
        let mut document = self.clone();
        let mut edits = Vec::new();
        let mut apply = |document: &mut Self, edit: Edit| {
            document.apply(edit.clone());
            edits.push(edit);
        };
        for cell in &self.cells {
            if !rows.iter().any(|row| row.contains(&cell.id)) {
                apply(&mut document, Edit::Remove { id: cell.id });
            }
        }
        let mut after = None;
        let mut ix = 0;
        for row in rows {
            for (column, id) in row.iter().copied().enumerate() {
                let beside = column > 0;
                if document.cells.get(ix).map(|cell| cell.id) != Some(id) {
                    if document.position(id).is_some() {
                        apply(&mut document, Edit::Move { id, after });
                    } else if let Some(cell) = new.iter().find(|cell| cell.id == id) {
                        let cell = Cell {
                            beside,
                            ..cell.clone()
                        };
                        apply(&mut document, Edit::Insert { after, cell });
                    } else {
                        continue;
                    }
                }
                if document.cells[ix].beside != beside {
                    apply(&mut document, Edit::SetBeside { id, beside });
                }
                after = Some(id);
                ix += 1;
            }
        }
        edits
    }

    pub fn apply(&mut self, edit: Edit) {
        match edit {
            Edit::Insert { after, cell } => {
                if self.position(cell.id).is_none() {
                    let gone = self.gone.iter().position(|gone| gone.id == cell.id);
                    let content = match gone {
                        Some(ix) => self.gone.remove(ix).content,
                        None => cell.content,
                    };
                    self.cells
                        .insert(self.slot(after), Cell { content, ..cell });
                }
            }
            Edit::Remove { id } => {
                if let Some(ix) = self.position(id) {
                    let cell = self.cells.remove(ix);
                    self.gone.push(cell);
                }
            }
            Edit::Move { id, after } => {
                if after == Some(id) {
                    return;
                }
                if let Some(from) = self.position(id) {
                    let cell = self.cells.remove(from);
                    self.cells.insert(self.slot(after), cell);
                }
            }
            Edit::SetName { id, name } => {
                if let Some(Content::Sql { name: old, .. }) = self.content_mut(id) {
                    *old = name;
                }
            }
            Edit::SetRefresh { id, refresh } => {
                if let Some(Content::Sql { refresh: old, .. }) = self.content_mut(id) {
                    *old = refresh;
                }
            }
            Edit::SetBeside { id, beside } => {
                if let Some(cell) = self.cells.iter_mut().find(|cell| cell.id == id) {
                    cell.beside = beside;
                }
            }
            Edit::SetRange { range } => self.range = range,
            Edit::SetSource { id, source } => {
                if let Some(Content::Panel { source: old, .. }) = self.content_mut(id) {
                    *old = source;
                }
            }
            Edit::SetConfig { id, config } => {
                if let Some(Content::Panel { config: old, .. }) = self.content_mut(id) {
                    *old = config;
                }
            }
        }
    }

    /// Sets what a cell's editor holds.
    pub fn set_text(&mut self, id: CellId, text: String) {
        if let Some(
            Content::Markdown { text: old }
            | Content::Sql { text: old, .. }
            | Content::Python { text: old },
        ) = self.content_mut(id)
        {
            *old = text;
        }
    }

    /// The removed cells.
    pub fn gone(&self) -> &[Cell] {
        &self.gone
    }

    fn content_mut(&mut self, id: CellId) -> Option<&mut Content> {
        self.cells
            .iter_mut()
            .chain(&mut self.gone)
            .find(|cell| cell.id == id)
            .map(|cell| &mut cell.content)
    }

    /// Where a cell after `after` goes: last when `after` is gone.
    fn slot(&self, after: Option<CellId>) -> usize {
        match after {
            None => 0,
            Some(id) => self.position(id).map_or(self.cells.len(), |ix| ix + 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Cell {
        Cell::new(Content::Markdown { text: text.into() })
    }

    fn order(document: &Document) -> Vec<&str> {
        document
            .cells()
            .iter()
            .filter_map(|cell| cell.content.text())
            .collect()
    }

    fn three() -> (Document, [CellId; 3]) {
        let mut document = Document::default();
        let mut after = None;
        let ids = ["a", "b", "c"].map(|t| {
            let cell = text(t);
            let id = cell.id;
            document.apply(Edit::Insert { after, cell });
            after = Some(id);
            id
        });
        (document, ids)
    }

    #[test]
    fn cells_move_by_id() {
        let (mut document, [a, b, c]) = three();
        assert_eq!(order(&document), ["a", "b", "c"]);
        document.apply(Edit::Move {
            id: a,
            after: Some(c),
        });
        assert_eq!(order(&document), ["b", "c", "a"]);
        document.apply(Edit::Move { id: c, after: None });
        assert_eq!(order(&document), ["c", "b", "a"]);
        document.apply(Edit::Move {
            id: b,
            after: Some(b),
        });
        assert_eq!(
            order(&document),
            ["c", "b", "a"],
            "after itself is nowhere new"
        );
    }

    /// The layout of `document` in words, such as `a b|c`, once `edits` are made.
    fn drawn(document: &Document, edits: Vec<Edit>) -> String {
        let mut document = document.clone();
        edits.into_iter().for_each(|edit| document.apply(edit));
        let rows = document.layout().into_iter().map(|row| {
            let texts = row
                .iter()
                .filter_map(|id| document.cell(*id)?.content.text());
            texts.collect::<Vec<_>>().join(" ")
        });
        rows.collect::<Vec<_>>().join("|")
    }

    #[test]
    fn cells_move_to_rows_and_beside_others() {
        let (mut document, [a, b, c]) = three();
        let d = text("d");
        let (after, id) = (Some(c), d.id);
        document.apply(Edit::Insert { after, cell: d });
        document.apply(Edit::SetBeside {
            id: b,
            beside: true,
        });
        let moved = |cells: &[CellId], to| {
            let rows = document.moved(cells, to);
            drawn(&document, document.arrange(&rows, &[]))
        };
        let beside = |row, before| Landing::Beside { row, before };
        assert_eq!(drawn(&document, Vec::new()), "a b|c|d");
        // Taking the first of a row leaves the rest on a row of their own.
        assert_eq!(moved(&[a], Landing::Row(None)), "b|c|d|a");
        assert_eq!(moved(&[a], Landing::Row(Some(a))), "a|b|c|d");
        assert_eq!(moved(&[a, b], Landing::Row(Some(id))), "c|a b|d");
        assert_eq!(moved(&[id, a], Landing::Row(Some(c))), "b|a|d|c");
        assert_eq!(moved(&[id], beside(a, Some(b))), "a d b|c");
        assert_eq!(moved(&[c, id], beside(a, None)), "a b c d");
        assert_eq!(moved(&[a], beside(a, None)), "b a|c|d");
        assert_eq!(moved(&[a, c], beside(c, None)), "b|a c|d");
        // Where they are already, there is nothing to do.
        for to in [Landing::Row(Some(c)), Landing::Row(Some(id))] {
            assert_eq!(document.moved(&[c], to), document.layout());
        }
        assert_eq!(document.arrange(&document.layout(), &[]), []);
    }

    #[test]
    fn a_layout_brings_removed_cells_back() {
        let (mut document, [a, b, c]) = three();
        document.apply(Edit::SetBeside {
            id: c,
            beside: true,
        });
        let before = document.clone();
        let rows = vec![vec![a], vec![c]];
        for edit in document.arrange(&rows, &[]) {
            document.apply(edit);
        }
        assert_eq!(document.layout(), rows);
        let gone = [before.cell(b).unwrap().clone()];
        for edit in document.arrange(&before.layout(), &gone) {
            document.apply(edit);
        }
        assert_eq!(document, before);
    }

    #[test]
    fn a_removed_cell_stays_gone_until_it_is_inserted() {
        let (mut document, [a, b, _]) = three();
        document.apply(Edit::Remove { id: b });
        document.set_text(b, "x".into());
        document.apply(Edit::Move { id: b, after: None });
        assert_eq!(order(&document), ["a", "c"]);
        document.apply(Edit::Insert {
            after: Some(b),
            cell: text("d"),
        });
        assert_eq!(
            order(&document),
            ["a", "c", "d"],
            "after a removed cell is last"
        );
        document.set_text(a, "A".into());
        assert_eq!(order(&document), ["A", "c", "d"]);
    }
}
