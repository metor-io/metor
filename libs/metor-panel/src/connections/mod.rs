//! The connection system: a reactive registry of connectable targets, and
//! per session the set of connections currently feeding its DB.
//!
//! All of a session's connections write into its one local [`DB`] —
//! component namespaces are assumed largely disjoint, so concurrent targets
//! coexist the same way concurrent producers always have. A target's [`ConnectionBackend`] spawns
//! its feed on stellar threads raced against a per-connection
//! [`CancelToken`]; disconnecting cancels the token and the executor tears
//! the backend down. Name collisions across targets are not defended
//! against — they behave like two producers fighting over one component.
//!
//! Discovery is push-based and thread-friendly: [`ConnectionsStore::init`]
//! returns a [`RegistryHandle`] that service-discovery or cloud-backend
//! threads upsert targets through; the store drains it on the gpui thread
//! and repaints observers.

#[cfg(not(target_family = "wasm"))]
pub mod discovery;
pub(crate) mod logo;
pub mod options;
pub mod persist;
mod picker;
mod target;

#[cfg(not(target_family = "wasm"))]
pub use discovery::mdns_source;
use options::OptionValues;
pub use options::{ConnectionOption, ConnectionOptions, OptionKind, OptionSpec, OptionValue};
pub use picker::ConnectionPicker;
pub use target::{
    AddressResolver, ConnectContext, Connected, ConnectionBackend, ConnectionStatus,
    ConnectionTarget, Resolved, StatusHandle, TargetId,
};

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use gpui::{App, AppContext as _, Context, Entity, Global, SharedString, Task, Window};
use metor_db::DB;
use metor_db::remote::Hydrator;
use stellarator::util::CancelToken;

/// How often the store drains registry ops and polls backend status.
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How often the layout autosave snapshot runs while connected.
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(2);

/// A registry mutation from a discovery producer.
pub enum RegistryOp {
    Upsert(ConnectionTarget),
    Remove(TargetId),
}

/// Send + Clone handle for discovery threads (an mDNS scan, a cloud poll).
/// Ops are drained by the store's poll task on the gpui thread, so targets
/// appear in the picker without the producer touching any UI machinery.
#[derive(Clone)]
pub struct RegistryHandle {
    tx: mpsc::Sender<RegistryOp>,
    lifetime: std::sync::Weak<()>,
}

impl RegistryHandle {
    /// Discovery can stop once its picker or running session is gone.
    pub fn is_closed(&self) -> bool {
        self.lifetime.strong_count() == 0
    }

    pub fn upsert(&self, target: ConnectionTarget) {
        let _ = self.tx.send(RegistryOp::Upsert(target));
    }

    pub fn remove(&self, id: TargetId) {
        let _ = self.tx.send(RegistryOp::Remove(id));
    }
}

/// A target we are currently feeding the DB from.
pub struct ActiveConnection {
    pub target: ConnectionTarget,
    cancel: CancelToken,
    status: StatusHandle,
    hydrator: Option<Hydrator>,
    /// A discovery backend's late-bound resources; drained by the poll task
    /// and cleared once applied.
    resolved: Option<std::sync::mpsc::Receiver<target::Resolved>>,
    /// Poll-task bookkeeping: last status generation folded into the UI.
    last_generation: u64,
    /// Listed only to say why it can't connect ([`cache_refusal`]); no
    /// backend runs behind it.
    refused: bool,
}

impl ActiveConnection {
    pub fn status(&self) -> ConnectionStatus {
        self.status.get()
    }

    /// Whether this row stands for a connection the session refused, so
    /// nothing is fetched or awaited through it.
    pub(crate) fn is_refused(&self) -> bool {
        self.refused
    }

    /// Whether this connection can fetch history back on demand, which is
    /// what lets the panel evict its copy.
    pub(crate) fn fetches_history(&self) -> bool {
        self.hydrator.is_some()
    }
}

