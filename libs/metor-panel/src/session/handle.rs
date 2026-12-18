//! The handle views, stores and commands hold to reach the database they
//! show and the services built around it.
use std::sync::Arc;

use gpui::{App, Entity, Global};

use crate::temporal::TemporalController;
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
    temporal: Entity<TemporalController>,
    #[cfg(test)]
    _dir: Option<Arc<tempfile::TempDir>>,
}

impl Session {
    /// Start a session's services over `db`.
    pub(crate) fn new(db: Arc<DB>, cx: &mut App) -> Self {
        Self {
            temporal: TemporalController::new(db.clone(), cx),
            db,
            #[cfg(test)]
            _dir: None,
        }
    }

    pub fn db(&self) -> &Arc<DB> {
        &self.db
    }

    /// The clock every view in the session follows.
    pub fn temporal(&self) -> &Entity<TemporalController> {
        &self.temporal
    }

    /// The test app's session: one fresh database in a temporary
    /// directory, shared by every caller in the app so panes built
    /// separately can still move between each other.
    #[cfg(test)]
    pub(crate) fn for_tests(cx: &mut App) -> Self {
        if let Some(session) = cx.try_global::<TestSession>() {
            return session.0.clone();
        }
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(dir.path().join("db")).unwrap());
        let session = Session {
            _dir: Some(Arc::new(dir)),
            ..Session::new(db, cx)
        };
        cx.set_global(TestSession(session.clone()));
        session
    }

    /// The session the user is acting in: the active tab's in the focused
    /// window, or the first opened when no panel window has focus.
    pub fn active(cx: &App) -> Option<Session> {
        crate::workspace::active_tiles(cx)
            .map(|tiles| tiles.read(cx).active_session(cx))
            .or_else(|| cx.try_global::<Sessions>()?.0.first().cloned())
    }

    /// The session `window` shows: its active tab's.
    pub fn of_window(window: &gpui::Window, cx: &App) -> Option<Session> {
        crate::workspace::tiles_for(window, cx)
            .map(|tiles| tiles.read(cx).active_session(cx))
            .or_else(|| Self::active(cx))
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

#[cfg(test)]
struct TestSession(Session);

#[cfg(test)]
impl Global for TestSession {}
