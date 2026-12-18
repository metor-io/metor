//! The readers a session shares between the views that show the same thing.
use std::collections::HashMap;
use std::hash::Hash;

use gpui::{App, AppContext, Entity, WeakEntity};

/// One reader per key while anything holds it. The session keeps only weak
/// handles, so a reader goes with its last view rather than with the
/// session; two sessions never share one, since each reads its own
/// database on its own clock.
pub(crate) struct Readers<K, R: 'static>(HashMap<K, WeakEntity<R>>);

impl<K: Eq + Hash + 'static, R: 'static> Readers<K, R> {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self(HashMap::new()))
    }

    pub(crate) fn get(&self, key: &K) -> Option<Entity<R>> {
        self.0.get(key)?.upgrade()
    }

    pub(crate) fn insert(&mut self, key: K, reader: &Entity<R>) {
        self.0.retain(|_, weak| weak.upgrade().is_some());
        self.0.insert(key, reader.downgrade());
    }

    /// Every reader still held.
    pub(crate) fn live(&self) -> impl Iterator<Item = Entity<R>> + '_ {
        self.0.values().filter_map(WeakEntity::upgrade)
    }
}