/// One picker line: a target when it's live (registered or re-materialized
/// from a TCP recent), or display fields alone for a custom-backend recent
/// whose discoverer hasn't re-produced it yet.
pub struct PickerEntry {
    pub id: TargetId,
    pub name: SharedString,
    pub detail: SharedString,
    pub target: Option<ConnectionTarget>,
    pub favorite: bool,
}

/// The picker's section ordering: pinned targets, then recently connected
/// ones not already pinned, then the rest of the registry in discovery
/// order.
#[derive(Default)]
pub struct PickerSections {
    pub favorites: Vec<PickerEntry>,
    pub recents: Vec<PickerEntry>,
    pub discovered: Vec<PickerEntry>,
}

/// Pure fold of the target registry plus the persisted index; kept free of
/// gpui and IO so ordering and dedup rules are unit-testable.
#[derive(Default)]
pub struct ConnectionsState {
    /// Discovery order; upserts update display fields in place.
    targets: Vec<ConnectionTarget>,
    favorites: Vec<TargetId>,
    /// Most-recent first, capped at [`persist::RECENTS_CAP`].
    recents: Vec<persist::RecentEntry>,
    /// Re-materializes address-carrying recents; also drives the dialog's
    /// address input. Defaults to the built-in `host:port` TCP kind.
    resolver: AddressResolver,
    /// Knobs offered for targets that declare none of their own — the only
    /// way discovered and address-resolved targets get a configuration
    /// surface, since a wrapper author never constructs those.
    default_options: OptionSpec,
    /// The operator's answers, keyed by target. Kept apart from `recents`
    /// so a knob outlives eviction past [`persist::RECENTS_CAP`], and
    /// stored as declared values rather than a full resolved set so a
    /// changed default reaches targets the operator never touched.
    overrides: Vec<(TargetId, OptionValues)>,
}

impl ConnectionsState {
    pub fn upsert_target(&mut self, target: ConnectionTarget) {
        match self.targets.iter_mut().find(|t| t.id == target.id) {
            Some(existing) => *existing = target,
            None => self.targets.push(target),
        }
    }

    pub fn remove_target(&mut self, id: &TargetId) {
        self.targets.retain(|t| &t.id != id);
    }

    pub fn targets(&self) -> &[ConnectionTarget] {
        &self.targets
    }

    pub fn is_favorite(&self, id: &TargetId) -> bool {
        self.favorites.contains(id)
    }

    pub fn toggle_favorite(&mut self, id: &TargetId) {
        if let Some(ix) = self.favorites.iter().position(|f| f == id) {
            self.favorites.remove(ix);
        } else {
            self.favorites.push(id.clone());
        }
    }

    pub fn record_connected(&mut self, target: &ConnectionTarget, at_unix: i64) {
        self.recents.retain(|r| r.id != target.id.as_str());
        self.recents.insert(
            0,
            persist::RecentEntry {
                id: target.id.as_str().to_string(),
                name: target.name.to_string(),
                detail: target.detail.to_string(),
                address: target.address.as_ref().map(|a| a.to_string()),
                last_connected_unix: at_unix,
            },
        );
        self.recents.truncate(persist::RECENTS_CAP);
    }

    pub fn set_resolver(&mut self, resolver: AddressResolver) {
        self.resolver = resolver;
    }

    pub fn resolver(&self) -> &AddressResolver {
        &self.resolver
    }

    pub fn set_default_options(&mut self, options: OptionSpec) {
        self.default_options = options;
    }

    /// The knobs shown for `target`: its own declaration, or the panel-wide
    /// fallback when it declared none.
    pub fn spec_for<'a>(&'a self, target: &'a ConnectionTarget) -> &'a OptionSpec {
        if target.options.is_empty() {
            &self.default_options
        } else {
            &target.options
        }
    }

