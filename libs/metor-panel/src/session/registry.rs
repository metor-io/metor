//! The open sessions: the order the sidebar lists them in, and what the
//! user has renamed them to.
use gpui::{App, AppContext as _, Context, Entity, Global, SharedString};

use super::{SessionStorage, StorageDirectory};
use crate::Session;

/// Observed by everything that lists sessions, so opening, renaming or
/// reordering one repaints them.
pub(crate) struct SessionRegistry {
    entries: Vec<Entry>,
}

struct Entry {
    session: Session,
    /// The user's name for it; `None` derives one ([`Session::name`]).
    name: Option<SharedString>,
}

struct GlobalRegistry(Entity<SessionRegistry>);

impl Global for GlobalRegistry {}

impl SessionRegistry {
    /// The registry, once a session has been opened.
    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalRegistry>().map(|g| g.0.clone())
    }

    /// List `session` last.
    pub(crate) fn open(session: Session, cx: &mut App) {
        let registry = match Self::global(cx) {
            Some(registry) => registry,
            None => {
                let registry = cx.new(|_| Self {
                    entries: Vec::new(),
                });
                cx.set_global(GlobalRegistry(registry.clone()));
                registry
            }
        };
        registry.update(cx, |registry, cx| {
            if registry.position(&session).is_none() {
                registry.entries.push(Entry {
                    session,
                    name: None,
                });
                cx.notify();
            }
        });
    }

    pub(crate) fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.entries.iter().map(|entry| &entry.session)
    }

    fn position(&self, session: &Session) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| &entry.session == session)
    }

    /// Give `session` the user's name for it; an empty name goes back to
    /// the derived one.
    pub(crate) fn rename(&mut self, session: &Session, name: SharedString, cx: &mut Context<Self>) {
        let Some(index) = self.position(session) else {
            return;
        };
        let name = Some(name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .map(SharedString::from);
        if self.entries[index].name != name {
            self.entries[index].name = name;
            cx.notify();
        }
    }

    /// Move `session` to just before `before`, or to the end.
    pub(crate) fn reorder(
        &mut self,
        session: &Session,
        before: Option<&Session>,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.position(session) else {
            return;
        };
        if before == Some(session) {
            return;
        }
        let entry = self.entries.remove(from);
        let to = before
            .and_then(|before| self.position(before))
            .unwrap_or(self.entries.len());
        self.entries.insert(to, entry);
        if to != from {
            cx.notify();
        }
    }

    fn renamed(&self, session: &Session) -> Option<SharedString> {
        self.entries[self.position(session)?].name.clone()
    }
}

impl Session {
    /// What the sidebar calls the session: the user's name for it, or else
    /// its first target's, or else what its storage is.
    pub fn name(&self, cx: &App) -> SharedString {
        if let Some(name) =
            SessionRegistry::global(cx).and_then(|registry| registry.read(cx).renamed(self))
        {
            return name;
        }
        if let Some(first) = self.connections().read(cx).active().first() {
            return first.target.name.clone();
        }
        match self.files().read(cx).storage.as_ref() {
            Some(SessionStorage {
                source: Some(source),
                ..
            }) => recording_name(source),
            Some(SessionStorage {
                directory: StorageDirectory::Recording { path, .. },
                ..
            }) => recording_name(path),
            Some(SessionStorage {
                directory: StorageDirectory::Cached(_, peer),
                ..
            }) => peer.addr.to_string().into(),
            Some(_) => "Temporary".into(),
            None => "Session".into(),
        }
    }
}

fn recording_name(path: &std::path::Path) -> SharedString {
    let file = path
        .file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    format!("Recording {file}").into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn open(cx: &mut gpui::TestAppContext) -> (Session, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(metor_db::DB::create(dir.path().join("db")).unwrap());
        let session = cx.update(|cx| {
            let session = Session::new(db, cx);
            session.install(cx);
            session
        });
        (session, dir)
    }

    fn order(cx: &mut gpui::TestAppContext, sessions: &[&Session]) -> Vec<usize> {
        cx.update(|cx| {
            SessionRegistry::global(cx)
                .unwrap()
                .read(cx)
                .sessions()
                .map(|s| sessions.iter().position(|o| *o == s).unwrap())
                .collect()
        })
    }

    #[gpui::test]
    fn sessions_list_in_open_order_and_move_where_dropped(cx: &mut gpui::TestAppContext) {
        let (a, _da) = open(cx);
        let (b, _db) = open(cx);
        let (c, _dc) = open(cx);
        let all = [&a, &b, &c];
        assert_eq!(order(cx, &all), [0, 1, 2]);
        let registry = cx.update(|cx| SessionRegistry::global(cx).unwrap());
        registry.update(cx, |r, cx| r.reorder(&c, Some(&a), cx));
        assert_eq!(order(cx, &all), [2, 0, 1]);
        registry.update(cx, |r, cx| r.reorder(&c, None, cx));
        assert_eq!(order(cx, &all), [0, 1, 2]);
        registry.update(cx, |r, cx| r.reorder(&a, Some(&c), cx));
        assert_eq!(order(cx, &all), [1, 0, 2]);
        cx.update(|cx| a.install(cx));
        assert_eq!(order(cx, &all), [1, 0, 2], "opening twice lists once");
    }

    #[gpui::test]
    fn a_rename_wins_until_cleared(cx: &mut gpui::TestAppContext) {
        let (a, _da) = open(cx);
        cx.update(|cx| assert_eq!(a.name(cx), "Session", "a caller-owned database"));
        let registry = cx.update(|cx| SessionRegistry::global(cx).unwrap());
        registry.update(cx, |r, cx| r.rename(&a, "  Bench  ".into(), cx));
        cx.update(|cx| assert_eq!(a.name(cx), "Bench"));
        registry.update(cx, |r, cx| r.rename(&a, " ".into(), cx));
        cx.update(|cx| assert_eq!(a.name(cx), "Session"));
    }
}
