//! The handle views, stores and commands hold to reach the database they
//! show and the services built around it.
use std::sync::Arc;

use gpui::{App, Global};
use metor_db::DB;

/// One database and everything that reads, writes or schedules work
/// against it. Cheap to clone: every field is a shared handle.
///
/// A view or store is handed its session when it is built and keeps it, so
/// what it reads never depends on which session the user is looking at.
/// Code that acts for the user rather than for a view (the titlebar, the
/// palette) asks [`Session::active`].
#[derive(Clone)]
pub struct Session {
    db: Arc<DB>,
    #[cfg(test)]
    _dir: Option<Arc<tempfile::TempDir>>,
}

impl Session {
    pub(crate) fn new(db: Arc<DB>) -> Self {
        Self {
            db,
            #[cfg(test)]
            _dir: None,
        }
    }

    pub fn db(&self) -> &Arc<DB> {
        &self.db
    }

    /// The test thread's session: one fresh database in a temporary
    /// directory, shared by every caller on the thread so panes built
    /// separately can still move between each other.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        thread_local! {
            static SESSION: Session = {
                let dir = tempfile::tempdir().unwrap();
                Session {
                    db: Arc::new(DB::create(dir.path().join("db")).unwrap()),
                    _dir: Some(Arc::new(dir)),
                }
            };
        }
        SESSION.with(Session::clone)
    }

    /// The session the user is acting in.
    pub fn active(cx: &App) -> Option<Session> {
        cx.try_global::<Sessions>()?.0.first().cloned()
    }

    /// Make this the session [`Session::active`] answers with.
    pub(crate) fn install(&self, cx: &mut App) {
        cx.default_global::<Sessions>().0.push(self.clone());
    }
}

/// Two handles are the same session when they share a database.
impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.db, &other.db)
    }
}

impl Eq for Session {}

/// Every open session, in the order they were opened.
#[derive(Default)]
struct Sessions(Vec<Session>);

impl Global for Sessions {}