    /// `target`'s spec defaults with the operator's saved answers folded in.
    /// Complete against the spec, which is what makes
    /// [`ConnectionOptions`]' accessors total.
    pub fn options_for(&self, target: &ConnectionTarget) -> ConnectionOptions {
        let saved = self
            .overrides
            .iter()
            .find(|(id, _)| id == &target.id)
            .map(|(_, values)| values);
        let values = self
            .spec_for(target)
            .iter()
            .map(|option| {
                let value = saved
                    .and_then(|s| s.iter().find(|(k, _)| k == &option.key))
                    // Re-typing through the kind is what turns a string
                    // read off disk into the declared shape, and what
                    // drops an answer that no longer fits it — a removed
                    // choice, a toggle that became a number.
                    .and_then(|(_, v)| OptionValue::decode(&v.encode(), &option.kind))
                    .unwrap_or_else(|| option.default_value());
                (option.key.clone(), value)
            })
            .collect();
        ConnectionOptions::from_values(values)
    }

    pub fn set_option(&mut self, id: &TargetId, key: &str, value: OptionValue) {
        let values = match self.overrides.iter_mut().find(|(t, _)| t == id) {
            Some((_, values)) => values,
            None => {
                self.overrides.push((id.clone(), OptionValues::new()));
                &mut self.overrides.last_mut().expect("just pushed").1
            }
        };
        match values.iter_mut().find(|(k, _)| k == key) {
            Some((_, slot)) => *slot = value,
            None => values.push((SharedString::from(key.to_string()), value)),
        }
    }

    pub fn load_index(&mut self, index: persist::ConnectionsIndex) {
        self.favorites = index
            .favorites
            .into_iter()
            .map(|id| TargetId(id.into()))
            .collect();
        self.recents = index.recents;
        // Values arrive as strings and stay that way until a spec claims
        // them: the target they belong to may not be registered yet, and
        // its declaration is what says how to read them.
        self.overrides = index
            .options
            .into_iter()
            .map(|entry| {
                let values = entry
                    .values
                    .into_iter()
                    .map(|v| {
                        (
                            SharedString::from(v.key),
                            OptionValue::Text(SharedString::from(v.value)),
                        )
                    })
                    .collect();
                (TargetId(entry.id.into()), values)
            })
            .collect();
    }

