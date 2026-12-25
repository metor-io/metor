//! [`Table`], a kind's objects as frame map entries.

use std::collections::BTreeSet;

use kube::ResourceExt;
use metor_fsw_3::{AsVTable, FrameWriteError, MapWriter};
use zerocopy::{Immutable, IntoBytes};

/// The status text and code of an object that no longer exists.
pub const GONE: &str = "Gone";
pub const GONE_CODE: u32 = 8;

/// What a kind writes for one object.
pub trait Entry: Copy {
    /// The last entry of an object that no longer exists.
    fn gone(self) -> Self;
}

/// One object's entry, and the map keys it is written under.
#[derive(Clone, Debug, PartialEq)]
pub struct Row<V> {
    pub namespace: String,
    pub key: String,
    pub value: V,
}

impl<V> Row<V> {
    pub fn new(object: &impl ResourceExt, value: V) -> Self {
        Self {
            namespace: segment(&object.namespace().unwrap_or_default()),
            key: segment(&object.name_any()),
            value,
        }
    }

    fn id(&self) -> (&str, &str) {
        (&self.namespace, &self.key)
    }
}

/// `name` as a map key, which is one path segment and so holds no `.`.
fn segment(name: &str) -> String {
    match name {
        "" => "_".into(),
        name => name.replace('.', "_"),
    }
}

/// The entries of one kind, in namespace and name order.
///
/// An object missing from an update is kept for that update alone, marked by
/// [`Entry::gone`].
#[derive(Debug)]
pub struct Table<V> {
    kind: &'static str,
    max: usize,
    rows: Vec<Row<V>>,
    /// The keys of `rows` that are gone.
    gone: BTreeSet<(String, String)>,
    total: usize,
    clash_logged: bool,
    cut_logged: bool,
}

impl<V: Entry> Table<V> {
    /// An empty table that holds up to `max` existing objects.
    pub fn new(kind: &'static str, max: u32) -> Self {
        Self {
            kind,
            max: max as usize,
            rows: Vec::new(),
            gone: BTreeSet::new(),
            total: 0,
            clash_logged: false,
            cut_logged: false,
        }
    }

    /// Replaces the entries with `rows`, one per existing object.
    pub fn update(&mut self, mut rows: Vec<Row<V>>) {
        self.total = rows.len();
        rows.sort_by(|a, b| a.id().cmp(&b.id()));
        rows.dedup_by(|b, a| a.id() == b.id());
        self.report_clash(rows.len());
        let gone = self.take_gone(&rows);
        self.report_cut(rows.len());
        rows.truncate(self.max);
        self.gone = gone
            .iter()
            .map(|r| (r.namespace.clone(), r.key.clone()))
            .collect();
        rows.extend(gone);
        rows.sort_by(|a, b| a.id().cmp(&b.id()));
        self.rows = rows;
    }

    /// Takes the last update's existing objects that `now`, which is sorted,
    /// no longer has.
    fn take_gone(&mut self, now: &[Row<V>]) -> Vec<Row<V>> {
        let last = std::mem::take(&mut self.rows);
        let was_gone = std::mem::take(&mut self.gone);
        last.into_iter()
            .filter(|r| !was_gone.contains(&(r.namespace.clone(), r.key.clone())))
            .filter(|r| now.binary_search_by(|n| n.id().cmp(&r.id())).is_err())
            .map(|r| Row {
                value: r.value.gone(),
                ..r
            })
            .collect()
    }

    fn report_clash(&mut self, distinct: usize) {
        let clashes = self.total - distinct;
        if clashes > 0 && !self.clash_logged {
            tracing::warn!(kind = self.kind, clashes, "names clash once `.` is `_`");
        }
        self.clash_logged = clashes > 0;
    }

    fn report_cut(&mut self, distinct: usize) {
        let cut = distinct > self.max;
        if cut && !self.cut_logged {
            tracing::warn!(
                kind = self.kind,
                shown = self.max,
                total = distinct,
                "too many objects"
            );
        }
        self.cut_logged = cut;
    }

