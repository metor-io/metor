//! A notebook in memory: a list of cells, changed only through [`Edit`]s.
//!
//! Cells are named by id rather than position, and every change is a value, so edits can later
//! be sent to other people and applied there.

/// Names a cell for as long as the document lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
#[derive(Clone, Debug, PartialEq)]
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

#[derive(Clone, Debug, PartialEq)]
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

/// One change to a document. An edit to a cell that is gone does nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Adds `cell` after `after`, or first when that is `None`.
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
    SetText {
        id: CellId,
        text: String,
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

/// A notebook.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    cells: Vec<Cell>,
    range: Option<String>,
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

    pub fn apply(&mut self, edit: Edit) {
        match edit {
            Edit::Insert { after, cell } => {
                if self.position(cell.id).is_none() {
                    self.cells.insert(self.slot(after), cell);
                }
            }
            Edit::Remove { id } => self.cells.retain(|cell| cell.id != id),
            Edit::Move { id, after } => {
                if after == Some(id) {
                    return;
                }
                if let Some(from) = self.position(id) {
                    let cell = self.cells.remove(from);
                    self.cells.insert(self.slot(after), cell);
                }
            }
            Edit::SetText { id, text } => {
                if let Some(
                    Content::Markdown { text: old }
                    | Content::Sql { text: old, .. }
                    | Content::Python { text: old },
                ) = self.content_mut(id)
                {
                    *old = text;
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

    fn content_mut(&mut self, id: CellId) -> Option<&mut Content> {
        self.cells
            .iter_mut()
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

    #[test]
    fn edits_to_a_removed_cell_do_nothing() {
        let (mut document, [a, b, _]) = three();
        document.apply(Edit::Remove { id: b });
        document.apply(Edit::SetText {
            id: b,
            text: "x".into(),
        });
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
        document.apply(Edit::SetText {
            id: a,
            text: "A".into(),
        });
        assert_eq!(order(&document), ["A", "c", "d"]);
    }
}
