//! What the cells of a notebook run, and what of each other they use.

use std::collections::HashMap;
use std::ops::Range;

use crate::cells::{self, Kind};
use crate::document::{CellId, Content, Document};
use crate::query::{self, Queries};
use crate::results::PieceId;

/// The cells of `document` with the texts they were last committed with, and the time range as
/// it is written.
#[derive(Clone, Copy)]
pub struct Program<'a> {
    pub document: &'a Document,
    pub committed: &'a HashMap<CellId, String>,
    pub range: &'a str,
}

/// What each query runs, with those it uses in it, and whether its name is its own.
pub type Recipes = HashMap<CellId, (bool, Result<String, String>)>;

impl<'a> Program<'a> {
    pub fn text(&self, id: CellId) -> Option<&'a str> {
        self.committed.get(&id).map(String::as_str)
    }

    fn sql(&self) -> impl Iterator<Item = (CellId, &'a str, &'a str)> + '_ {
        let cells = self.document.cells().iter();
        cells.filter_map(|cell| match &cell.content {
            Content::Sql { name, .. } => Some((cell.id, &name[..], self.text(cell.id)?)),
            _ => None,
        })
    }

    /// The Python cells, in notebook order.
    pub fn python(&self) -> impl Iterator<Item = (CellId, &'a str)> + '_ {
        let cells = self.document.cells().iter();
        let cells = cells.filter(|cell| matches!(cell.content, Content::Python { .. }));
        cells.filter_map(|cell| Some((cell.id, self.text(cell.id)?)))
    }

    /// The queries other cells can use. Of two with one name, the first has it.
    pub fn queries(&self) -> Queries {
        let mut queries = Queries::new();
        for (_, name, text) in self.sql() {
            queries.entry(name.into()).or_insert_with(|| text.into());
        }
        queries
    }

    /// The query cell whose result is called `name`.
    pub fn named(&self, name: &str) -> Option<CellId> {
        named(self.document, name)
    }

    /// Every name a replay gives its result, with its cell.
    pub fn replays(&self) -> HashMap<String, CellId> {
        let mut names = HashMap::new();
        for (id, text) in self.python() {
            let Ok(cell) = cells::Cell::parse(text) else {
                continue;
            };
            for item in cell.items {
                if let Kind::Replay(call) = item.kind {
                    names.entry(call.name).or_insert(id);
                }
            }
        }
        names
    }

    /// The query cells whose committed text `pick` takes.
    pub fn picked(&self, pick: impl Fn(CellId, &str) -> bool) -> Vec<CellId> {
        let picked = self.sql().filter(|(id, _, text)| pick(*id, text));
        picked.map(|(id, ..)| id).collect()
    }

    /// The query cells that use the time range.
    pub fn ranged(&self) -> Vec<CellId> {
        let queries = self.queries();
        self.picked(|_, text| query::uses(text, &queries).range)
    }

    /// The query cells that use `id`'s result, directly or through others.
    pub fn users(&self, id: CellId) -> Vec<CellId> {
        let name = match self.document.cell(id).map(|cell| &cell.content) {
            Some(Content::Sql { name, .. }) if self.named(name) == Some(id) => name,
            _ => return Vec::new(),
        };
        let queries = self.queries();
        self.picked(|user, text| user != id && query::uses(text, &queries).results.contains(name))
    }

    /// The query a cell runs, with `range` in it, and whether that matters.
    pub fn query(&self, id: CellId, range: Option<Range<i64>>) -> Result<(String, bool), String> {
        let Some(Content::Sql { name, .. }) = self.document.cell(id).map(|cell| &cell.content)
        else {
            return Err("It isn't a query.".into());
        };
        if self.named(name) != Some(id) {
            return Err(format!("Another query is already called {name}."));
        }
        let text = self.text(id).unwrap_or_default();
        let replays = self.replays().into_keys();
        let replays: Queries = replays.map(|name| (name, String::new())).collect();
        if let Some(replay) = query::uses(text, &replays).results.first() {
            return Err(format!(
                "{replay} is made here by a replay, and SQL runs on the server, which can't see \
                 it. Python can use it."
            ));
        }
        let queries = self.queries();
        let ranged = query::uses(text, &queries).range;
        Ok((query::compose(text, &queries, range)?, ranged))
    }

    /// What every query runs. The range is no part of it.
    pub fn recipes(&self) -> Recipes {
        let queries = self.queries();
        let recipes = self.sql().map(|(id, name, text)| {
            let query = query::compose(text, &queries, Some(0..0));
            (id, (self.named(name) == Some(id), query))
        });
        recipes.collect()
    }

    /// A hash of what a cell's result depends on: its text, what it uses of other cells, and the
    /// time range as it is written. `None` for a cell that doesn't run.
    pub fn recipe(&self, id: CellId) -> Option<u64> {
        match &self.document.cell(id)?.content {
            Content::Sql { name, .. } => {
                let queries = self.queries();
                let text = self.text(id)?;
                let ranged = query::uses(text, &queries).range;
                let range = if ranged { self.range } else { "" };
                let query = query::compose(text, &queries, Some(0..0));
                let named = self.named(name) == Some(id);
                Some(hash(&format!("{named} {range} {query:?}")))
            }
            Content::Python { .. } => Some(self.python_recipe()),
            _ => None,
        }
    }

    /// Python cells use each other's definitions, so what one leaves depends on all.
    pub fn python_recipe(&self) -> u64 {
        let mut texts: Vec<_> = self.python().map(|(_, text)| text).collect();
        texts.sort_unstable();
        hash(&format!("{texts:?}"))
    }

    /// The queries that the Python cells name.
    pub fn read_by_python(&self) -> Vec<CellId> {
        let texts: Vec<&str> = self.python().map(|(_, text)| text).collect();
        let used = |name: &str| texts.iter().any(|text| text.contains(name));
        let read = self.sql().filter(|(_, name, _)| used(name));
        read.map(|(id, ..)| id).collect()
    }
}

/// The query cell whose result is called `name`.
pub fn named(document: &Document, name: &str) -> Option<CellId> {
    let mut cells = document.cells().iter();
    cells
        .find(|cell| matches!(&cell.content, Content::Sql { name: n, .. } if n == name))
        .map(|cell| cell.id)
}

/// A name for a new query.
pub fn unused_name(document: &Document) -> String {
    (1..)
        .map(|n| format!("query_{n}"))
        .find(|name| named(document, name).is_none())
        .expect("there are more names than cells")
}

fn hash(text: &str) -> u64 {
    PieceId::of(text.as_bytes()).short()
}