    /// Objects in the cluster.
    pub fn total(&self) -> usize {
        self.total
    }

    /// Existing objects that have an entry.
    pub fn shown(&self) -> usize {
        self.rows.len() - self.gone.len()
    }

    /// The namespaces that have an entry.
    pub fn namespaces(&self) -> impl Iterator<Item = &str> {
        self.rows
            .chunk_by(|a, b| a.namespace == b.namespace)
            .map(|rows| rows[0].namespace.as_str())
    }

    /// Every entry in `namespace`.
    pub fn within(&self, namespace: &str) -> &[Row<V>] {
        let start = self
            .rows
            .partition_point(|r| r.namespace.as_str() < namespace);
        let end = self
            .rows
            .partition_point(|r| r.namespace.as_str() <= namespace);
        &self.rows[start..end]
    }

    /// Every entry.
    pub fn rows(&self) -> &[Row<V>] {
        &self.rows
    }
}

/// Every namespace in `lists`, in order.
pub fn union<'a>(
    lists: impl IntoIterator<Item = impl Iterator<Item = &'a str>>,
) -> BTreeSet<&'a str> {
    lists.into_iter().flatten().collect()
}

/// Writes one map entry per row.
pub fn insert<V: AsVTable + IntoBytes + Immutable>(
    map: &mut MapWriter<'_, String, V>,
    rows: &[Row<V>],
) -> Result<(), FrameWriteError> {
    for row in rows {
        map.insert(&row.key, &row.value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Entry for i32 {
        fn gone(self) -> Self {
            -self
        }
    }

    fn row(namespace: &str, name: &str, value: i32) -> Row<i32> {
        Row {
            namespace: segment(namespace),
            key: segment(name),
            value,
        }
    }

    fn entries(table: &Table<i32>) -> Vec<(&str, i32)> {
        table
            .rows()
            .iter()
            .map(|r| (r.key.as_str(), r.value))
            .collect()
    }

    #[test]
    fn test_groups_by_namespace() {
        let mut table = Table::new("t", 10);
        table.update(vec![row("b", "x", 1), row("a", "y", 2), row("a", "w", 3)]);
        assert_eq!(table.namespaces().collect::<Vec<_>>(), ["a", "b"]);
        let keys: Vec<_> = table.within("a").iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["w", "y"]);
        assert!(table.within("c").is_empty());
    }

    #[test]
    fn test_gone_for_one_update() {
        let mut table = Table::new("t", 10);
        table.update(vec![row("a", "x", 1), row("a", "y", 2)]);
        table.update(vec![row("a", "y", 2)]);
        assert_eq!(entries(&table), [("x", -1), ("y", 2)]);
        assert_eq!((table.total(), table.shown()), (1, 1));
        table.update(vec![row("a", "y", 2)]);
        assert_eq!(entries(&table), [("y", 2)]);
        table.update(vec![row("a", "x", 5), row("a", "y", 2)]);
        assert_eq!(entries(&table), [("x", 5), ("y", 2)]);
    }

    #[test]
    fn test_cut_is_not_gone() {
        let mut table = Table::new("t", 2);
        table.update(vec![row("a", "b", 1), row("a", "c", 2)]);
        table.update(vec![row("a", "a", 3), row("a", "b", 1), row("a", "c", 2)]);
        assert_eq!(entries(&table), [("a", 3), ("b", 1)]);
        assert_eq!((table.total(), table.shown()), (3, 2));
    }

    #[test]
    fn test_clashing_keys_keep_one() {
        let mut table = Table::new("t", 10);
        table.update(vec![row("a", "x.y", 1), row("a", "x_y", 2)]);
        assert_eq!(table.rows().len(), 1);
        assert_eq!(segment(""), "_");
    }
}