    pub fn index(&self) -> persist::ConnectionsIndex {
        persist::ConnectionsIndex {
            favorites: self
                .favorites
                .iter()
                .map(|f| f.as_str().to_string())
                .collect(),
            recents: self.recents.clone(),
            options: self
                .overrides
                .iter()
                .filter(|(_, values)| !values.is_empty())
                .map(|(id, values)| persist::TargetOptions {
                    id: id.as_str().to_string(),
                    values: values
                        .iter()
                        .map(|(key, value)| persist::SavedOption {
                            key: key.to_string(),
                            value: value.encode(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// Resolve `id` to something connectable: the live registry first, then
    /// an address-carrying recent re-materialized through the resolver.
    fn resolve(&self, id: &TargetId) -> Option<ConnectionTarget> {
        if let Some(target) = self.targets.iter().find(|t| &t.id == id) {
            return Some(target.clone());
        }
        let recent = self.recents.iter().find(|r| r.id == id.as_str())?;
        let address = recent.address.as_ref()?;
        let mut target = (self.resolver.resolve)(address).ok()?;
        // The resolver only saw the address; the recent remembers what the
        // user actually called this system.
        target.name = SharedString::from(recent.name.clone());
        if !recent.detail.is_empty() {
            target.detail = SharedString::from(recent.detail.clone());
        }
        Some(target)
    }

    fn entry(&self, id: &TargetId) -> Option<PickerEntry> {
        let target = self.resolve(id);
        let (name, detail) = if let Some(target) = &target {
            (target.name.clone(), target.detail.clone())
        } else {
            let recent = self.recents.iter().find(|r| r.id == id.as_str())?;
            (
                SharedString::from(recent.name.clone()),
                SharedString::from(recent.detail.clone()),
            )
        };
        Some(PickerEntry {
            id: id.clone(),
            name,
            detail,
            target,
            favorite: self.is_favorite(id),
        })
    }

    pub fn sections(&self) -> PickerSections {
        let mut sections = PickerSections::default();
        let mut seen: Vec<TargetId> = Vec::new();
        for id in &self.favorites {
            if let Some(entry) = self.entry(id) {
                seen.push(id.clone());
                sections.favorites.push(entry);
            }
        }
        for recent in &self.recents {
            let id = TargetId(SharedString::from(recent.id.clone()));
            if seen.contains(&id) {
                continue;
            }
            if let Some(entry) = self.entry(&id) {
                seen.push(id);
                sections.recents.push(entry);
            }
        }
        for target in &self.targets {
            if seen.contains(&target.id) {
                continue;
            }
            sections.discovered.push(PickerEntry {
                id: target.id.clone(),
                name: target.name.clone(),
                detail: target.detail.clone(),
                target: Some(target.clone()),
                favorite: false,
            });
        }
        sections
    }

    fn apply(&mut self, op: RegistryOp) {
        match op {
            RegistryOp::Upsert(target) => self.upsert_target(target),
            RegistryOp::Remove(id) => self.remove_target(&id),
        }
    }
}

/// Owns the registry state: the targets, favorites and options every
/// session picks from. Views observe the entity ([`try_global`]) and
/// re-read on notify. What a session is connected to lives on the session
/// ([`SessionConnections`]); connecting goes through here because it reads
/// the target's options and records it as recent.
pub struct ConnectionsStore {
    state: ConnectionsState,
    _registry_lifetime: Arc<()>,
    tasks: crate::background_tasks::BackgroundTasks,
    /// Last successful layout write per target; skips rewrites while idle. Pane and
    /// item mutations don't notify the tile group, so autosave poll-compares
    /// instead of observing.
    saved_layouts: SavedLayouts,
    registry_rx: mpsc::Receiver<RegistryOp>,
    _poll: Task<()>,
}

/// The targets one session is fed from. Backends report in through their
/// [`StatusHandle`]s, folded by a poll task that runs once anything has
/// connected.
pub struct SessionConnections {
    active: Vec<ActiveConnection>,
    db: Arc<DB>,
    hydrators: crate::hydration::Hydrators,
    /// The LoD companion task is DB-wide and runs until quit, spawning at
    /// most once — on the first local-authority connection.
    lod_spawned: bool,
    _poll: Option<Task<()>>,
}

#[derive(Default)]
struct SavedLayouts(std::collections::HashMap<TargetId, String>);

impl SavedLayouts {
    fn save(
        &mut self,
        id: &TargetId,
        json: &str,
        write: impl FnOnce(&TargetId, &str) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if self.0.get(id).map(String::as_str) != Some(json) {
            write(id, json)?;
            self.0.insert(id.clone(), json.to_owned());
        }
        Ok(())
    }
}

pub struct GlobalConnections(pub Entity<ConnectionsStore>);

impl Global for GlobalConnections {}

pub fn try_global(cx: &App) -> Option<Entity<ConnectionsStore>> {
    cx.try_global::<GlobalConnections>().map(|g| g.0.clone())
}

/// Flush the layout through the global store, for hooks holding only
/// `&mut App` (a non-last window just closed; the survivors re-snapshot).
pub(crate) fn flush_layout_now(cx: &mut App) {
    let Some(store) = try_global(cx) else {
        return;
    };
    store.update(cx, |store, cx| store.flush_layout(None, cx));
}

/// Flush including `window`, which is mid-close and unreachable through its
/// handle — gpui takes a window's slot for the duration of its dispatch.
/// This is how closing the last window still lands in the saved layout.
pub(crate) fn flush_layout_including(window: &Window, cx: &mut App) {
    let Some(store) = try_global(cx) else {
        return;
    };
    let extra = crate::workspace::window_in_hand(window, cx);
    store.update(cx, |store, cx| store.flush_layout(extra.as_ref(), cx));
}

impl ConnectionsStore {
    /// Install the store and hand back the producer side of the registry.
    pub fn init(cx: &mut App) -> RegistryHandle {
        let (entity, registry) = Self::prepare(cx);
        Self::activate(entity, cx);
        registry
    }

    /// Browse and configure targets before selecting live storage.
    pub(crate) fn prepare(cx: &mut App) -> (Entity<Self>, RegistryHandle) {
        let (tx, rx) = mpsc::channel();
        let lifetime = Arc::new(());
        let registry = RegistryHandle {
            tx,
            lifetime: Arc::downgrade(&lifetime),
        };
        let entity = cx.new(|cx| Self::new(rx, lifetime, cx));
        (entity, registry)
    }

    pub(crate) fn activate(entity: Entity<Self>, cx: &mut App) {
        let tasks = cx
            .default_global::<crate::background_tasks::BackgroundTasks>()
            .clone();
        entity.update(cx, |store, cx| {
            store.tasks = tasks;
            cx.notify();
        });
        cx.set_global(GlobalConnections(entity.clone()));
        cx.on_app_quit(move |cx| {
            entity.update(cx, |store, cx| store.flush_layout(None, cx));
            async {}
        })
        .detach();
    }

    fn new(
        registry_rx: mpsc::Receiver<RegistryOp>,
        lifetime: Arc<()>,
        cx: &mut Context<Self>,
    ) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            let ticks_per_autosave =
                (AUTOSAVE_INTERVAL.as_millis() / POLL_INTERVAL.as_millis()).max(1) as u32;
            let mut tick = 0u32;
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                tick = tick.wrapping_add(1);
                let autosave = tick.is_multiple_of(ticks_per_autosave);
                let alive = this.update(cx, |store, cx| {
                    let mut changed = false;
                    while let Ok(op) = store.registry_rx.try_recv() {
                        store.state.apply(op);
                        changed = true;
                    }
                    if autosave {
                        store.flush_layout(None, cx);
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut state = ConnectionsState::default();
        state.load_index(persist::load_index());
        Self {
            state,
            _registry_lifetime: lifetime,
            tasks: Default::default(),
            saved_layouts: Default::default(),
            registry_rx,
            _poll: poll,
        }
    }

    /// Snapshot each session's layout to each of its connections' files
    /// when it moved since the last write. The layout is "what the user ran
    /// while connected to X" — on reconnect to any X it is offered back.
    /// `extra` rides along for a window that is mid-close (see
    /// [`crate::workspace::WindowInHand`]).
    fn flush_layout(
        &mut self,
        extra: Option<&crate::workspace::WindowInHand>,
        cx: &mut Context<Self>,
    ) {
        for session in crate::Session::all(cx) {
            let ids: Vec<TargetId> = session
                .connections()
                .read(cx)
                .active
                .iter()
                .map(|conn| conn.target.id.clone())
                .collect();
            if ids.is_empty() {
                continue;
            }
            let Some(json) = crate::workspace::serialize_workspace(&session, extra, cx) else {
                // No tab of the session open: keep the snapshot taken while
                // one was, rather than wiping its saved layout with emptiness.
                continue;
            };
            for id in &ids {
                if let Err(err) = self.saved_layouts.save(id, &json, persist::save_layout) {
                    tracing::error!(%err, %id, "layout autosave failed");
                }
            }
        }
    }

    pub fn set_resolver(&mut self, resolver: AddressResolver) {
        self.state.set_resolver(resolver);
    }

    pub fn set_default_options(&mut self, options: OptionSpec) {
        self.state.set_default_options(options);
    }

    /// Record an answer to one of `target`'s knobs and, in every session
    /// where the target is live, restart its backend so the new value takes
    /// effect. Options are a connect-time snapshot; cancel-and-reconnect is
    /// the existing uniform teardown, so no backend needs live-update code.
    pub fn set_option(
        &mut self,
        target: &ConnectionTarget,
        key: &str,
        value: OptionValue,
        cx: &mut Context<Self>,
    ) {
        if self.state.options_for(target).get(key) == Some(&value) {
            return;
        }
        self.state.set_option(&target.id, key, value);
        if let Err(err) = persist::save_index(&self.state.index()) {
            tracing::error!(%err, "save connections index failed");
        }
        for session in crate::Session::all(cx) {
            if session.connections().read(cx).is_connected(&target.id) {
                self.disconnect(&target.id, &session, cx);
                self.connect(target.clone(), &session, cx);
            }
        }
        cx.notify();
    }

    pub fn toggle_favorite(&mut self, id: &TargetId, cx: &mut Context<Self>) {
        self.state.toggle_favorite(id);
        if let Err(err) = persist::save_index(&self.state.index()) {
            tracing::error!(%err, "save connections index failed");
        }
        cx.notify();
    }

    pub fn state(&self) -> &ConnectionsState {
        &self.state
    }

    pub fn upsert_target(&mut self, target: ConnectionTarget, cx: &mut Context<Self>) {
        self.state.upsert_target(target);
        cx.notify();
    }

    /// Stand up `target`'s backend against `session`'s DB. A no-op when the
    /// session is already connected to it.
    ///
    /// A session whose DB is a peer's cache mirrors only that peer: any
    /// other target is listed as failed, with no backend behind it, until
    /// it is disconnected.
    pub fn connect(
        &mut self,
        target: ConnectionTarget,
        session: &crate::Session,
        cx: &mut Context<Self>,
    ) {
        let connections = session.connections().clone();
        if connections.read(cx).is_connected(&target.id) {
            return;
        }
        let db = session.db().clone();
        let cancel = CancelToken::new();
        let status = StatusHandle::default();
        let cached = crate::session::cached_peer(session, cx);
        let others = connections.read(cx).active.iter().any(|c| !c.refused);
        if let Some(reason) = cache_refusal(cached, &target, others) {
            status.set(ConnectionStatus::Failed(reason));
            connections.update(cx, |connections, cx| {
                connections.push(
                    ActiveConnection {
                        target,
                        cancel,
                        status,
                        hydrator: None,
                        resolved: None,
                        last_generation: 0,
                        refused: true,
                    },
                    cx,
                )
            });
            cx.notify();
            return;
        }
        let connected = target.backend.connect(ConnectContext {
            db,
            cancel: cancel.clone(),
            status: status.clone(),
            options: self.state.options_for(&target),
            msg_source: target.msg_source,
            expect_instance: cached.map(|peer| peer.id),
            tasks: self.tasks.clone(),
        });
        if let Some(hydrator) = &connected.hydrator {
            session
                .hydrators()
                .insert(target.id.clone(), hydrator.clone());
        }
        let tasks = self.tasks.clone();
        if connected.local_authority {
            connections.update(cx, |connections, _| connections.spawn_lod_once(&tasks));
        }
        let now_unix = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default();
        self.state.record_connected(&target, now_unix);
        if let Err(err) = persist::save_index(&self.state.index()) {
            tracing::error!(%err, "save connections index failed");
        }
        connections.update(cx, |connections, cx| {
            connections.push(
                ActiveConnection {
                    target,
                    cancel,
                    status,
                    hydrator: connected.hydrator,
                    resolved: connected.resolved,
                    last_generation: 0,
                    refused: false,
                },
                cx,
            )
        });
        cx.notify();
    }

    /// Cancel `id`'s backend in `session`. The stellar executor drops the
    /// backend's tasks and IO when the token fires; there is no per-backend
    /// teardown.
    pub fn disconnect(&mut self, id: &TargetId, session: &crate::Session, cx: &mut Context<Self>) {
        let connections = session.connections().clone();
        if !connections.read(cx).is_connected(id) {
            return;
        }
        self.flush_layout(None, cx);
        let conn = connections.update(cx, |connections, cx| {
            let index = connections
                .active
                .iter()
                .position(|c| &c.target.id == id)
                .expect("checked above");
            cx.notify();
            connections.active.remove(index)
        });
        conn.cancel.cancel();
        conn.status.set(ConnectionStatus::Disconnected);
        if conn.hydrator.is_some() {
            session.hydrators().remove(id);
        }
        cx.notify();
    }
}

impl SessionConnections {
    pub(crate) fn new(
        db: Arc<DB>,
        hydrators: crate::hydration::Hydrators,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|_| Self {
            active: Vec::new(),
            db,
            hydrators,
            lod_spawned: false,
            _poll: None,
        })
    }

    pub fn active(&self) -> &[ActiveConnection] {
        &self.active
    }

    pub fn is_connected(&self, id: &TargetId) -> bool {
        self.active.iter().any(|c| &c.target.id == id)
    }

    fn push(&mut self, connection: ActiveConnection, cx: &mut Context<Self>) {
        self.active.push(connection);
        if self._poll.is_none() {
            self._poll = Some(self.poll(cx));
        }
        cx.notify();
    }

    /// Fold what backends report into the UI: late-bound discovery
    /// resolutions, and status changes.
    fn poll(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let alive = this.update(cx, |connections, cx| {
                    let mut changed = false;
                    // Apply late-bound discovery resolutions: the backend
                    // learned its mode after connect() returned, and the
                    // hydrator/authority routing happens here instead.
                    let mut resolutions = Vec::new();
                    for conn in &mut connections.active {
                        if let Some(rx) = &conn.resolved
                            && let Ok(resolved) = rx.try_recv()
                        {
                            conn.resolved = None;
                            conn.hydrator = resolved.hydrator.clone();
                            resolutions.push((conn.target.id.clone(), resolved));
                            changed = true;
                        }
                    }
                    for (id, resolved) in resolutions {
                        if let Some(hydrator) = resolved.hydrator {
                            connections.hydrators.insert(id, hydrator);
                        }
                        if resolved.local_authority {
                            let tasks = cx
                                .default_global::<crate::background_tasks::BackgroundTasks>()
                                .clone();
                            connections.spawn_lod_once(&tasks);
                        }
                    }
                    for conn in &mut connections.active {
                        let generation = conn.status.generation();
                        if generation != conn.last_generation {
                            conn.last_generation = generation;
                            changed = true;
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Spawn the DB-wide LoD companion for the first local-authority
    /// connection. Deliberately outlives the connection: the companion
    /// serves the whole DB, and its buckets stay valid after a disconnect.
    fn spawn_lod_once(&mut self, tasks: &crate::background_tasks::BackgroundTasks) {
        if self.lod_spawned {
            return;
        }
        self.lod_spawned = true;
        let db = self.db.clone();
        tasks.spawn(CancelToken::new(), move || async move {
            metor_db::lod::spawn(db);
            std::future::pending::<()>().await
        });
    }
}

/// Why a session caching `cached` won't connect `target`, with `others`
/// saying whether another connection is already live. A peer cache holds
/// one system's history; a second system, or something else answering in
/// its place, would write into it.
fn cache_refusal(
    cached: Option<crate::session::CachedPeer>,
    target: &ConnectionTarget,
    others: bool,
) -> Option<SharedString> {
    let cached = cached?;
    if target.peer == Some(cached.addr) && !others {
        return None;
    }
    Some(SharedString::from(format!(
        "This session caches {}; start a temporary session to mirror several systems",
        cached.addr
    )))
}

#[cfg(test)]
mod tests;
