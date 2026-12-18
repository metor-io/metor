//! The handle views, stores and commands hold to reach the database they
//! show and the services built around it.
use std::sync::{Arc, OnceLock, Weak};

use gpui::{App, Entity, SharedString};
use metor_proto::types::ComponentId;

use crate::alarms::AlarmStore;
use crate::backfill::Backfiller;
use crate::commands::CommandCatalog;
use crate::connections::SessionConnections;
use crate::dynamic::expressions::Expressions;
use crate::dynamic::worker::{DynamicWorker, WorkerHandle};
use crate::hydration::Hydrators;
use crate::inspector::edits::PendingEdits;
use crate::logs::LogStore;
use crate::plot_events::EventSourceRegistry;
use crate::presets::TargetPresetStore;
use crate::sequences::{ChannelStatusReader, SequenceHistory, SequenceStore};
use crate::session::{Readers, SessionFiles, SessionRegistry};
use crate::temporal::TemporalController;
use crate::temporal::samples::SelectedReader;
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
    commands: Entity<CommandCatalog>,
    connections: Entity<SessionConnections>,
    files: Entity<SessionFiles>,
    hydrators: Hydrators,
    backfill: Option<Backfiller>,
    expressions: Entity<Expressions>,
    /// Started by the first expression the session runs.
    worker: OnceLock<DynamicWorker>,
    samples: Entity<Readers<ComponentId, SelectedReader>>,
    channels: Entity<Readers<SharedString, ChannelStatusReader>>,
    #[cfg(test)]
    _dir: Option<tempfile::TempDir>,
}

impl Session {
    /// Start a session's services over `db`.
    ///
    /// Test builds leave the live services off (the backfill thread and the
    /// command catalog's metadata watch), so a test shows what exists,
    /// computes nothing it didn't ask for, and isn't woken from other
    /// threads. One that wants them asks for [`Session::live`].
    pub(crate) fn new(db: Arc<DB>, cx: &mut App) -> Self {
        Self::build(
            db,
            #[cfg(test)]
            None,
            !cfg!(test),
            cx,
        )
    }

    /// A test session with its live services running.
    #[cfg(test)]
    pub(crate) fn live(db: Arc<DB>, cx: &mut App) -> Self {
        Self::build(db, None, true, cx)
    }

    fn build(
        db: Arc<DB>,
        #[cfg(test)] dir: Option<tempfile::TempDir>,
        live: bool,
        cx: &mut App,
    ) -> Self {
        let hydrators = Hydrators::default();
        let connections = SessionConnections::new(db.clone(), hydrators.clone(), cx);
        let alarms = AlarmStore::new(db.clone(), cx);
        let logs = LogStore::new(db.clone(), cx);
        let sequences = SequenceStore::new(db.clone(), cx);
        let sequence_history = SequenceHistory::new(&sequences, hydrators.clone(), cx);
        let events = EventSourceRegistry::new(
            db.clone(),
            logs.clone(),
            alarms.clone(),
            sequence_history.clone(),
            cx,
        );
        Self(Arc::new(Parts {
            temporal: TemporalController::new(db.clone(), cx),
            presets: TargetPresetStore::new(db.clone(), &connections, cx),
            edits: PendingEdits::new(cx),
            commands: CommandCatalog::new(db.clone(), &connections, live, cx),
            connections,
            files: SessionFiles::new(cx),
            backfill: live.then(|| Backfiller::start(db.clone())),
            expressions: Expressions::new(cx),
            worker: OnceLock::new(),
            samples: Readers::new(cx),
            channels: Readers::new(cx),
            hydrators,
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

    /// A number naming the session while it is open, for keying UI state.
    pub(crate) fn key(&self) -> u64 {
        Arc::as_ptr(self.db()) as u64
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

    /// The commands the session's target takes, with the operator's drafts.
    pub(crate) fn commands(&self) -> &Entity<CommandCatalog> {
        &self.0.commands
    }

    /// The targets the session is fed from.
    pub fn connections(&self) -> &Entity<SessionConnections> {
        &self.0.connections
    }

    /// Where the session's database lives, and the snapshots saved from it.
    pub(crate) fn files(&self) -> &Entity<SessionFiles> {
        &self.0.files
    }

    /// The fetchers for history the session's targets hold.
    pub fn hydrators(&self) -> &Hydrators {
        &self.0.hydrators
    }

    /// The service computing history the session's expressions never
    /// produced; `None` where nothing computes (tests).
    pub fn backfill(&self) -> Option<&Backfiller> {
        self.0.backfill.as_ref()
    }

    /// The `=` expressions the session is running.
    pub fn expressions(&self) -> &Entity<Expressions> {
        &self.0.expressions
    }

    /// The thread the session's expressions build and run on, started on
    /// first use.
    pub(crate) fn worker(&self, cx: &App) -> WorkerHandle {
        self.0
            .worker
            .get_or_init(|| {
                DynamicWorker::start(
                    cx.try_global::<crate::background_tasks::BackgroundTasks>()
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .handle()
            .clone()
    }

    /// The selected-sample reader of each component a view shows.
    pub(crate) fn sample_readers(&self) -> &Entity<Readers<ComponentId, SelectedReader>> {
        &self.0.samples
    }

    /// The status reader of each sequence channel a view shows.
    pub(crate) fn channel_readers(&self) -> &Entity<Readers<SharedString, ChannelStatusReader>> {
        &self.0.channels
    }

    /// A handle that doesn't keep the session open, for work that should
    /// end with it.
    pub(crate) fn downgrade(&self) -> WeakSession {
        WeakSession(Arc::downgrade(&self.0))
    }

    /// Every open session, in the order the sidebar lists them.
    pub(crate) fn all(cx: &App) -> Vec<Session> {
        SessionRegistry::global(cx)
            .map(|registry| registry.read(cx).sessions().cloned().collect())
            .unwrap_or_default()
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
        let session = Session::build(db, Some(dir), false, cx);
        cx.set_global(TestSession(session.clone()));
        session
    }

    /// The session the user is acting in: the active tab's in the focused
    /// window, or the first listed when no panel window has focus.
    pub fn active(cx: &App) -> Option<Session> {
        crate::workspace::active_tiles(cx)
            .map(|tiles| tiles.read(cx).active_session())
            .or_else(|| Self::all(cx).into_iter().next())
    }

    /// The session `window` shows: its active tab's.
    pub fn of_window(window: &gpui::Window, cx: &App) -> Option<Session> {
        crate::workspace::tiles_for(window, cx)
            .map(|tiles| tiles.read(cx).active_session())
            .or_else(|| Self::active(cx))
    }

    /// List the session as open, after those opened before it.
    pub(crate) fn install(&self, cx: &mut App) {
        SessionRegistry::open(self.clone(), cx);
    }
}

/// A closed session's backfill thread stops; quitting joins the open ones'.
impl Drop for Parts {
    fn drop(&mut self) {
        if let Some(backfill) = &self.backfill {
            backfill.stop();
        }
    }
}

/// Two handles are the same session when they share a database.
impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(self.db(), other.db())
    }
}

impl Eq for Session {}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Session").field(&self.db().path).finish()
    }
}

/// A session that may have closed.
#[derive(Clone)]
pub(crate) struct WeakSession(Weak<Parts>);

impl WeakSession {
    pub(crate) fn upgrade(&self) -> Option<Session> {
        self.0.upgrade().map(Session)
    }
}

#[cfg(test)]
struct TestSession(Session);

#[cfg(test)]
impl gpui::Global for TestSession {}
