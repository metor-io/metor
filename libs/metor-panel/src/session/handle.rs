//! The handle views, stores and commands hold to reach the database they
//! show and the services built around it.
use std::sync::Arc;

use gpui::{App, Entity, Global};

use crate::alarms::AlarmStore;
use crate::inspector::edits::PendingEdits;
use crate::logs::LogStore;
use crate::plot_events::EventSourceRegistry;
use crate::presets::TargetPresetStore;
use crate::sequences::{SequenceHistory, SequenceStore};
use crate::temporal::TemporalController;
use metor_db::DB;

/// One database and everything that reads, writes or schedules work
/// against it. Cheap to clone: the parts live behind one shared pointer.
///
/// A view or store is handed its session when it is built and keeps it, so
/// what it reads never depends on which session the user is looking at.
/// Code that acts for the user rather than for a view (the titlebar, the
/// palette) asks [`Session::active`].
#[derive(Clone)]
pub struct Session(Arc<Parts>);

struct Parts {
    db: Arc<DB>,
    temporal: Entity<TemporalController>,
    alarms: Entity<AlarmStore>,
    logs: Entity<LogStore>,
    presets: Entity<TargetPresetStore>,
    sequences: Entity<SequenceStore>,
    sequence_history: Entity<SequenceHistory>,
    events: Entity<EventSourceRegistry>,
    edits: Entity<PendingEdits>,
    #[cfg(test)]
    _dir: Option<tempfile::TempDir>,
}

impl Session {
    /// Start a session's services over `db`.
    pub(crate) fn new(db: Arc<DB>, cx: &mut App) -> Self {
        Self::build(
            db,
            #[cfg(test)]
            None,
            cx,
        )
    }

    fn build(db: Arc<DB>, #[cfg(test)] dir: Option<tempfile::TempDir>, cx: &mut App) -> Self {
        let alarms = AlarmStore::new(db.clone(), cx);
        let logs = LogStore::new(db.clone(), cx);
        let sequences = SequenceStore::new(db.clone(), cx);
        let sequence_history = SequenceHistory::new(&sequences, cx);
        let events = EventSourceRegistry::new(
            db.clone(),
            logs.clone(),
            alarms.clone(),
            sequence_history.clone(),
            cx,
        );
        Self(Arc::new(Parts {
            temporal: TemporalController::new(db.clone(), cx),
            presets: TargetPresetStore::new(db.clone(), cx),
            edits: PendingEdits::new(cx),
            alarms,
            logs,
            sequences,
            sequence_history,
            events,
            db,
            #[cfg(test)]
            _dir: dir,
        }))
    }

    pub fn db(&self) -> &Arc<DB> {
        &self.0.db
    }

    /// The clock every view in the session follows.
    pub fn temporal(&self) -> &Entity<TemporalController> {
        &self.0.temporal
    }

    pub fn alarms(&self) -> &Entity<AlarmStore> {
        &self.0.alarms
    }

    pub fn logs(&self) -> &Entity<LogStore> {
        &self.0.logs
    }

    /// The layout presets the session's target ships.
    pub fn presets(&self) -> &Entity<TargetPresetStore> {
        &self.0.presets
    }

    pub fn sequences(&self) -> &Entity<SequenceStore> {
        &self.0.sequences
    }

    /// The messages the session's sequence channels have raised.
    pub fn sequence_history(&self) -> &Entity<SequenceHistory> {
        &self.0.sequence_history
    }

    /// The event sources plots and timelines draw from.
    pub fn events(&self) -> &Entity<EventSourceRegistry> {
        &self.0.events
    }

    /// The component edits staged for review, and the edit lock.
    pub fn edits(&self) -> &Entity<PendingEdits> {
        &self.0.edits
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
        let session = Session::build(db, Some(dir), cx);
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
        Arc::ptr_eq(self.db(), other.db())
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
