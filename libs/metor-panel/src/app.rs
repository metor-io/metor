#![allow(unexpected_cfgs)]
use crate::theme::PanelThemeExt;

use std::net::SocketAddr;
use std::sync::Arc;

use crate::Session;
use crate::config::TabPlacement;
use crate::connections::{
    AddressResolver, ConnectionOption, ConnectionTarget, OptionSpec, RegistryHandle, TargetId,
};
use crate::inspector::Inspector;
use crate::inspector::edits::{self, change_pending, edit_value_rows, pending_edits, review_rows};
use crate::inspector::palette::{
    Category, InspectionItem, ItemProvider, ItemRegistry, LivePalette,
};
use crate::inspector::rows::InspectorRow;
use crate::inspector::{InspectorMode, InspectorRequest, OpenInspectorGlobal};
use crate::tiles::drag::DragSource;
use crate::tiles::panels::{OutlinePanelConfig, PlotPanelConfig, TraceConfig};
use crate::tiles::{
    OpenImageAction, OpenOutlineAction, OpenPivotTableAction, PlotComponentAction,
    PreviewPlotAction, TileGroup, TileGroupEvent,
};
use crate::views::dashboard::{DashboardPanel, deserialize_dashboard};
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, IntoElement, MouseUpEvent, Pixels, Point,
    Render, SharedString, Task, Window, actions, div, point, prelude::*, px, size,
};
use metor_db::DB;
#[cfg(not(target_family = "wasm"))]
use metor_db::Server;
use metor_gpui::Icon;
#[cfg(not(target_family = "wasm"))]
use stellarator::net::TcpListener;

actions!(
    metor_panel,
    [
        OpenPalette,
        OpenLeader,
        CycleTabForward,
        CycleTabBackward,
        NewTab,
        ClosePane,
        ToggleCmdLock,
        OpenReviewEdits,
        OpenConnections,
        ShowInspector,
    ]
);

const TITLEBAR_HEIGHT: f32 = 36.0;

/// Window-level view that owns the tile tree and any active inspector overlay.
///
/// Inspector requests come in asynchronously (from palette callbacks, tile
/// events, pending-edit flushes). They're queued into `pending_*` fields and
/// drained inside `render` so entity creation always happens on the render
/// thread with access to [`Window`] for focus transfer.
/// What a queued connection picker is for.
enum PickerFor {
    /// Adding targets to `session` (else the one on screen). `require`
    /// keeps it up until something connects: the first-open case.
    Targets {
        require: bool,
        session: Option<Session>,
    },
    /// Starting a new session, shown in this window.
    NewSession,
}

pub(crate) struct AppRoot {
    tiles: Entity<TileGroup>,
    /// This window's own instances of the consumer-supplied overlays. Built
    /// per window from [`OverlayBuilders`] — two windows never share one
    /// view entity, since element state and hitboxes are per-window.
    overlays: Vec<gpui::AnyView>,
    inspector: Option<Entity<Inspector>>,
    /// Anchored, non-focused plot preview shown while the user holds shift
    /// over a component name. Tracked separately from `inspector` so the
    /// underlying surface keeps focus and the modifiers-changed listener
    /// can dismiss without disturbing the regular inspector slot.
    hover_preview: Option<HoverPreview>,
    pending_inspector_request: Option<(
        Box<dyn crate::tiles::PaneItemHandle>,
        Entity<crate::tiles::Pane>,
        Point<Pixels>,
    )>,
    pending_pane_inspector_request: Option<(Entity<crate::tiles::Pane>, Point<Pixels>)>,
    pending_tab_menu: Option<(crate::tiles::TabId, Point<Pixels>)>,
    /// An empty pane whose Time Series button opened the trace wizard.
    pending_time_series: Option<Entity<crate::tiles::Pane>>,
    /// A new tab's pane, waiting for `render` to offer it the views.
    pending_new_tab: Option<Entity<crate::tiles::Pane>>,
    /// The titlebar's session list (tabs along the titlebar), open where
    /// it was clicked; the count keys each opening's fade.
    session_switcher: Option<Point<Pixels>>,
    switcher_openings: usize,
    pending_inspector_open: Option<InspectorRequest>,
    /// The transient chord menu, retained through its passive exit fade.
    /// Logical dismissal releases focus before the visual is removed.
    transient: Option<Entity<metor_gpui::chord::Transient>>,
    /// The connection picker, present only while open, mirroring `inspector`.
    connection_picker: Option<Entity<crate::connections::ConnectionPicker>>,
    /// Queued picker open, drained in `render` like the other pending
    /// requests so focus transfer has a `Window`.
    pending_connection_picker: Option<PickerFor>,
    /// A session heading's menu, waiting for `render` to open it.
    pending_session_menu: Option<(Session, Point<Pixels>)>,
    /// Every open session's connections, watched so the sidebar's headings
    /// repaint as their status changes.
    watched: Vec<(Session, gpui::Subscription)>,
    /// Armed by mouse-down on the titlebar's open space; the next mouse-move
    /// moves the window via `start_window_move` (macOS and Linux — Windows
    /// drags natively through the HTCAPTION hit-test).
    should_move: bool,
    /// Left edge of the tab sidebar at its last paint, which a drag on its
    /// resize edge measures the new width from.
    sidebar_left: std::rc::Rc<std::cell::Cell<Pixels>>,
    focus_handle: FocusHandle,
}

struct HoverPreview {
    inspector: Entity<Inspector>,
    /// Identifies the source so a redundant `PreviewPlotAction` for the same
    /// (component, indices) is a no-op rather than a flicker-rebuild.
    key: (
        metor_proto::types::ComponentId,
        smallvec::SmallVec<[usize; 4]>,
    ),
}

impl AppRoot {
    pub(crate) fn new(
        session: Session,
        tiles: Option<Entity<TileGroup>>,
        show_picker_if_disconnected: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        // Repaint the status bar when alarms change.
        cx.observe(session.alarms(), |_, _, cx| cx.notify())
            .detach();
        let tiles =
            tiles.unwrap_or_else(|| cx.new(|cx| TileGroup::new(vec![], session.clone(), cx)));
        cx.subscribe(&tiles, Self::handle_tile_event).detach();
        // Repaint the titlebar chip when connections change, and greet a
        // fresh session (nothing connected, nothing auto-connected) with
        // the picker instead of an empty tile tree.
        let mut pending_connection_picker = None;
        if let Some(store) = crate::connections::try_global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
            cx.observe(session.connections(), |_, _, cx| cx.notify())
                .detach();
            if show_picker_if_disconnected && session.connections().read(cx).active().is_empty() {
                pending_connection_picker = Some(PickerFor::Targets {
                    require: true,
                    session: None,
                });
            }
        }
        let overlays = build_overlays(cx);
        if let Some(registry) = crate::session::SessionRegistry::global(cx) {
            cx.observe(&registry, |this, _, cx| {
                this.watch_sessions(cx);
                cx.notify();
            })
            .detach();
        }
        let mut this = Self {
            tiles,
            overlays,
            inspector: None,
            hover_preview: None,
            pending_inspector_request: None,
            pending_pane_inspector_request: None,
            pending_tab_menu: None,
            pending_time_series: None,
            pending_new_tab: None,
            session_switcher: None,
            switcher_openings: 0,
            pending_inspector_open: None,
            transient: None,
            connection_picker: None,
            pending_connection_picker,
            pending_session_menu: None,
            watched: Vec::new(),
            should_move: false,
            sidebar_left: Default::default(),
            focus_handle: cx.focus_handle(),
        };
        this.watch_sessions(cx);
        this
    }

    /// Watch the connections of every open session, and of no other.
    fn watch_sessions(&mut self, cx: &mut Context<Self>) {
        let sessions = Session::all(cx);
        self.watched
            .retain(|(session, _)| sessions.contains(session));
        for session in sessions {
            if self.watched.iter().all(|(watched, _)| *watched != session) {
                let subscription = cx.observe(session.connections(), |_, _, cx| cx.notify());
                self.watched.push((session, subscription));
            }
        }
    }

    fn open_inspector_with(
        &mut self,
        rows: Vec<Box<dyn crate::inspector::rows::InspectorRow>>,
        mode: InspectorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut rows = rows;
        if let InspectorMode::Anchored(position) = mode {
            rows.extend(crate::tiles::dock::headerless_rows_at(
                &self.tiles,
                position,
                cx,
            ));
        }
        let parent_focus = self.focus_handle.clone();
        let inspector = cx.new(|cx| {
            let mut insp = Inspector::new(rows, mode, cx);
            insp.set_parent_focus(parent_focus);
            insp
        });
        cx.subscribe(
            &inspector,
            |this, inspector, _: &metor_gpui::motion::Closed, cx| {
                if this
                    .inspector
                    .as_ref()
                    .is_some_and(|current| current == &inspector)
                {
                    this.inspector = None;
                    cx.notify();
                }
            },
        )
        .detach();
        inspector.focus_handle(cx).focus(window, cx);
        self.inspector = Some(inspector);
        cx.notify();
    }

    /// The session the user is looking at in this window.
    fn session(&self, cx: &App) -> Session {
        self.tiles.read(cx).active_session()
    }

    pub(crate) fn tiles(&self) -> &Entity<TileGroup> {
        &self.tiles
    }

    fn toggle_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(inspector) = &self.inspector
            && !inspector.read(cx).dismissed
        {
            inspector.update(cx, |inspector, cx| inspector.dismiss(window, cx));
            return;
        }

        let rows = ItemRegistry::root_rows_for(&self.tiles, cx);
        self.open_inspector_with(rows, InspectorMode::Centered, window, cx);
        if let Some(inspector) = &self.inspector {
            inspector.update(cx, |inspector, _| {
                inspector.follow(LivePalette::new(&self.tiles).into_rows())
            });
        }
    }

    /// Open the transient chord menu. The leader keybinding is suppressed while
    /// a text field (Inspector search, node-editor inline edit) or the menu
    /// itself holds focus, so this only fires from the app's normal focus.
    fn open_leader(&mut self, _: &OpenLeader, window: &mut Window, cx: &mut Context<Self>) {
        let Some(on_open) = crate::inspector::open_inspector(cx) else {
            return;
        };
        let leader: SharedString = cx
            .global::<crate::config::PanelConfig>()
            .leader
            .clone()
            .into();
        let nodes =
            crate::transient::menu::default_menu(self.session(cx), self.tiles.clone(), on_open);
        let parent_focus = self.focus_handle.clone();
        let transient = cx.new(|cx| {
            let mut t = metor_gpui::chord::Transient::new(leader, nodes, cx);
            t.set_parent_focus(parent_focus);
            t
        });
        cx.subscribe(
            &transient,
            |this, transient, _: &metor_gpui::motion::Closed, cx| {
                if this
                    .transient
                    .as_ref()
                    .is_some_and(|current| current == &transient)
                {
                    this.transient = None;
                    cx.notify();
                }
            },
        )
        .detach();
        transient.focus_handle(cx).focus(window, cx);
        self.transient = Some(transient);
        cx.notify();
    }

    fn open_connections(
        &mut self,
        _: &OpenConnections,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(picker) = &self.connection_picker
            && !picker.read(cx).dismissed
        {
            return;
        }
        self.pending_connection_picker = Some(PickerFor::NewSession);
        cx.notify();
    }

    fn open_new_session_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = crate::connections::try_global(cx) else {
            return;
        };
        let parent_focus = self.focus_handle.clone();
        let tiles = self.tiles.downgrade();
        let picker = cx.new(|cx| {
            let mut picker =
                crate::connections::ConnectionPicker::for_new_session(store, tiles, cx);
            picker.set_parent_focus(parent_focus);
            picker
        });
        picker.focus_handle(cx).focus(window, cx);
        self.connection_picker = Some(picker);
        cx.notify();
    }

    fn open_connection_picker(
        &mut self,
        require_connection: bool,
        session: Option<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = crate::connections::try_global(cx) else {
            return;
        };
        let parent_focus = self.focus_handle.clone();
        let session = session.unwrap_or_else(|| self.session(cx));
        let picker = cx.new(|cx| {
            let mut picker = crate::connections::ConnectionPicker::new(
                store,
                Some(session),
                require_connection,
                cx,
            );
            picker.set_parent_focus(parent_focus);
            picker
        });
        picker.focus_handle(cx).focus(window, cx);
        self.connection_picker = Some(picker);
        cx.notify();
    }

    /// A session heading's menu: add a target to it, rename it, or look at
    /// its storage.
    fn session_menu(&self, session: Session, cx: &mut Context<Self>) -> Vec<Box<dyn InspectorRow>> {
        use crate::inspector::rows::{CommandRow, NavRow};
        let root = cx.entity().downgrade();
        let tiles = self.tiles.clone();
        let add = session.clone();
        let rename = session.clone();
        vec![
            Box::new(CommandRow::new(
                "Add target…",
                Arc::new(move |_, cx| {
                    let _ = root.update(cx, |root, cx| {
                        root.pending_connection_picker = Some(PickerFor::Targets {
                            require: false,
                            session: Some(add.clone()),
                        });
                        cx.notify();
                    });
                }),
            )),
            Box::new(CommandRow::new(
                "Rename",
                Arc::new(move |window, cx| {
                    tiles.update(cx, |tiles, cx| tiles.begin_rename(&rename, window, cx));
                }),
            )),
            Box::new(NavRow::new(
                "Storage & snapshot",
                "",
                Box::new(move |cx| crate::session::rows(&session, cx)),
            )),
        ]
    }

    fn cycle_tab_forward(
        &mut self,
        _: &CycleTabForward,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tiles.update(cx, |tiles, cx| tiles.cycle_tab(true, cx));
    }

    fn cycle_tab_backward(
        &mut self,
        _: &CycleTabBackward,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tiles
            .update(cx, |tiles, cx| tiles.cycle_tab(false, cx));
    }

    fn new_tab(&mut self, _: &NewTab, _window: &mut Window, cx: &mut Context<Self>) {
        self.tiles.update(cx, |tiles, cx| {
            tiles.new_tab(cx);
        });
    }

    /// Close the current tab, or the window once it is down to one empty
    /// tab.
    /// Cmd-W: close the panel the user last worked in. Its tab goes with
    /// its last panel, and the window once a lone empty panel is all
    /// that's left.
    fn close_pane(&mut self, _: &ClosePane, window: &mut Window, cx: &mut Context<Self>) {
        let tiles = self.tiles.read(cx);
        let Some(pane) = tiles.active_pane(cx) else {
            return;
        };
        if tiles.tab_count() == 1 && tiles.panes().len() == 1 && pane.read(cx).is_empty() {
            crate::window_controls::close_window(window, cx);
            return;
        }
        pane.update(cx, |pane, cx| pane.close(cx));
    }

    fn toggle_cmd_lock(&mut self, _: &ToggleCmdLock, _window: &mut Window, cx: &mut Context<Self>) {
        edits::toggle_lock(&self.session(cx), cx);
        cx.notify();
    }

    fn open_review_edits(
        &mut self,
        _: &OpenReviewEdits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = review_rows(self.session(cx), cx);
        self.open_inspector_with(rows, InspectorMode::Centered, window, cx);
    }

    fn open_entity_inspector(
        &mut self,
        entity: &gpui::AnyEntity,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rows) =
            crate::inspector::reflect::rows_for_any_entity(entity, &self.session(cx), cx)
        {
            self.open_inspector_with(rows, InspectorMode::Anchored(position), window, cx);
        } else {
            tracing::debug!("no inspector rows for entity");
        }
    }

    /// Anchored inspector for an empty pane's header right-click: the
    /// pane's own settings plus an "Add View" submenu reusing the palette's
    /// new-panel rows, so both entry points create views through the same
    /// wizards.
    fn open_pane_inspector(
        &mut self,
        pane: Entity<crate::tiles::Pane>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = pane.read(cx).session().clone();
        let mut rows =
            crate::inspector::reflect::rows_for_any_entity(&pane.clone().into_any(), &session, cx)
                .unwrap_or_default();
        rows.extend(crate::tiles::dock::pane_rows(&pane, cx));
        let on_open_inspector = crate::inspector::open_inspector(cx);
        rows.push(Box::new(crate::inspector::rows::NavRow::new(
            "Add View",
            SharedString::new_static(""),
            Box::new(move |_| {
                crate::tiles::panels::new_panel_rows(
                    session.clone(),
                    pane.clone(),
                    on_open_inspector.clone(),
                )
            }),
        )));
        self.open_inspector_with(rows, InspectorMode::Anchored(position), window, cx);
    }

    fn handle_inspect_entity(
        &mut self,
        action: &crate::inspector::InspectEntity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_entity_inspector(&action.entity, action.position, window, cx)
    }

    fn handle_plot_component_action(
        &mut self,
        action: &PlotComponentAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.tiles.read(cx).active_pane(cx) else {
            return;
        };
        let indices: &[usize] = if action.indices.is_empty() {
            &[0]
        } else {
            &action.indices
        };
        let traces = crate::views::time_series::traces_for_component(
            self.session(cx).db(),
            action.component_id,
            indices,
            cx,
        );
        let cfg = PlotPanelConfig {
            traces: traces.iter().map(TraceConfig::from).collect(),
            ..Default::default()
        };
        crate::tiles::panels::add_registered_panel(&pane, "time_series_plot", &cfg, cx);
    }

    fn handle_open_image_action(
        &mut self,
        action: &OpenImageAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.tiles.read(cx).active_pane(cx) else {
            return;
        };
        let id = action.component_id;
        let Some(name) = self
            .session(cx)
            .db()
            .with_state(|s| s.get_component_metadata(id).map(|m| m.name.clone()))
        else {
            return;
        };
        let config = crate::views::image_view::image_view_config(name);
        crate::tiles::panels::add_registered_panel_state(&pane, "image_view", &config, cx);
    }

    fn handle_open_outline_action(
        &mut self,
        action: &OpenOutlineAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.tiles.read(cx).active_pane(cx) else {
            return;
        };
        let cfg = OutlinePanelConfig {
            root: action.root.to_string(),
            ..Default::default()
        };
        crate::tiles::panels::add_registered_panel(&pane, "component_outline", &cfg, cx);
    }

    fn handle_open_pivot_table_action(
        &mut self,
        action: &OpenPivotTableAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.tiles.read(cx).active_pane(cx) else {
            return;
        };
        crate::tiles::panels::add_registered_panel(&pane, "pivot_table", &action.config, cx);
    }

    fn handle_preview_plot_action(
        &mut self,
        action: &PreviewPlotAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (action.component_id, action.indices.clone());
        if self
            .hover_preview
            .as_ref()
            .is_some_and(|hp| hp.key == key && !hp.inspector.read(cx).dismissed)
        {
            return;
        }

        let traces = crate::inspector::plot_preview::preview_traces(
            self.session(cx).db(),
            action.component_id,
            &action.indices,
            cx,
        );
        if traces.is_empty() {
            return;
        }

        let spec = crate::inspector::plot_preview::build_plot_preview(self.session(cx), traces, cx);
        let mode = InspectorMode::Anchored(action.anchor);
        let inspector = cx.new(|cx| {
            let mut insp = Inspector::with_view(spec, mode, cx);
            insp.set_passive();
            insp
        });
        self.hover_preview = Some(HoverPreview { inspector, key });
        cx.notify();
    }

    /// A left-button release outside this window's viewport while a pane or
    /// tab drag is live: tear it out into its own window at the drop point.
    ///
    /// Registered as `on_mouse_up_out`, which also fires for a release over
    /// occluded chrome (the titlebar, an overlay) — the viewport test is what
    /// separates "dropped on nothing in this window" (a no-op, as before)
    /// from "dropped on the desktop".
    fn handle_drag_out(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::drag_relay::release(event.position, window, cx)
            || !cx.has_active_drag()
            || in_viewport(event.position, window)
        {
            return;
        }
        let Some(drag) = crate::tiles::take_active_drag(cx) else {
            return;
        };
        // Screen-space drop point: the new window's titlebar lands where
        // the chip was, the pointer holding it as it held the chip.
        let window_size = torn_size(&drag.source, window, cx);
        let titlebar_inset = point(
            px(0.0),
            px((TITLEBAR_HEIGHT - metor_gpui::CONTROL_HEIGHT) / 2.0),
        );
        let origin = window.bounds().origin + event.position - drag.grab - titlebar_inset;
        let session = self.session(cx);
        // Deferred: opening and closing windows mid-dispatch re-enters the
        // platform layer.
        cx.defer(move |cx: &mut App| {
            let tiles = match drag.source {
                DragSource::Pane(pane) => {
                    let Some(owner) = pane.read(cx).owner() else {
                        return;
                    };
                    owner.update(cx, |owner, cx| owner.split_off_pane(pane, cx))
                }
                DragSource::Tab(group, id) => {
                    group.update(cx, |group, cx| group.split_off_tab(id, cx))
                }
            };
            let Some(tiles) = tiles else {
                return;
            };
            let opened = crate::workspace::open_panel_window(
                session,
                Some(Bounds {
                    origin,
                    size: window_size,
                }),
                Some(tiles),
                false,
                cx,
            );
            // Only once the new window is up: where the app quits with its last
            // window, closing the source first could end it.
            let source = drag.source_window;
            cx.spawn(async move |cx| {
                opened.await;
                cx.update(|cx| close_if_emptied(source, cx));
            })
            .detach();
        });
    }

    /// Show the window a drag would tear out, in miniature, while the drag
    /// is outside this window, and put it away when the drag comes back.
    fn handle_tile_event(
        &mut self,
        _tiles: Entity<TileGroup>,
        event: &TileGroupEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TileGroupEvent::Inspect {
                item,
                pane,
                position,
            } => {
                let item = item.clone_handle();
                self.pending_inspector_request = Some((item, pane.clone(), *position));
                cx.notify();
            }
            TileGroupEvent::InspectTab { tab, position } => {
                self.pending_tab_menu = Some((*tab, *position));
                cx.notify();
            }
            TileGroupEvent::InspectSession { session, position } => {
                self.pending_session_menu = Some((session.clone(), *position));
                cx.notify();
            }
            TileGroupEvent::InspectPane { pane, position } => {
                self.pending_pane_inspector_request = Some((pane.clone(), *position));
                cx.notify();
            }
            TileGroupEvent::NewTimeSeries { pane } => {
                self.pending_time_series = Some(pane.clone());
                cx.notify();
            }
            TileGroupEvent::NewTab { pane } => {
                self.pending_new_tab = Some(pane.clone());
                cx.notify();
            }
        }
    }
}

impl Focusable for AppRoot {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AppRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::frame_stats::start();
        crate::frame_stats::bump(&crate::frame_stats::DRAWS);
        if let Some(picker) = &self.connection_picker
            && picker.read(cx).dismissed
        {
            self.connection_picker = None;
            self.focus_handle.focus(window, cx);
        }

        match self.pending_connection_picker.take() {
            Some(PickerFor::Targets { require, session }) => {
                self.open_connection_picker(require, session, window, cx)
            }
            Some(PickerFor::NewSession) => self.open_new_session_picker(window, cx),
            None => {}
        }

        if let Some((item, pane, position)) = self.pending_inspector_request.take() {
            let entity = item.entity_any(cx);
            let mut rows =
                crate::inspector::reflect::rows_for_any_entity(&entity, &self.session(cx), cx)
                    .unwrap_or_default();
            rows.extend(crate::tiles::dock::pane_rows(&pane, cx));
            if !rows.is_empty() {
                self.open_inspector_with(rows, InspectorMode::Anchored(position), window, cx);
            }
        }

        if let Some((tab, position)) = self.pending_tab_menu.take() {
            let rows = crate::tiles::dock::tab_rows(&self.tiles, tab);
            self.open_inspector_with(rows, InspectorMode::Anchored(position), window, cx);
        }

        if let Some((session, position)) = self.pending_session_menu.take() {
            let rows = self.session_menu(session, cx);
            self.open_inspector_with(rows, InspectorMode::Anchored(position), window, cx);
        }

        if let Some((pane, position)) = self.pending_pane_inspector_request.take() {
            self.open_pane_inspector(pane, position, window, cx);
        }

        if let Some(pane) = self.pending_time_series.take() {
            let rows = crate::tiles::panels::pane_add_menu(
                pane.read(cx).session().clone(),
                pane,
                crate::inspector::open_inspector(cx),
            )
            .time_series_rows();
            self.open_inspector_with(rows, InspectorMode::Centered, window, cx);
        }

        if let Some(pane) = self.pending_new_tab.take() {
            let rows = crate::tiles::panels::new_panel_rows(
                pane.read(cx).session().clone(),
                pane,
                crate::inspector::open_inspector(cx),
            );
            self.open_inspector_with(rows, InspectorMode::Centered, window, cx);
        }

        if let Some(request) = self.pending_inspector_open.take() {
            self.open_inspector_with(request.rows, request.mode, window, cx);
        }

        // Look before taking: a change notifies the queue, which redraws
        // every cached view that reads it.
        let session = self.session(cx);
        if pending_edits(&session, cx).pending_request.is_some()
            && let Some(request) =
                change_pending(&session, cx, |pending| pending.pending_request.take())
        {
            let mode = request
                .anchor
                .map(InspectorMode::Anchored)
                .unwrap_or(InspectorMode::Centered);
            let rows = edit_value_rows(session.clone(), request);
            self.open_inspector_with(rows, mode, window, cx);
        }

        if pending_edits(&session, cx).open_review_requested {
            change_pending(&session, cx, |pending| {
                pending.open_review_requested = false
            });
            let rows = review_rows(session, cx);
            self.open_inspector_with(rows, InspectorMode::Centered, window, cx);
        }

        let theme = metor_gpui::theme(cx);
        let font_family = metor_gpui::font_family(cx);
        let placement = crate::tiles::tab_bar::placement(cx);
        let titlebar = self.render_titlebar(&theme, placement, window, cx);
        let sidebar = (placement == crate::config::TabPlacement::Side)
            .then(|| self.render_tab_sidebar(&theme, window, cx));

        let mut root = div()
            .id("app-root")
            // Names the root so context-gated keybindings (the leader, which is
            // bound with [`NOT_TYPING`]) have a non-empty
            // context stack to evaluate against — gpui's predicate eval returns
            // false for an empty stack, so without this the leader never fires.
            // `PaneZoomed` sits on the root rather than the tile group so the
            // zoom's escape works without focus inside a pane.
            .key_context(if self.tiles.read(cx).zoomed().is_some() {
                "AppRoot PaneZoomed"
            } else {
                "AppRoot"
            })
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::toggle_palette))
            .on_action(cx.listener(Self::open_leader))
            .on_action(cx.listener(Self::cycle_tab_forward))
            .on_action(cx.listener(Self::cycle_tab_backward))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_pane))
            .on_action(cx.listener(|this, _: &crate::tiles::ExitZoom, _, cx| {
                this.tiles.update(cx, |tiles, cx| tiles.exit_zoom(cx));
            }))
            .on_action(cx.listener(Self::toggle_cmd_lock))
            .on_action(cx.listener(Self::handle_inspect_entity))
            .on_action(cx.listener(Self::handle_plot_component_action))
            .on_action(cx.listener(Self::handle_open_outline_action))
            .on_action(cx.listener(Self::handle_open_pivot_table_action))
            .on_action(cx.listener(Self::handle_open_image_action))
            .on_action(cx.listener(Self::handle_preview_plot_action))
            .on_action(cx.listener(Self::open_review_edits))
            .on_action(cx.listener(Self::open_connections))
            .on_action(cx.listener(Self::show_inspector))
            .on_action(
                cx.listener(|_, _: &crate::session::SaveSnapshot, window, cx| {
                    crate::session::save(window, cx)
                }),
            )
            .on_action(
                cx.listener(|_, _: &crate::session::SaveSnapshotAs, window, cx| {
                    crate::session::save_as(window, cx)
                }),
            )
            .on_action(
                cx.listener(|_, _: &crate::session::OpenRecording, window, cx| {
                    crate::session::open_recording(window, cx)
                }),
            )
            .on_action(cx.listener(|_, _: &crate::session::QuitPanel, window, cx| {
                crate::session::request_quit(window, cx)
            }))
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui::ModifiersChangedEvent, _window, cx| {
                    if !event.modifiers.shift && this.hover_preview.take().is_some() {
                        cx.notify();
                    }
                },
            ))
            // An in-window mouse-up ends any tab drag through the normal
            // drop handlers; clear the mirror so it can't go stale. Fires
            // exactly when `on_mouse_up_out` below doesn't (hover is the
            // gate for both, in opposite directions).
            .capture_any_mouse_up(|event, window, cx| {
                crate::drag_relay::release(event.position, window, cx);
                crate::tiles::take_active_drag(cx);
            })
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::handle_drag_out))
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    |_, _, window, _| {
                        crate::drag_chip::listen(window);
                        crate::drag_relay::listen(window);
                    },
                )
                .absolute()
                .size_0(),
            )
            .on_drop(|_: &crate::tiles::drag::SidebarResizeDrag, _, cx| {
                crate::tiles::tab_bar::save_sidebar_width(cx)
            })
            .font_family(font_family)
            .flex()
            .flex_row()
            .size_full()
            // Linux client-side decorations render into a transparent surface,
            // so the root must paint its own opaque background. On macOS the
            // content paints its own, leaving the side tabs translucent.
            .when(!cfg!(target_os = "macos"), |root| root.bg(theme.bg_primary))
            .children(sidebar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(theme.bg_primary)
                    .child(titlebar)
                    .child(div().flex_1().min_h_0().child(self.tiles.clone())),
            );

        if let Some(position) = self.session_switcher {
            root = root.child(self.render_session_switcher(position, cx));
        }

        if let Some(inspector) = &self.inspector {
            root = root.child(inspector.clone());
        }

        if let Some(transient) = &self.transient {
            root = root.child(transient.clone());
        }

        if let Some(picker) = &self.connection_picker {
            root = root.child(picker.clone());
        }

        if let Some(preview) = &self.hover_preview {
            root = root.child(preview.inspector.clone());
        }

        // Consumer-supplied overlays, mounted last so they draw over everything.
        // Each is an opaque view this window built for itself at construction
        // (e.g. a modal that renders nothing until its own state says otherwise).
        for view in &self.overlays {
            root = root.child(view.clone());
        }

        crate::window_controls::client_side_decorations(root, true, window, cx)
    }
}

/// Consumer-supplied overlay constructors, installed via [`PanelApp::overlay`].
/// Held in a global as constructors rather than views so every window builds
/// its own instances.
struct OverlayBuilders(Vec<std::rc::Rc<dyn Fn(&mut App) -> gpui::AnyView>>);

impl gpui::Global for OverlayBuilders {}

/// Build this window's own instances of the consumer-supplied overlays. Both
/// [`AppRoot`] and the startup screen call this, so no two windows share a
/// view entity — element state and hitboxes are per-window.
pub(crate) fn build_overlays(cx: &mut App) -> Vec<gpui::AnyView> {
    let builders = cx
        .try_global::<OverlayBuilders>()
        .map(|b| b.0.clone())
        .unwrap_or_default();
    builders.iter().map(|build| build(cx)).collect()
}

/// Install the consumer's overlay constructors as a global. Called before the
/// startup screen opens and again before the first app window, so overlays are
/// mountable in both; the builders are cloned rather than consumed because the
/// startup screen hands the [`PanelApp`] on to `start` afterwards.
pub(crate) fn install_overlay_builders(
    overlays: &[std::rc::Rc<dyn Fn(&mut App) -> gpui::AnyView>],
    cx: &mut App,
) {
    cx.set_global(OverlayBuilders(overlays.to_vec()));
}

impl AppRoot {
    /// Active-alarm summary shown on the left of the title bar; clicking opens the alarm
    /// panel. Colored by the highest active severity.
    fn render_alarm_summary(
        &self,
        theme: &metor_gpui::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let mut bar = div()
            .id("alarm-summary")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(px(11.0))
            .text_color(theme.text_secondary)
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.open_alarms(cx)));

        {
            let session = self.session(cx);
            let store = session.alarms().read(cx);
            let state = store.state();
            // Pending, not active: a latched alarm still wants an operator, and a
            // shelved one deliberately does not light the bar.
            let pending = state.pending_count();
            if pending == 0 {
                bar = bar.child(Icon::Dot.svg(7.0, theme.control_active));
            } else {
                if let Some(severity) = state.highest_pending_severity() {
                    let idx = crate::alarms::severity_index(severity);
                    bar = bar.child(Icon::Dot.svg(7.0, theme.alarm_color(idx)));
                }
                let counts = state.counts_by_severity();
                for idx in (0..counts.len()).rev() {
                    if counts[idx] == 0 {
                        continue;
                    }
                    let label = match idx {
                        2 => "crit",
                        1 => "warn",
                        _ => "info",
                    };
                    bar = bar.child(
                        div()
                            .text_color(theme.alarm_color(idx))
                            .child(SharedString::from(format!("{} {}", counts[idx], label))),
                    );
                }
                bar = bar.child(SharedString::from(format!(
                    "{pending} pending, {} unacked",
                    state.unacked_count()
                )));
            }
        }

        bar.into_any_element()
    }

    /// Reveal the inspector pane, or split the active pane to open one
    /// beside it. The current pane becomes its first target, so it opens on
    /// what the user was looking at rather than empty.
    fn show_inspector(&mut self, _: &ShowInspector, _window: &mut Window, cx: &mut Context<Self>) {
        use crate::inspector::target::{self, INSPECTOR_PANE_KEY};
        let open = self.tiles.read(cx).all_panes().any(|pane| {
            pane.read(cx)
                .item()
                .is_some_and(|item| item.serialization_key() == INSPECTOR_PANE_KEY)
        });
        if open {
            self.tiles.update(cx, |tiles, cx| {
                tiles.focus_or_open(INSPECTOR_PANE_KEY, |_| None, cx)
            });
            return;
        }
        let Some(active) = self.tiles.read(cx).active_pane(cx) else {
            return;
        };
        target::select_pane(&active, cx);
        let registry = cx.global::<crate::tiles::ItemRegistry>().clone();
        let session = active.read(cx).session().clone();
        let pane = cx.new(|cx| {
            let item = registry.deserialize(INSPECTOR_PANE_KEY, "{}", &session, cx);
            crate::tiles::Pane::new(item, session, cx)
        });
        self.tiles.update(cx, |tiles, cx| {
            tiles.split_pane(&active, pane, crate::tiles::SplitDirection::Right, cx)
        });
    }

    /// Reveal the alarm panel: focus the existing alarms tab wherever it lives
    /// in the layout, opening a fresh one in the active pane only when none is
    /// open.
    fn open_alarms(&mut self, cx: &mut Context<Self>) {
        let registry = cx.global::<crate::tiles::ItemRegistry>().clone();
        self.tiles.update(cx, |tiles, cx| {
            let session = tiles.active_session();
            tiles.focus_or_open(
                "alarm",
                |cx| registry.deserialize("alarm", "{}", &session, cx),
                cx,
            );
        });
    }

    /// A flat, borderless titlebar control: quiet at rest, background on
    /// hover. The titlebar reads as one surface instead of a row of pills,
    /// and stays compact so the tabs beside it get the room.
    fn titlebar_segment(theme: &metor_gpui::Theme, id: &'static str) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .h(px(metor_gpui::CONTROL_HEIGHT))
            .px(px(8.0))
            .rounded(px(metor_gpui::CONTROL_RADIUS))
            .flex()
            .flex_shrink_0()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .text_color(theme.text_primary)
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_primary))
    }

    fn titlebar_separator(theme: &metor_gpui::Theme) -> gpui::Div {
        div()
            .w(px(1.0))
            .h(px(12.0))
            .flex_shrink_0()
            .bg(theme.border_primary)
    }

    /// Make `area` drag the window: natively on Windows (the HTCAPTION
    /// hit-test), and by handing the press to the platform on macOS and
    /// Linux, with a double-click zooming the window.
    fn window_drag_area(
        &self,
        area: gpui::Stateful<gpui::Div>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        area.window_control_area(gpui::WindowControlArea::Drag)
            // Occluded so a press never hovers the root's `track_focus`
            // hitbox: gpui's focus-transfer listener calls
            // `prevent_default()`, and the Windows backend treats a
            // default-prevented mouse-down as handled — swallowing the
            // WM_NCLBUTTONDOWN that starts the native caption drag.
            .occlude()
            // Mouse-down arms, the first mouse-move with the button still
            // held starts the window move. A press on a tab never arms it
            // (tabs stop it), and a pane or tab drag passing over the bar
            // must not be taken over by an arm left from an earlier press.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| this.should_move = true),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                    if this.should_move {
                        this.should_move = false;
                        if event.pressed_button == Some(gpui::MouseButton::Left)
                            && !cx.has_active_drag()
                        {
                            window.start_window_move();
                        }
                    }
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| this.should_move = false),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, _| this.should_move = false))
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    if cfg!(target_os = "macos") {
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                }
            })
            .when(
                matches!(
                    window.window_decorations(),
                    gpui::Decorations::Client { .. }
                ) && window.window_controls().window_menu,
                |bar| {
                    bar.on_mouse_down(gpui::MouseButton::Right, |event, window, _| {
                        window.show_window_menu(event.position);
                    })
                },
            )
    }

    /// The tabs as a sidebar the full height of the window. Its top row
    /// sits level with the titlebar, holds the macOS traffic lights, and
    /// drags the window like the titlebar does.
    fn render_tab_sidebar(
        &self,
        theme: &metor_gpui::Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use crate::tiles::tab_bar;
        let width = tab_bar::sidebar_width(cx);
        let new_session = crate::connections::try_global(cx).map(|_| {
            div()
                .id("new-session")
                .debug_selector(|| "new-session".into())
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .size(px(metor_gpui::CONTROL_HEIGHT))
                .rounded(px(metor_gpui::CONTROL_RADIUS))
                .cursor_pointer()
                .hover(|s| s.bg(theme.bg_primary))
                .child(metor_gpui::Icon::Add.svg(13.0, theme.text_secondary))
                .tooltip(|_, cx| metor_gpui::TooltipText::build("New session".into(), cx))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.pending_connection_picker = Some(PickerFor::NewSession);
                    cx.notify();
                }))
        });
        let header = self.window_drag_area(
            div()
                .id("tab-sidebar-header")
                .w_full()
                .h(px(TITLEBAR_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .pr(px(6.0))
                .children(new_session),
            window,
            cx,
        );
        let left = self.sidebar_left.clone();
        let hover_color = theme.text_tertiary;
        let handle = div()
            .id("tab-sidebar-resize")
            .debug_selector(|| "tab-sidebar-resize".into())
            .absolute()
            .top_0()
            .right_0()
            .h_full()
            .w(px(5.0))
            .occlude()
            .cursor(gpui::CursorStyle::ResizeColumn)
            .group("tab-sidebar-resize")
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .h_full()
                    .w(px(1.0))
                    .group_hover("tab-sidebar-resize", move |s| s.bg(hover_color)),
            )
            .on_drag(crate::tiles::drag::SidebarResizeDrag, |drag, _, _, cx| {
                cx.new(|_| drag.clone())
            })
            .on_drag_move(
                move |event: &gpui::DragMoveEvent<crate::tiles::drag::SidebarResizeDrag>, _, cx| {
                    tab_bar::set_sidebar_width(event.event.position.x - left.get(), cx);
                },
            );
        let left = self.sidebar_left.clone();
        div()
            .id("tab-sidebar")
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .w(width)
            .flex_shrink_0()
            .pb(px(6.0))
            .bg(if cfg!(target_os = "macos") {
                theme.tab_sidebar_bg()
            } else {
                theme.bg_secondary
            })
            .border_r_1()
            .border_color(theme.border_primary)
            .child(
                gpui::canvas(
                    move |bounds, _, _| left.set(bounds.origin.x),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(header)
            .child(tab_bar::tab_list(
                &self.tiles,
                crate::config::TabPlacement::Side,
                cx,
            ))
            .child(handle)
            .into_any_element()
    }

    /// With tabs along the titlebar, the titlebar's identity is the session
    /// on screen; clicking lists every session to switch to.
    fn render_session_segment(
        &self,
        theme: &metor_gpui::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let session = self.session(cx);
        let status = session
            .connections()
            .read(cx)
            .active()
            .first()
            .map(|connection| connection.status());
        Self::titlebar_segment(theme, "session-segment")
            .debug_selector(|| "session-segment".into())
            .when_some(status, |segment, status| {
                segment.child(metor_gpui::Icon::Dot.svg(
                    7.0,
                    crate::tiles::session_header::status_color(&status, theme),
                ))
            })
            .child(session.name(cx))
            .child(metor_gpui::Icon::ChevronDown.svg(9.0, theme.text_tertiary))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.session_switcher = match this.session_switcher {
                        Some(_) => None,
                        None => {
                            this.switcher_openings += 1;
                            Some(event.position)
                        }
                    };
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// The titlebar's session list: each open session's name, which shows
    /// it here, a "+" for a new tab in it, and its menu on right-click; then
    /// "Connect…" to start another.
    fn render_session_switcher(
        &self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = metor_gpui::theme(cx);
        let shown = self.session(cx);
        let mut card = metor_gpui::menu::menu_card(cx)
            .id("session-switcher")
            .debug_selector(|| "session-switcher".into())
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.session_switcher = None;
                cx.notify();
            }));
        for (ix, session) in Session::all(cx).into_iter().enumerate() {
            let show = session.clone();
            let menu = session.clone();
            let add = session.clone();
            let border_primary = theme.border_primary;
            let new_tab = div()
                .id(("session-switcher-new-tab", ix))
                .debug_selector(move || format!("session-switcher-new-tab-{ix}"))
                .flex()
                .items_center()
                .justify_center()
                .size(px(18.0))
                .rounded(px(3.0))
                .hover(move |s| s.bg(border_primary))
                .child(metor_gpui::Icon::Add.svg(10.0, theme.text_tertiary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.session_switcher = None;
                    this.tiles.update(cx, |tiles, cx| {
                        tiles.new_tab_in(&add, cx);
                    });
                    cx.notify();
                }));
            let status = session
                .connections()
                .read(cx)
                .active()
                .first()
                .map(|connection| connection.status());
            card = card.child(
                metor_gpui::row::row_base(ix, session == shown, cx)
                    .debug_selector(move || format!("session-switcher-{ix}"))
                    .gap(px(6.0))
                    .when_some(status, |row, status| {
                        row.child(metor_gpui::Icon::Dot.svg(
                            7.0,
                            crate::tiles::session_header::status_color(&status, &theme),
                        ))
                    })
                    .child(
                        metor_gpui::row::row_label(session.name(cx), theme.text_primary)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(new_tab)
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.session_switcher = None;
                            this.pending_session_menu = Some((menu.clone(), event.position));
                            cx.notify();
                        }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.session_switcher = None;
                        this.tiles
                            .update(cx, |tiles, cx| tiles.show_session(&show, cx));
                        cx.notify();
                    })),
            );
        }
        if crate::connections::try_global(cx).is_some() {
            let ix = Session::all(cx).len();
            card = card.child(metor_gpui::menu::menu_separator(cx)).child(
                metor_gpui::menu::menu_item(ix, "Connect…", false, cx)
                    .debug_selector(|| "session-switcher-connect".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.session_switcher = None;
                        this.pending_connection_picker = Some(PickerFor::NewSession);
                        cx.notify();
                    })),
            );
        }
        metor_gpui::menu::floating(
            ("session-switcher-open", self.switcher_openings),
            Some(position + gpui::point(px(0.0), px(12.0))),
            gpui::Anchor::TopLeft,
            card,
            cx,
        )
    }

    fn render_titlebar(
        &self,
        theme: &metor_gpui::Theme,
        placement: crate::config::TabPlacement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let session = self.session(cx);
        let pending = pending_edits(&session, cx);
        let edit_count = pending.edits.len();
        let locked = pending.locked;

        let icon = if locked {
            metor_gpui::Icon::Lock
        } else {
            metor_gpui::Icon::LockOpen
        };
        let icon_color = if locked {
            theme.text_tertiary
        } else {
            theme.text_primary
        };
        let lock_button = div()
            .id("cmd-lock")
            .flex()
            .items_center()
            .justify_center()
            .w(px(metor_gpui::CONTROL_HEIGHT))
            .h(px(metor_gpui::CONTROL_HEIGHT))
            .flex_shrink_0()
            .rounded(px(metor_gpui::CONTROL_RADIUS))
            .child(icon.svg(13.0, icon_color))
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_primary))
            .on_mouse_down(gpui::MouseButton::Left, {
                let session = session.clone();
                move |_, _window, cx| {
                    edits::toggle_lock(&session, cx);
                    cx.refresh_windows();
                }
            });

        // Occluded so these controls win the non-client hit-test: without it,
        // Windows resolves clicks over the segments to the surrounding
        // titlebar drag area (HTCAPTION) and drags the window instead of
        // clicking. Left, with tabs along the top: the session on screen.
        // With tabs in the sidebar, its headings name the sessions instead.
        let left = (placement == TabPlacement::Top).then(|| {
            div()
                .occlude()
                .flex()
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .pl(px(if cfg!(target_os = "macos") { 78.0 } else { 8.0 }))
                .child(self.render_session_segment(theme, cx))
        });
        let tabs = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .px(px(6.0))
            .when(placement == TabPlacement::Top, |tabs| {
                tabs.child(crate::tiles::tab_bar::tab_list(&self.tiles, placement, cx))
            });

        let mut right = div()
            .occlude()
            .flex()
            .flex_shrink_0()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .pr(px(8.0));

        let session = self.session(cx);
        let time = crate::temporal::snapshot(&session, cx);
        let mode = if time.playing {
            "Playing"
        } else if time.live {
            "Live"
        } else {
            "Paused"
        };
        let config = crate::temporal::config(&session, cx);
        let view_label = if mode == "Live" {
            "Live".to_string()
        } else {
            format!(
                "{mode} {}",
                time.context
                    .view
                    .map(|t| crate::temporal::display::label(t, &session, cx))
                    .unwrap_or_else(|| "Unavailable".into())
            )
        };
        right = right.child(
            Self::titlebar_segment(theme, "global-view-time")
                .child(SharedString::from(view_label))
                .tooltip({
                    let session = session.clone();
                    move |_, cx| {
                        let c = crate::temporal::config(&session, cx);
                        let text = crate::temporal::view_time(&session, cx)
                            .map(|t| crate::temporal::model::timestamp_text(t, &c.timezone))
                            .unwrap_or_else(|| "Unavailable".into());
                        metor_gpui::TooltipText::build(text.into(), cx)
                    }
                })
                .on_mouse_down(gpui::MouseButton::Left, |event, window, cx| {
                    crate::temporal::picker::open(
                        Some(crate::temporal::picker::Target::View),
                        InspectorMode::Anchored(event.position),
                        window,
                        cx,
                    )
                })
                .on_mouse_down(gpui::MouseButton::Right, |event, window, cx| {
                    crate::temporal::picker::open(
                        None,
                        InspectorMode::Anchored(event.position),
                        window,
                        cx,
                    )
                }),
        );
        if mode != "Live" {
            right = right.child(
                Self::titlebar_segment(theme, "time-go-live")
                    .child(metor_gpui::Icon::SkipForward.svg(14.0, theme.text_secondary))
                    .tooltip(|_, cx| metor_gpui::TooltipText::build("Go live".into(), cx))
                    .on_mouse_down(gpui::MouseButton::Left, {
                        let session = session.clone();
                        move |_, _, cx| {
                            let _ = crate::temporal::dispatch(
                                &session,
                                crate::temporal::TimeAction::Live,
                                cx,
                            );
                        }
                    }),
            );
        }
        right = right.child(
            Self::titlebar_segment(theme, "global-time-range")
                .child(SharedString::from(crate::temporal::display::range(
                    config.range,
                    &config,
                    &time.context,
                )))
                .child(metor_gpui::Icon::ChevronDown.svg(10.0, theme.text_secondary))
                .on_mouse_down(gpui::MouseButton::Left, |event, window, cx| {
                    crate::temporal::picker::open(
                        Some(crate::temporal::picker::Target::Range),
                        InspectorMode::Anchored(event.position),
                        window,
                        cx,
                    )
                })
                .on_mouse_down(gpui::MouseButton::Right, |event, window, cx| {
                    crate::temporal::picker::open(
                        None,
                        InspectorMode::Anchored(event.position),
                        window,
                        cx,
                    )
                }),
        );
        let action = if mode == "Paused" {
            crate::temporal::TimeAction::Play { from_start: false }
        } else {
            crate::temporal::TimeAction::Pause
        };
        right = right.child(
            Self::titlebar_segment(theme, "time-transport")
                .child(
                    if mode == "Paused" {
                        metor_gpui::Icon::Play
                    } else {
                        metor_gpui::Icon::Pause
                    }
                    .svg(14.0, theme.text_secondary),
                )
                .tooltip(move |_, cx| {
                    metor_gpui::TooltipText::build(
                        if mode == "Paused" { "Play" } else { "Pause" }.into(),
                        cx,
                    )
                })
                .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
                    if crate::temporal::dispatch(&session, action.clone(), cx).is_err() {
                        crate::temporal::picker::open(
                            None,
                            InspectorMode::Anchored(event.position),
                            window,
                            cx,
                        );
                    }
                }),
        );

        right = right.child(Self::titlebar_separator(theme));
        right = right.child(self.render_alarm_summary(theme, cx));

        if edit_count > 0 {
            let label = SharedString::from(format!("{} pending", edit_count));
            right = right.child(Self::titlebar_separator(theme));
            right = right.child(
                Self::titlebar_segment(theme, "pending-edits")
                    .text_color(theme.text_secondary)
                    .child(label)
                    .on_mouse_down(gpui::MouseButton::Left, {
                        let session = self.session(cx);
                        move |_, _window, cx| {
                            change_pending(&session, cx, |pending| {
                                pending.open_review_requested = true
                            });
                            cx.refresh_windows();
                        }
                    }),
            );
        }

        right = right.child(Self::titlebar_separator(theme));
        right = right.child(lock_button);

        self.window_drag_area(div().id("titlebar"), window, cx)
            .bg(theme.bg_secondary)
            .border_b_1()
            .border_color(theme.border_primary)
            .w_full()
            .flex_shrink_0()
            .h(px(TITLEBAR_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .children(left)
            .child(tabs)
            .child(right)
            .when(
                crate::window_controls::needs_window_controls(window),
                |bar| bar.child(crate::window_controls::window_controls(theme, window)),
            )
            .into_any_element()
    }
}

/// Builder that owns construction of the panel application.
///
/// A consumer supplies a [`DB`], optionally asks the builder to boot the
/// metor-db wire-protocol server, registers custom command-palette providers,
/// and finally calls [`run`](PanelApp::run) to open the window. Custom
/// commands reuse the existing [`InspectionItem`]/[`ItemProvider`] types and
/// reach the tile tree and inspector through the gpui globals installed during
/// startup, so no extra context has to be threaded into their callbacks.
///
/// [`on_init`](PanelApp::on_init) is the general escape hatch: it runs with
/// `&mut App` after every built-in registry is initialized but before the
/// window opens, which is where future custom-tile/widget registration will
/// hook in.
pub struct PanelApp {
    db: Option<Arc<DB>>,
    session: Option<crate::session::SessionStorage>,
    offline: bool,
    workspace: Option<String>,
    startup_open: Option<std::path::PathBuf>,
    prepared_connections: Option<(Entity<crate::connections::ConnectionsStore>, RegistryHandle)>,
    open_handler: Option<crate::session::OpenHandler>,
    server_addr: Option<SocketAddr>,
    targets: Vec<ConnectionTarget>,
    connection_sources: Vec<Box<dyn FnOnce(RegistryHandle)>>,
    auto_connect: Vec<TargetId>,
    address_resolver: Option<AddressResolver>,
    default_options: OptionSpec,
    command_providers: Vec<(Category, ItemProvider)>,
    init_hooks: Vec<Box<dyn FnOnce(&mut App)>>,
    overlays: Vec<std::rc::Rc<dyn Fn(&mut App) -> gpui::AnyView>>,
    views: Vec<(
        crate::views::dashboard::WidgetKind,
        crate::views::dashboard::WidgetSpec,
    )>,
    themes: Vec<metor_gpui::Theme>,
    default_theme: Option<SharedString>,
    splash_logo: Option<crate::connections::logo::SplashLogoBuilder>,
    storage: metor_db::storage::StorageConfig,
    /// A peer [`remote`](PanelApp::remote) named before any storage was
    /// chosen: the session DB is picked by probing it when the app runs.
    deferred_peer: Option<SocketAddr>,
    session_lookback: std::time::Duration,
    /// Opens the app's own windows in place of the panel's (see [`PanelApp::run_with`]).
    host: Option<Host>,
}

/// Opens an app's windows once its session's services are running.
type Host = Box<dyn FnOnce(Session, &mut App)>;

impl PanelApp {
    /// Start from a consumer-owned database.
    pub fn new(db: Arc<DB>) -> Self {
        let mut app = Self::choose_session();
        app.db = Some(db);
        app
    }

    /// Choose temporary or persistent storage before starting DB services.
    pub fn choose_session() -> Self {
        Self {
            db: None,
            session: None,
            offline: false,
            workspace: None,
            startup_open: None,
            prepared_connections: None,
            open_handler: None,
            server_addr: None,
            targets: Vec::new(),
            connection_sources: Vec::new(),
            auto_connect: Vec::new(),
            address_resolver: None,
            default_options: OptionSpec::default(),
            command_providers: Vec::new(),
            init_hooks: Vec::new(),
            overlays: Vec::new(),
            views: Vec::new(),
            themes: Vec::new(),
            default_theme: None,
            splash_logo: None,
            storage: Default::default(),
            deferred_peer: None,
            session_lookback: std::time::Duration::from_micros(
                crate::temporal::DEFAULT_SESSION_LOOKBACK as u64,
            ),
            host: None,
        }
    }

    /// Start a fresh, panel-owned database that is deleted on quit. Saved
    /// snapshots are independent files; caller-owned databases passed to
    /// `new` are never moved or deleted by the panel.
    pub fn temporary() -> Result<Self, metor_db::Error> {
        let (session, db) = crate::session::SessionStorage::create()?;
        let mut app = Self::new(db);
        app.session = Some(session);
        Ok(app)
    }

    /// Record directly into a new `.metor` directory. Existing paths are
    /// rejected; choosing a destination never opens or overwrites old data.
    pub fn record_to(path: impl Into<std::path::PathBuf>) -> Result<Self, metor_db::Error> {
        let (session, db) = crate::session::SessionStorage::record_to(path.into())?;
        let mut app = Self::new(db);
        app.session = Some(session);
        Ok(app)
    }

    pub(crate) fn prepare_connections(
        &mut self,
        discover: bool,
        cx: &mut App,
    ) -> Entity<crate::connections::ConnectionsStore> {
        let (store, registry) = crate::connections::ConnectionsStore::prepare(cx);
        store.update(cx, |store, cx| {
            if let Some(resolver) = self.address_resolver.take() {
                store.set_resolver(resolver);
            }
            store.set_default_options(self.default_options.clone());
            for target in self.targets.drain(..) {
                store.upsert_target(target, cx);
            }
        });
        if discover {
            for source in self.connection_sources.drain(..) {
                source(registry.clone());
            }
        }
        self.prepared_connections = Some((store.clone(), registry));
        store
    }

    pub(crate) fn start_connected(
        mut self,
        storage: crate::session::SessionStorage,
        db: Arc<DB>,
        target: ConnectionTarget,
        cx: &mut App,
    ) -> Task<()> {
        if self.workspace.is_none() {
            self.workspace = crate::connections::persist::load_layout(&target.id);
        }
        // The explicit choice on the startup screen takes precedence over
        // builder defaults; it must be the first producer for this recording.
        self.auto_connect = vec![target.id.clone()];
        self.targets.push(target);
        self.start_session(storage, db, cx)
    }

    pub(crate) fn start_session(
        mut self,
        storage: crate::session::SessionStorage,
        db: Arc<DB>,
        cx: &mut App,
    ) -> Task<()> {
        self.db = Some(db);
        self.session = Some(storage);
        self.start(cx)
    }

    /// Open a recording in a temporary offline working copy at startup.
    pub fn open_recording(path: impl Into<std::path::PathBuf>) -> Self {
        let mut app = Self::choose_session();
        app.startup_open = Some(path.into());
        app
    }

    /// Override the default new-process Open behavior for embedding programs.
    pub fn open_handler(
        mut self,
        handler: impl Fn(std::path::PathBuf) -> std::io::Result<()> + 'static,
    ) -> Self {
        self.open_handler = Some(std::rc::Rc::new(handler));
        self
    }

    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub(crate) fn start_imported(
        mut self,
        storage: crate::session::SessionStorage,
        db: Arc<DB>,
        workspace: Option<String>,
        cx: &mut App,
    ) -> Task<()> {
        self.offline = true;
        self.workspace = self.workspace.take().or(workspace);
        self.start_session(storage, db, cx)
    }

    /// Load a layout document (a tile layout or a workspace) into the first
    /// window at startup, in place of any layout saved for the connection.
    pub fn layout(mut self, json: impl Into<String>) -> Self {
        self.workspace = Some(json.into());
        self
    }

    /// Pre-register a connectable target in the picker.
    pub fn connection(mut self, target: ConnectionTarget) -> Self {
        self.targets.push(target);
        self
    }

    /// Hand a [`RegistryHandle`] to a discovery source at startup. The
    /// source owns its own threads (an mDNS scan, a cloud poll) and upserts
    /// targets as it finds them; they appear in the picker reactively.
    pub fn connection_source(mut self, source: impl FnOnce(RegistryHandle) + 'static) -> Self {
        self.connection_sources.push(Box::new(source));
        self
    }

    /// Connect to a registered target immediately at startup, skipping the
    /// picker. The id must match a target registered via
    /// [`connection`](PanelApp::connection).
    pub fn auto_connect(mut self, id: impl Into<SharedString>) -> Self {
        self.auto_connect.push(TargetId(id.into()));
        self
    }

    /// Declare the knobs shown for every target that doesn't declare its
    /// own. This is the only way a discovered or address-resolved target
    /// gets a configuration surface — a wrapper never constructs those, so
    /// it can't hang a spec off them with
    /// [`ConnectionTarget::with_options`].
    pub fn default_connection_options(
        mut self,
        options: impl IntoIterator<Item = ConnectionOption>,
    ) -> Self {
        self.default_options = options.into_iter().collect();
        self
    }

    /// Replace how the dialog's "Connect to address…" input is interpreted.
    /// The default parses `host:port` into the built-in TCP mirror; a
    /// wrapper speaking its own protocol supplies a placeholder and a parse
    /// function producing any [`ConnectionTarget`]. The same resolver
    /// revives address-carrying recents across restarts.
    pub fn address_resolver(
        mut self,
        placeholder: impl Into<SharedString>,
        resolve: impl Fn(&str) -> Result<ConnectionTarget, SharedString> + Send + Sync + 'static,
    ) -> Self {
        self.address_resolver = Some(AddressResolver {
            placeholder: placeholder.into(),
            resolve: Arc::new(resolve),
        });
        self
    }

    /// Mount a consumer-built view over the window root. `build` runs once per
    /// window (with `&mut App`, after the built-in registries exist) and
    /// returns any [`Render`] entity as an [`AnyView`](gpui::AnyView); it is
    /// drawn above the tile tree and inspector every frame. The consumer owns
    /// the view's state and updates — a modal that renders nothing until
    /// shown, say. Call more than once to stack overlays in insertion order.
    pub fn overlay<V, F>(mut self, build: F) -> Self
    where
        V: Render,
        F: Fn(&mut App) -> Entity<V> + 'static,
    {
        self.overlays
            .push(std::rc::Rc::new(move |cx| build(cx).into()));
        self
    }

    /// Register a downstream view kind before the application starts.
    /// Dashboard construction, inspection identity, labeling, and live
    /// persistence are all supplied by the single [`WidgetSpec`].
    pub fn view(
        mut self,
        kind: crate::views::dashboard::WidgetKind,
        spec: crate::views::dashboard::WidgetSpec,
    ) -> Self {
        self.views.push((kind, spec));
        self
    }

    /// Add a palette to the theme picker after the built-ins. A theme named
    /// like one already registered — built-in or consumer — replaces it in
    /// place. See [`Theme`](metor_gpui::Theme) for the intended way to
    /// build one.
    pub fn theme(mut self, theme: metor_gpui::Theme) -> Self {
        self.themes.push(theme);
        self
    }

    /// Start in the theme registered under `name` instead of "Dark". An
    /// unknown name logs a warning and falls back to "Dark".
    pub fn default_theme(mut self, name: impl Into<SharedString>) -> Self {
        self.default_theme = Some(name.into());
        self
    }

    /// How much disk the session may use: what it evicts while running, and
    /// where and how much the per-peer caches keep between sessions. A
    /// session that mirrors exactly one long-running metor-db keeps its DB
    /// in that peer's cache and reopens it next time (see
    /// [`remote`](PanelApp::remote)); point `cache_dir` at nothing usable
    /// and every session is temporary instead.
    pub fn storage(mut self, storage: metor_db::storage::StorageConfig) -> Self {
        self.storage = storage;
        self
    }

    /// What a temporary or cached session does with mirrored history nobody
    /// is reading: by default, keep the working set and evict the rest a few
    /// seconds after views stop reading it, since the peer can serve it
    /// again (see [`crate::eviction`]). A recording, or a database passed
    /// to [`new`](PanelApp::new), never evicts. Shorthand for the
    /// `eviction` of [`storage`](PanelApp::storage).
    pub fn eviction(mut self, eviction: crate::eviction::Eviction) -> Self {
        self.storage.eviction = eviction;
        self
    }

    pub(crate) fn storage_config(&self) -> &metor_db::storage::StorageConfig {
        &self.storage
    }

    /// How much recent data the default time range shows at least. It
    /// covers everything since the session started, reaching back at least
    /// this far before the newest sample, so a session that just connected
    /// (or a recording with no live data) opens on its latest stretch
    /// rather than an empty range. One hour by default.
    pub fn session_lookback(mut self, lookback: std::time::Duration) -> Self {
        self.session_lookback = lookback;
        self
    }

    /// Show `logo` on the startup screen in place of the metor logo. It is
    /// built again every frame, like any element, and fills the top of the
    /// screen's sidebar.
    pub fn splash_logo<E, F>(mut self, logo: F) -> Self
    where
        E: IntoElement,
        F: Fn(&mut Window, &mut App) -> E + 'static,
    {
        self.splash_logo = Some(std::rc::Rc::new(move |window, cx| {
            logo(window, cx).into_any_element()
        }));
        self
    }

    /// Boot the metor-db wire-protocol server on `addr` in a background task
    /// before opening the window. Omit to leave serving to the consumer.
    pub fn serve(mut self, addr: SocketAddr) -> Self {
        self.server_addr = Some(addr);
        self
    }

    /// Mirror a long-running remote metor-db at `addr`: live telemetry
    /// streams into the local DB, and plots hydrate remote-only history on
    /// demand (gaps render as translucent bands until their nodes land).
    ///
    /// Sugar over [`connection`](PanelApp::connection) +
    /// [`auto_connect`](PanelApp::auto_connect) with the built-in TCP target.
    ///
    /// On an app that hasn't chosen its storage
    /// ([`choose_session`](PanelApp::choose_session)), this also chooses it:
    /// at startup the panel asks `addr` who it is and mirrors into that
    /// peer's cache, reopening what earlier sessions held, or into a
    /// temporary DB when the peer can't be cached (see
    /// [`storage`](PanelApp::storage)). The startup screen is skipped. With
    /// storage already chosen ([`temporary`](PanelApp::temporary),
    /// [`record_to`](PanelApp::record_to), [`new`](PanelApp::new)) it mirrors
    /// into that.
    pub fn remote(mut self, addr: SocketAddr) -> Self {
        if self.db.is_none() && self.startup_open.is_none() {
            self.deferred_peer = Some(addr);
        }
        let target = ConnectionTarget::tcp("Remote", addr);
        let id = target.id.0.clone();
        self.connection(target).auto_connect(id)
    }

    /// Has the targets added so far stream a metor-db's messages from
    /// `source`. An app that may stall for long, as a page on a laptop that
    /// sleeps, takes [`MsgSource::Storage`](metor_proto_wkt::MsgSource::Storage) so the db refuses nobody's
    /// messages on its account.
    pub fn msg_source(mut self, source: metor_proto_wkt::MsgSource) -> Self {
        for target in &mut self.targets {
            target.msg_source = source;
        }
        self
    }

    /// Register a custom palette category with a pull-based provider. The
    /// provider is evaluated on every palette open, so it always reflects the
    /// current world state.
    pub fn command_provider(mut self, category: Category, provider: ItemProvider) -> Self {
        self.command_providers.push((category, provider));
        self
    }

    /// Register a single static command under `Category::Custom(category)`.
    /// Convenience wrapper over [`command_provider`](PanelApp::command_provider)
    /// for the common "one named command" case.
    pub fn command(
        self,
        category: impl Into<SharedString>,
        label: impl Into<SharedString>,
        callback: Arc<dyn Fn(&mut Window, &mut App)>,
    ) -> Self {
        let label = label.into();
        let provider: ItemProvider = Arc::new(move |_cx| {
            vec![InspectionItem::Command {
                label: label.clone(),
                callback: callback.clone(),
            }]
        });
        self.command_provider(Category::Custom(category.into()), provider)
    }

    /// Run arbitrary setup with `&mut App` after all built-in registries are
    /// initialized but before the window opens. Hooks run in insertion order.
    pub fn on_init(mut self, hook: impl FnOnce(&mut App) + 'static) -> Self {
        self.init_hooks.push(Box::new(hook));
        self
    }

    /// Boot the session's services for an app with windows of its own, and block until it
    /// quits.
    ///
    /// `open` gets the running session in place of the first panel window. The connections,
    /// themes and widget, inspector and command registries are all there, so
    /// [`WidgetRegistry`](crate::views::dashboard::WidgetRegistry) builds any panel view. The
    /// tiles, menus and key bindings of panel windows are left out.
    ///
    /// Views ask for an inspector through
    /// [`OpenInspectorGlobal`](crate::inspector::OpenInspectorGlobal), which `open` sets if its
    /// windows show one. Storage has to be chosen already, by [`remote`](PanelApp::remote),
    /// [`temporary`](PanelApp::temporary) or the like: the startup screen opens panel windows.
    pub fn run_with(mut self, open: impl FnOnce(Session, &mut App) + 'static) {
        assert!(
            self.db.is_some() || self.deferred_peer.is_some(),
            "run_with needs storage chosen before it starts"
        );
        self.host = Some(Box::new(open));
        self.run();
    }

    /// Boot the gpui application and block until it quits.
    ///
    /// Registers the theme, fonts, icons, edit queue, palette providers,
    /// inspector registry, and widget registry, drains any consumer-supplied
    /// command providers and init hooks, then opens the first window. The
    /// app outlives its last window: closing them all leaves the process in
    /// the dock, and a reopen (dock click) spawns a fresh window.
    pub fn run(mut self) {
        crate::session::sweep_stale();
        let app = gpui_platform::application().with_assets(metor_gpui::IconAssets);
        app.on_reopen(|cx| {
            if crate::workspace::panel_windows(cx).is_empty()
                && let Some((session, offline)) = cx
                    .try_global::<RunningDatabase>()
                    .map(|state| (state.0.clone(), state.1))
            {
                crate::workspace::open_panel_window(session, None, None, !offline, cx).detach();
            }
        });
        app.run(move |cx| {
            #[cfg(target_family = "wasm")]
            crate::gpu_context::GpuContext::init(cx);
            let themes = std::mem::take(&mut self.themes);
            initialize_appearance(themes, self.default_theme.as_deref(), cx);
            if self.db.is_some() {
                self.start(cx).detach();
            } else if let Some(addr) = self.deferred_peer.take() {
                let selected =
                    crate::session::select_for_peer(addr, self.storage.clone(), Default::default());
                cx.spawn(async move |cx| {
                    let selected = selected.await;
                    cx.update(|cx| match selected {
                        Ok((storage, db)) => self.start_session(storage, db, cx).detach(),
                        // No session exists yet, so there is nothing to shut down.
                        Err(error) => {
                            eprintln!("Could not create the session database: {error}");
                            std::process::exit(1);
                        }
                    });
                })
                .detach();
            } else {
                // The startup screen is a window like any other, so overlays
                // have to be installed before it opens: a consumer's overlay
                // may be the only UI a blocking discovery source (an auth
                // prompt, say) has to draw into while the screen is up.
                install_overlay_builders(&self.overlays, cx);
                if let Some(logo) = self.splash_logo.clone() {
                    cx.set_global(crate::connections::logo::SplashLogo(logo));
                }
                let path = self.startup_open.take();
                crate::session::startup::open(self, path, cx);
            }
        });
    }

    /// Start the session's services and open its first window. The task ends once the window
    /// is open.
    fn start(self, cx: &mut App) -> Task<()> {
        let PanelApp {
            db,
            session: storage_session,
            offline,
            workspace,
            startup_open: _,
            prepared_connections,
            open_handler,
            server_addr,
            targets,
            connection_sources,
            auto_connect,
            address_resolver,
            default_options,
            command_providers,
            init_hooks,
            overlays,
            views,
            themes: _,
            default_theme: _,
            splash_logo: _,
            storage,
            deferred_peer: _,
            session_lookback,
            host,
        } = self;

        let db = db.expect("session selected before DB services start");
        cx.set_global(SessionDefaults {
            storage: storage.clone(),
            lookback: session_lookback,
        });
        let session = Session::new(db.clone(), cx);
        session.install(cx);
        // What a dock click reopens a panel window on, which another app doesn't have.
        if host.is_none() {
            cx.set_global(RunningDatabase(session.clone(), offline));
        }
        let tasks = crate::background_tasks::BackgroundTasks::default();
        // A page can't listen, so the browser build serves no one.
        #[cfg(target_family = "wasm")]
        let _ = server_addr;
        #[cfg(not(target_family = "wasm"))]
        if let Some(addr) = server_addr.filter(|_| !offline) {
            let server_db = db.clone();
            tasks.spawn(stellarator::util::CancelToken::new(), move || async move {
                let server = Server {
                    listener: TcpListener::bind(addr).unwrap(),
                    db: server_db,
                };
                if let Err(err) = server.run().await {
                    tracing::error!(%err, "panel server failed");
                }
            });
        }

        cx.set_global(tasks.clone());
        let leader = cx.global::<crate::config::PanelConfig>().leader.clone();
        session
            .temporal()
            .update(cx, |c, cx| c.set_session_lookback(session_lookback, cx));
        ItemRegistry::init(cx);
        let evicts = storage_session.as_ref().is_some_and(|s| s.is_cache());
        crate::session::init(
            &session,
            storage_session,
            open_handler,
            storage.peer_cache(),
            cx,
        );
        // The browser has no page cache to keep cold history on disk.
        #[cfg(target_family = "wasm")]
        crate::web_storage::spawn(&session);
        crate::temporal::picker::register(cx);
        crate::inspector::registry::InspectorRegistry::init(cx);
        crate::views::dashboard::WidgetRegistry::init(cx);
        crate::views::map::tiles::TileStore::init(cx);
        crate::views::Timeline::register(cx);
        crate::commands::CommandCatalog::register_provider(cx);
        register_pane_item_deserializers(cx);
        for (kind, spec) in views {
            cx.global_mut::<crate::views::dashboard::WidgetRegistry>()
                .register(kind, spec);
        }
        let registered_tiles = cx
            .global::<crate::views::dashboard::WidgetRegistry>()
            .tile_specs();
        for spec in registered_tiles {
            cx.global_mut::<crate::tiles::ItemRegistry>()
                .register_view(spec);
        }
        // Layouts written before the annunciator rename still name it
        // `traffic_light_grid`, and Component Text panes were folded into
        // the monitor; both rehydrate as their successor and re-save under
        // the new key.
        let items = cx.global_mut::<crate::tiles::ItemRegistry>();
        items.alias("traffic_light_grid", "annunciator");
        items.alias("component_text", "monitor");
        // The outline replaced both tables; layouts saved with either key
        // open as an outline, keeping the data table's filter.
        items.alias("component_table", "component_outline");
        items.alias("data_table", "component_outline");

        // Connections: seed builder-registered targets, hand the
        // registry to discovery sources, then fire auto-connects.
        // LoD spawning is a session concern — it starts with the first
        // local-authority connection rather than at boot.
        if !offline {
            let registry = if let Some((store, registry)) = prepared_connections {
                crate::connections::ConnectionsStore::activate(store, cx);
                registry
            } else {
                crate::connections::ConnectionsStore::init(cx)
            };
            if let Some(store) = crate::connections::try_global(cx) {
                store.update(cx, |store, cx| {
                    if let Some(resolver) = address_resolver {
                        store.set_resolver(resolver);
                    }
                    store.set_default_options(default_options);
                    for target in targets {
                        store.upsert_target(target, cx);
                    }
                    for id in auto_connect {
                        let Some(target) =
                            store.state().targets().iter().find(|t| t.id == id).cloned()
                        else {
                            tracing::warn!(%id, "auto-connect target not registered");
                            continue;
                        };
                        store.connect(target, &session, cx);
                    }
                });
            }
            for source in connection_sources {
                source(registry.clone());
            }
            register_connection_commands(cx);
            register_inspector_command(cx);
            if evicts {
                crate::eviction::spawn(&session, storage.eviction, cx);
            }
        }

        // Inspector requests route to the window they were made in:
        // the callback resolves the root of whatever `Window` the
        // caller passed, so one installation serves every window.
        cx.set_global(OpenInspectorGlobal(Arc::new(|request, window, cx| {
            let Some(root) = window.root::<AppRoot>().flatten() else {
                return;
            };
            root.update(cx, |this, cx| {
                this.pending_inspector_open = Some(request);
                cx.notify();
            });
        })));
        crate::inspector::palette::register_builtin_providers(cx);

        // Consumer extensions: register custom palette providers, run
        // init hooks, then build overlays. All happen after the built-in
        // registries exist so they can call into any of them; overlays
        // run last so they can rely on anything a hook installed.
        for (category, provider) in command_providers {
            ItemRegistry::register(cx, category, provider);
        }
        for hook in init_hooks {
            hook(cx);
        }
        install_overlay_builders(&overlays, cx);

        if let Some(open) = host {
            register_shutdown(tasks, cx);
            open(session, cx);
            return Task::ready(());
        }

        // `secondary-` resolves to cmd on macOS and ctrl elsewhere
        // (`cmd-` would be the Win/Super key off-macOS).
        cx.set_menus(vec![
            gpui::Menu::new("Metor").items([gpui::MenuItem::action(
                "Quit Metor",
                crate::session::QuitPanel,
            )]),
            gpui::Menu::new("File").items([
                gpui::MenuItem::action("Open recording…", crate::session::OpenRecording),
                gpui::MenuItem::action("Save snapshot", crate::session::SaveSnapshot),
                gpui::MenuItem::action("Save snapshot as…", crate::session::SaveSnapshotAs),
                gpui::MenuItem::separator(),
                gpui::MenuItem::action("New tab", NewTab),
                gpui::MenuItem::action("Close panel", ClosePane),
            ]),
        ]);
        cx.bind_keys([
            key_binding("secondary-s", crate::session::SaveSnapshot, None, cx),
            key_binding(
                "secondary-shift-s",
                crate::session::SaveSnapshotAs,
                None,
                cx,
            ),
            key_binding("secondary-o", crate::session::OpenRecording, None, cx),
            key_binding("secondary-q", crate::session::QuitPanel, None, cx),
            key_binding("secondary-p", OpenPalette, None, cx),
            // The leader opens the transient chord menu, and it is a
            // bare key — `space` by default — so anything typing into
            // it must say so. `TextInput` is that: every host owning
            // an editable field declares it beside its own name, and
            // one negation covers all of them, including ones that do
            // not exist yet. Naming the panes individually is what let
            // the program pane swallow its own spacebar.
            key_binding(&leader, OpenLeader, Some(NOT_TYPING), cx),
            key_binding("ctrl-tab", CycleTabForward, None, cx),
            key_binding("shift-ctrl-tab", CycleTabBackward, None, cx),
            key_binding("secondary-w", ClosePane, None, cx),
            key_binding("secondary-t", NewTab, None, cx),
            key_binding("escape", crate::tiles::ExitZoom, Some(EXIT_ZOOM), cx),
            key_binding("secondary-l", ToggleCmdLock, None, cx),
            key_binding("secondary-i", ShowInspector, None, cx),
            key_binding(
                "backspace",
                crate::views::dashboard::DeleteSelected,
                Some("Dashboard"),
                cx,
            ),
            key_binding(
                "delete",
                crate::views::dashboard::DeleteSelected,
                Some("Dashboard"),
                cx,
            ),
            key_binding("secondary-shift-e", OpenReviewEdits, None, cx),
            // Scoped to a focused browser: the bar is per pane, and
            // nothing else claims the find chord yet.
            key_binding(
                "secondary-f",
                crate::views::column_browser::ToggleFilterBar,
                Some("ColumnBrowser"),
                cx,
            ),
            key_binding(
                "secondary-f",
                crate::views::column_browser::ToggleFilterBar,
                Some("ComponentOutline"),
                cx,
            ),
        ]);

        // A non-last close: re-snapshot the survivors right away, so
        // a quit inside the next autosave interval can't resurrect
        // the closed window. After the last close this is a no-op,
        // leaving the should-close snapshot that included it.
        cx.on_window_closed(|cx, _| {
            if !crate::workspace::panel_windows(cx).is_empty() {
                crate::connections::flush_layout_now(cx);
            }
        })
        .detach();

        register_shutdown(tasks, cx);

        let window = crate::workspace::open_panel_window(session.clone(), None, None, !offline, cx);
        cx.spawn(async move |cx| {
            if let (Some(window), Some(workspace)) = (window.await, workspace) {
                let _ = window.update(cx, |_, _, cx| {
                    crate::workspace::restore_workspace(&workspace, session, None, cx);
                });
            }
        })
    }
}

/// A key binding whose keys may come from the user's config and may name the platform's
/// `secondary-` modifier, which [`gpui::KeyBinding::new`] rejects. Panics if they don't parse.
pub(crate) fn key_binding(
    keys: &str,
    action: impl gpui::Action,
    context: Option<&str>,
    cx: &App,
) -> gpui::KeyBinding {
    let context = context.map(|context| {
        gpui::KeyBindingContextPredicate::parse(context)
            .expect("key context parses")
            .into()
    });
    gpui::KeyBinding::load(keys, Box::new(action), context, false, None, cx)
        .expect("key binding parses")
}

struct RunningDatabase(Session, bool);
impl gpui::Global for RunningDatabase {}

/// What a session opened after startup is built with: the app's storage
/// rules and default time-range lookback.
struct SessionDefaults {
    storage: metor_db::storage::StorageConfig,
    lookback: std::time::Duration,
}
impl gpui::Global for SessionDefaults {}

pub(crate) fn session_storage_config(cx: &App) -> metor_db::storage::StorageConfig {
    cx.try_global::<SessionDefaults>()
        .map(|defaults| defaults.storage.clone())
        .unwrap_or_default()
}

/// Start a session from inside the app on the storage its picker chose,
/// connect it to `target`, and show it in `tiles`' window: the target's
/// saved layout when it has one (its first window here), else a new tab.
pub(crate) fn open_session(
    storage: crate::session::SessionStorage,
    db: Arc<DB>,
    target: ConnectionTarget,
    tiles: &Entity<TileGroup>,
    cx: &mut App,
) -> Session {
    let (config, lookback) = cx
        .try_global::<SessionDefaults>()
        .map(|d| (d.storage.clone(), d.lookback))
        .unwrap_or_default();
    let evicts = storage.is_cache();
    let session = Session::new(db, cx);
    session.install(cx);
    session
        .temporal()
        .update(cx, |c, cx| c.set_session_lookback(lookback, cx));
    crate::session::init(&session, Some(storage), None, None, cx);
    if evicts {
        crate::eviction::spawn(&session, config.eviction, cx);
    }
    let id = target.id.clone();
    if let Some(store) = crate::connections::try_global(cx) {
        store.update(cx, |store, cx| store.connect(target, &session, cx));
    }
    if let Some(layout) = crate::connections::persist::load_layout(&id) {
        crate::workspace::restore_workspace(&layout, session.clone(), Some(tiles), cx);
    }
    tiles.update(cx, |tiles, cx| tiles.show_session(&session, cx));
    session
}

fn initialize_appearance(
    themes: Vec<metor_gpui::Theme>,
    default_theme: Option<&str>,
    cx: &mut App,
) {
    metor_gpui::register_fonts(cx);
    crate::config::install(crate::config::load(), cx);
    metor_gpui::install_themes(cx, themes, default_theme);
    set_dock_icon();
}

pub(crate) fn register_shutdown(tasks: crate::background_tasks::BackgroundTasks, cx: &mut App) {
    cx.on_app_quit(move |cx| {
        let sessions = crate::Session::all(cx);
        for session in &sessions {
            crate::session::finish_export(session, cx);
        }
        crate::connections::flush_layout_now(cx);
        crate::session::save_workspace(None, cx);
        let backfills: Vec<_> = sessions
            .iter()
            .filter_map(|session| session.backfill().cloned())
            .collect();
        for backfill in &backfills {
            backfill.stop();
        }
        let workers = tasks.shutdown().map_err(std::io::Error::other);
        let backfill = backfills.iter().try_for_each(|b| b.join());
        // Every session's storage closes on the same shutdown: a failure
        // keeps each one's files for recovery.
        let shutdown = workers.and(backfill).map_err(|err| err.to_string());
        if let Err(err) = &shutdown {
            tracing::error!(%err, "panel background shutdown failed");
        }
        for session in &sessions {
            let Some(storage) = crate::session::take(session, cx) else {
                continue;
            };
            let shutdown = shutdown.clone().map_err(std::io::Error::other);
            if let Err(err) = storage.finish(session.db(), shutdown) {
                tracing::error!(%err, "session database finalization failed");
            }
        }
        async {}
    })
    .detach();
}

/// Palette entries for the connection system: "Connect…" opens the picker,
/// each active connection contributes a "Disconnect <name>" command, and
/// every configurable target contributes a sub-menu of its knobs — the same
/// rows the dialog embeds, reached without the dialog. Pull-based like every
/// provider, so both lists always match the live registry.
fn register_inspector_command(cx: &mut App) {
    ItemRegistry::register(
        cx,
        Category::Command,
        Arc::new(|_| {
            vec![InspectionItem::Command {
                label: SharedString::new_static("Show Inspector"),
                callback: Arc::new(|window, cx| {
                    window.dispatch_action(Box::new(ShowInspector), cx);
                }),
            }]
        }),
    );
}

fn register_connection_commands(cx: &mut App) {
    ItemRegistry::register(
        cx,
        Category::Command,
        Arc::new(|cx| {
            let mut items = vec![InspectionItem::Command {
                label: SharedString::new_static("Connect\u{2026}"),
                callback: Arc::new(|window, cx| {
                    window.dispatch_action(Box::new(OpenConnections), cx);
                }),
            }];
            let Some(store) = crate::connections::try_global(cx) else {
                return items;
            };
            if let Some(session) = crate::inspector::palette::palette_session(cx) {
                for conn in session.connections().read(cx).active() {
                    let id = conn.target.id.clone();
                    let (store, session) = (store.clone(), session.clone());
                    items.push(InspectionItem::Command {
                        label: SharedString::from(format!("Disconnect {}", conn.target.name)),
                        callback: Arc::new(move |_window, cx| {
                            store.update(cx, |store, cx| store.disconnect(&id, &session, cx));
                        }),
                    });
                }
            }
            // Every configurable target would otherwise add its own top-level
            // "{name} · options" row, swamping the palette when discovery
            // registers one target per deployment. Nest them under a single
            // submenu whose children are rebuilt on entry, so the target list
            // stays live without flooding the root page.
            let has_configurable = store
                .read(cx)
                .state()
                .targets()
                .iter()
                .any(|t| !store.read(cx).state().spec_for(t).is_empty());
            if has_configurable {
                let store = store.clone();
                items.push(InspectionItem::SubMenu {
                    label: SharedString::new_static("Connection options\u{2026}"),
                    summary: SharedString::new_static(""),
                    build: Arc::new(move |cx| {
                        store
                            .read(cx)
                            .state()
                            .targets()
                            .iter()
                            .filter(|t| !store.read(cx).state().spec_for(t).is_empty())
                            .cloned()
                            .map(|target| {
                                let store = store.clone();
                                Box::new(crate::inspector::rows::NavRow::new(
                                    target.name.clone(),
                                    target.detail.clone(),
                                    Box::new(move |cx| {
                                        crate::connections::options::option_rows(
                                            store.clone(),
                                            target.clone(),
                                            cx,
                                        )
                                    }),
                                )) as Box<dyn InspectorRow>
                            })
                            .collect()
                    }),
                });
            }
            items
        }),
    );
}

/// The key context every host owning an editable field declares beside its own
/// name, and the reason bare-key shortcuts can exist at all.
///
/// A predicate naming panes individually is wrong the moment someone adds a
/// pane — which is exactly how the program pane came to swallow its own
/// spacebar — so the rule is stated once, here, and every field opts in.
pub const TEXT_INPUT: &str = "TextInput";

/// Context predicate for a bare key that must not fire while something is
/// being typed into. `Transient` is the chord menu itself, which must not
/// re-trigger its own leader.
pub const NOT_TYPING: &str = "!TextInput && !Transient";

/// Context predicate for the bare escape that un-zooms a pane: [`NOT_TYPING`]
/// narrowed to while a zoom is up. Bindings dispatch ahead of key-down
/// listeners, so outside a zoom escape is untouched, and inside one a field
/// keeps it only by declaring [`TEXT_INPUT`].
pub const EXIT_ZOOM: &str = "PaneZoomed && !TextInput && !Transient";

/// Populate the pane-item registry with the one pane that isn't a registered
/// view: Dashboard is itself a host, so it keeps a dedicated deserializer.
/// Every other built-in pane is adapted from its widget spec afterwards. The
/// populated registry is a gpui `Global` so palette callbacks can fetch it
/// without threading.
fn register_pane_item_deserializers(cx: &mut App) {
    let mut reg = crate::tiles::ItemRegistry::default();
    reg.register::<DashboardPanel>(move |state, session, cx| {
        Some(deserialize_dashboard(session.clone(), state, cx))
    });
    cx.set_global(reg);
}

#[cfg(target_os = "macos")]
#[allow(deprecated, unexpected_cfgs)]
fn set_dock_icon() {
    use cocoa::appkit::NSImage;
    use cocoa::base::{id, nil};
    use cocoa::foundation::NSData;
    use objc::msg_send;
    use objc::sel;
    use objc::sel_impl;

    let icon_bytes = include_bytes!("../assets/app-icon.png");
    unsafe {
        let data = NSData::dataWithBytes_length_(
            nil,
            icon_bytes.as_ptr() as *const std::ffi::c_void,
            icon_bytes.len() as u64,
        );
        let image: id = msg_send![NSImage::alloc(nil), initWithData: data];
        if image != nil {
            let cls = objc::runtime::Class::get("NSApplication").unwrap();
            let app: id = msg_send![cls, sharedApplication];
            let _: () = msg_send![app, setApplicationIconImage: image];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn set_dock_icon() {}

/// The size of the window a pane or tab tears out into: a pane keeps its
/// own size (with room for a titlebar), a tab takes its window's.
fn torn_size(source: &DragSource, window: &Window, cx: &App) -> gpui::Size<Pixels> {
    match source {
        DragSource::Pane(pane) => {
            let outer = pane.read(cx).current_outer_size();
            size(
                px(outer.width.max(400.0)),
                px(outer.height.max(300.0) + TITLEBAR_HEIGHT),
            )
        }
        DragSource::Tab(..) => window.bounds().size,
    }
}

/// Whether `position` (window coordinates) lies within the window's content.
/// Moving a window's only content out (torn into a window of its own, or
/// dropped on another) reads as moving the window: close the emptied
/// `source` unless the picker is holding it open. Deferred, so it can run
/// mid-dispatch.
pub(crate) fn close_if_emptied(source: gpui::AnyWindowHandle, cx: &mut App) {
    // The browser's one window never closes.
    if cfg!(target_family = "wasm") {
        return;
    }
    let Some(source) = crate::workspace::as_panel_window(source, cx) else {
        return;
    };
    cx.defer(move |cx| {
        let _ = source.update(cx, |root, window, cx| {
            let picker_up = root
                .connection_picker
                .as_ref()
                .is_some_and(|p| !p.read(cx).dismissed);
            if !root.tiles.read(cx).has_items(cx) && !picker_up {
                window.remove_window();
            }
        });
    });
}

fn in_viewport(position: Point<Pixels>, window: &Window) -> bool {
    let viewport = window.viewport_size();
    position.x >= px(0.)
        && position.y >= px(0.)
        && position.x <= viewport.width
        && position.y <= viewport.height
}

#[cfg(test)]
mod keybinding_tests {
    use super::{EXIT_ZOOM, NOT_TYPING, TEXT_INPUT};
    use gpui::{KeyBindingContextPredicate, KeyContext};

    /// The focus path, root first — the order gpui evaluates a predicate over.
    fn path(contexts: &[&str]) -> Vec<KeyContext> {
        contexts
            .iter()
            .map(|c| KeyContext::try_from(*c).expect("a context parses"))
            .collect()
    }

    fn fires(predicate: &str, contexts: &[&str]) -> bool {
        KeyBindingContextPredicate::parse(predicate)
            .expect("a predicate parses")
            .depth_of(&path(contexts))
            .is_some()
    }

    /// A host declares its own name *and* `TextInput` from one string, which
    /// is what lets one negation cover every editable field.
    #[test]
    fn a_host_can_declare_its_name_and_text_input_together() {
        let context = KeyContext::try_from("Inspector TextInput").unwrap();
        assert!(context.contains("Inspector"));
        assert!(context.contains(TEXT_INPUT));
    }

    /// The bug: the leader is a bare `space` by default, so it must not fire
    /// anywhere a character is being typed — including panes that did not
    /// exist when the predicate was written.
    #[test]
    fn the_leader_never_fires_while_something_is_being_typed_into() {
        assert!(fires(NOT_TYPING, &["AppRoot"]));
        assert!(fires(NOT_TYPING, &["AppRoot", "Dashboard"]));

        for typing in [
            &["AppRoot", "Dashboard TextInput"][..],
            &["AppRoot", "Inspector TextInput"][..],
            &["AppRoot", "ConnectionPicker TextInput"][..],
            // A field nested under a pane that is not itself a text host: the
            // negation looks at the whole path, not just the leaf.
            &["AppRoot", "ComponentOutline", "FilterBar TextInput"][..],
        ] {
            assert!(
                !fires(NOT_TYPING, typing),
                "the leader stole a keystroke from {typing:?}"
            );
        }

        // The chord menu must not re-trigger its own leader.
        assert!(!fires(NOT_TYPING, &["AppRoot", "Transient"]));
    }

    #[test]
    fn escape_un_zooms_only_while_zoomed_and_never_mid_typing() {
        assert!(fires(EXIT_ZOOM, &["AppRoot PaneZoomed"]));
        assert!(fires(EXIT_ZOOM, &["AppRoot PaneZoomed", "Dashboard"]));
        assert!(!fires(EXIT_ZOOM, &["AppRoot"]));
        assert!(!fires(
            EXIT_ZOOM,
            &["AppRoot PaneZoomed", "Inspector TextInput"]
        ));
        assert!(!fires(EXIT_ZOOM, &["AppRoot PaneZoomed", "Transient"]));
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use crate::tiles::{Pane, PaneItem, PaneItemHandle, SplitDirection};
    use gpui::{MouseButton, TestAppContext, VisualTestContext, point};

    struct Item(&'static str);

    impl Render for Item {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    impl PaneItem for Item {
        type Config = ();
        fn tab_title(&self, _: &App) -> SharedString {
            self.0.into()
        }
        fn serialization_key() -> &'static str {
            "window-test-item"
        }
        fn to_config(&self, _: &App) {}
    }

    fn item(title: &'static str, cx: &mut App) -> Box<dyn PaneItemHandle> {
        Box::new(cx.new(|_| Item(title)))
    }

    /// A real panel window holding `tabs` tabs, the first split in two.
    fn open(
        tabs: usize,
        cx: &mut TestAppContext,
    ) -> (Entity<TileGroup>, gpui::WindowHandle<AppRoot>) {
        open_at(tabs, None, cx)
    }

    /// [`open`], at `bounds` on screen.
    /// Every window shares the test app's session, so tabs move freely
    /// between them.
    fn open_at(
        tabs: usize,
        bounds: Option<Bounds<Pixels>>,
        cx: &mut TestAppContext,
    ) -> (Entity<TileGroup>, gpui::WindowHandle<AppRoot>) {
        let (tiles, opened) = cx.update(|cx| {
            cx.set_global(crate::config::PanelConfig::default());
            cx.set_global(metor_gpui::UiSettings {
                font_family: "monospace".into(),
                ..Default::default()
            });
            cx.set_global(metor_gpui::ActiveTheme(Arc::new(metor_gpui::DARK.clone())));
            cx.set_global(crate::tiles::ItemRegistry::default());
            let session = crate::Session::for_tests(cx);
            cx.bind_keys([key_binding("secondary-w", ClosePane, None, cx)]);
            let tiles = cx.new(|cx| {
                let items = (0..tabs).map(|_| item("tab", cx)).collect();
                let mut tiles = TileGroup::new(items, session.clone(), cx);
                let first = tiles.panes()[0].clone();
                let right = cx.new(|cx| Pane::new(Some(item("right", cx)), session.clone(), cx));
                tiles.split_pane(&first, right, SplitDirection::Right, cx);
                tiles
            });
            let opened = crate::workspace::open_panel_window(
                session.clone(),
                bounds,
                Some(tiles.clone()),
                false,
                cx,
            );
            (tiles, opened)
        });
        let window = cx.foreground_executor().block_test(opened).unwrap();
        (tiles, window)
    }

    #[gpui::test]
    fn a_pane_dragged_by_its_header_in_a_real_window_splits_its_target(cx: &mut TestAppContext) {
        let (tiles, window) = open(1, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let (left, right) = cx.update(|_, cx| {
            let panes = tiles.read(cx).panes().to_vec();
            (panes[0].clone(), panes[1].clone())
        });
        let target = cx.update(|_, cx| left.read(cx).bounds());
        let start = cx.update(|_, cx| right.read(cx).bounds().origin) + point(px(40.0), px(14.0));
        let end = point(target.center().x, target.bottom() - px(10.0));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(8.0), px(0.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.refresh().unwrap();
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.refresh().unwrap();
        let below = cx.update(|_, cx| {
            let left = left.read(cx).bounds();
            let right = right.read(cx).bounds();
            right.origin.y > left.origin.y && right.origin.x == left.origin.x
        });
        assert!(below, "the dragged pane now sits below its target");
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_dragged_tab_rides_in_its_own_chip_window_and_tears_out_on_release(
        cx: &mut TestAppContext,
    ) {
        let (tiles, window) = open(2, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let windows = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                (
                    crate::workspace::panel_windows(cx).len(),
                    cx.windows().len(),
                )
            })
        };
        let start = cx.debug_bounds("top-tab-1").unwrap().center();
        let outside = point(px(-80.0), start.y);
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert_eq!(windows(cx), (1, 2), "the chip rides in its own window");
        assert!(
            cx.debug_bounds("drag-ghost").is_none(),
            "which stands in for gpui's ghost"
        );

        cx.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| tiles.read(cx).tab_count()), 2);
        cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(windows(cx), (2, 2), "the tab's window, and no chip");
        assert_eq!(cx.update(|_, cx| tiles.read(cx).tab_count()), 1);
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn the_chip_goes_when_a_tab_is_dropped_back_on_the_bar(cx: &mut TestAppContext) {
        let (_tiles, window) = open(2, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let start = cx.debug_bounds("top-tab-1").unwrap().center();
        let over = cx.debug_bounds("top-tab-0").unwrap().center();
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_move(over, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| cx.windows().len()), 2);
        cx.simulate_mouse_up(over, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| cx.windows().len()), 1, "the chip is gone");
    }

    #[gpui::test]
    fn a_tab_dragged_along_the_bar_of_a_real_window_lands_in_the_gap(cx: &mut TestAppContext) {
        let (tiles, window) = open(3, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let moved = cx.update(|_, cx| {
            let tiles = tiles.read(cx);
            tiles.tab_index(tiles.active_tab()).unwrap()
        });
        let id = cx.update(|_, cx| tiles.read(cx).active_tab());
        const TABS: [&str; 3] = ["top-tab-0", "top-tab-1", "top-tab-2"];
        let start = cx.debug_bounds(TABS[moved]).unwrap().center();
        let target = if moved == 0 { 2 } else { 0 };
        let over = cx.debug_bounds(TABS[target]).unwrap();
        let end = if target == 2 {
            point(over.right() - px(4.0), over.center().y)
        } else {
            point(over.left() + px(4.0), over.center().y)
        };
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| tiles.read(cx).tab_index(id)),
            Some(target),
            "the tab lands at the far end"
        );
    }

    /// A new tab offers the views it could show straight away.
    #[gpui::test]
    fn a_new_tab_opens_the_view_palette(cx: &mut TestAppContext) {
        let (tiles, window) = open(1, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let root =
            |cx: &mut VisualTestContext| cx.read(|cx| window.read(cx).unwrap().inspector.is_some());
        assert!(!root(cx));
        cx.update(|_, cx| tiles.update(cx, |tiles, cx| tiles.new_tab(cx)));
        cx.run_until_parked();
        assert!(root(cx), "the palette opens on the new tab");
    }

    /// With tabs along the titlebar, its session segment lists every open
    /// session: picking one shows it, opening a tab for it when it has none
    /// here, its "+" opens a tab in it, and right-clicking it opens its menu.
    #[gpui::test]
    fn the_titlebar_switches_between_sessions(cx: &mut TestAppContext) {
        let (tiles, window) = open(1, cx);
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = cx.update(|cx| {
            let a = crate::Session::for_tests(cx);
            let db = Arc::new(DB::create(dir.path().join("db")).unwrap());
            let b = crate::Session::new(db, cx);
            a.install(cx);
            b.install(cx);
            (a, b)
        });
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let segment = cx.debug_bounds("session-segment").unwrap().center();
        cx.simulate_click(segment, Default::default());
        cx.refresh().unwrap();
        assert!(cx.debug_bounds("session-switcher-1").is_some());
        let second = cx.debug_bounds("session-switcher-1").unwrap();
        cx.simulate_click(
            point(second.left() + px(20.0), second.center().y),
            Default::default(),
        );
        cx.run_until_parked();
        cx.update(|_, cx| {
            let tiles = tiles.read(cx);
            assert_eq!(tiles.active_session(), b);
            assert_eq!(
                tiles.tabs_of(&b).count(),
                1,
                "b had no tab here, so one opened"
            );
        });
        assert!(
            cx.debug_bounds("session-switcher").is_none(),
            "picking closes it"
        );
        // The new tab's view palette is up; put it away.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        cx.refresh().unwrap();
        let segment = cx.debug_bounds("session-segment").unwrap().center();
        cx.simulate_click(segment, Default::default());
        cx.refresh().unwrap();
        let first = cx.debug_bounds("session-switcher-0").unwrap();
        cx.simulate_click(
            point(first.left() + px(20.0), first.center().y),
            Default::default(),
        );
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(tiles.read(cx).active_session(), a));

        cx.refresh().unwrap();
        let segment = cx.debug_bounds("session-segment").unwrap().center();
        cx.simulate_click(segment, Default::default());
        cx.refresh().unwrap();
        let add = cx
            .debug_bounds("session-switcher-new-tab-1")
            .unwrap()
            .center();
        cx.simulate_click(add, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let tiles = tiles.read(cx);
            assert_eq!(tiles.active_session(), b);
            assert_eq!(tiles.tabs_of(&b).count(), 2, "its + opened another tab");
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        cx.refresh().unwrap();
        let segment = cx.debug_bounds("session-segment").unwrap().center();
        cx.simulate_click(segment, Default::default());
        cx.refresh().unwrap();
        let first = cx.debug_bounds("session-switcher-0").unwrap();
        cx.simulate_mouse_down(
            point(first.left() + px(20.0), first.center().y),
            gpui::MouseButton::Right,
            Default::default(),
        );
        cx.run_until_parked();
        let menu = cx.read(|cx| window.read(cx).unwrap().inspector.is_some());
        assert!(menu, "the session menu opens");
        cx.update(|_, cx| assert_eq!(tiles.read(cx).active_session(), b, "without switching"));
    }

    /// New sessions start from the picker: "Connect…" in the titlebar's
    /// session list with tabs on top, the sidebar's top "+" with them at
    /// the side, where the titlebar names no session, and the palette's
    /// "Connect…" either way.
    #[gpui::test]
    fn the_switcher_and_the_sidebar_plus_start_a_session(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (store, _) = crate::connections::ConnectionsStore::prepare(cx);
            crate::connections::ConnectionsStore::activate(store, cx);
        });
        let (_tiles, window) = open(1, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let picker = |cx: &mut VisualTestContext| {
            cx.read(|cx| window.read(cx).unwrap().connection_picker.is_some())
        };

        cx.refresh().unwrap();
        assert!(cx.debug_bounds("new-session").is_none(), "no sidebar");
        let segment = cx.debug_bounds("session-segment").unwrap().center();
        cx.simulate_click(segment, Default::default());
        cx.refresh().unwrap();
        let connect = cx
            .debug_bounds("session-switcher-connect")
            .unwrap()
            .center();
        cx.simulate_click(connect, Default::default());
        cx.run_until_parked();
        assert!(picker(cx));
        assert!(
            cx.debug_bounds("session-switcher").is_none(),
            "the list closes"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.refresh().unwrap();
        assert!(!picker(cx));

        cx.update(|_, cx| {
            let mut config = cx.global::<crate::config::PanelConfig>().clone();
            config.tab_placement = TabPlacement::Side;
            cx.set_global(config);
        });
        cx.refresh().unwrap();
        assert!(cx.debug_bounds("session-segment").is_none());
        let plus = cx.debug_bounds("new-session").unwrap().center();
        cx.simulate_click(plus, Default::default());
        cx.run_until_parked();
        assert!(picker(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.refresh().unwrap();

        // The palette's "Connect…" starts one too.
        cx.dispatch_action(OpenConnections);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let starts = cx.read(|cx| {
            window
                .read(cx)
                .unwrap()
                .connection_picker
                .as_ref()
                .is_some_and(|picker| picker.read(cx).starts_session())
        });
        assert!(starts);
    }

    #[gpui::test]
    fn a_tab_dragged_onto_another_windows_bar_moves_there(cx: &mut TestAppContext) {
        let size = gpui::size(px(800.0), px(500.0));
        let (source, source_window) =
            open_at(2, Some(Bounds::new(point(px(0.0), px(0.0)), size)), cx);
        let (target, target_window) =
            open_at(1, Some(Bounds::new(point(px(1000.0), px(0.0)), size)), cx);
        let into = &mut VisualTestContext::from_window(target_window.into(), cx);
        into.run_until_parked();
        into.refresh().unwrap();
        // Before the target's only tab, in the source window's coordinates.
        let over = into.debug_bounds("top-tab-0").unwrap();
        let end = point(px(1000.0) + over.left() + px(4.0), over.center().y);

        let cx = &mut VisualTestContext::from_window(source_window.into(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();
        let start = cx.debug_bounds("top-tab-0").unwrap().center();
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();

        assert_eq!(cx.update(|_, cx| source.read(cx).tab_count()), 1);
        assert_eq!(cx.update(|_, cx| target.read(cx).tab_count()), 2);
        assert_eq!(
            cx.update(|_, cx| {
                let target = target.read(cx);
                target.tab_index(target.active_tab())
            }),
            Some(0),
            "the tab lands before the target's own, and shows"
        );
        assert_eq!(
            cx.update(|_, cx| (
                crate::workspace::panel_windows(cx).len(),
                cx.windows().len()
            )),
            (2, 2),
            "no window tears out, and the chip is gone"
        );
    }

    #[gpui::test]
    fn cmd_w_closes_the_focused_panel_and_the_window_only_once_nothing_is_left(
        cx: &mut TestAppContext,
    ) {
        let (tiles, window) = open(1, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        window
            .update(cx, |root, window, cx| root.focus_handle.focus(window, cx))
            .unwrap();
        cx.update(|_, cx| tiles.update(cx, |tiles, cx| tiles.new_tab(cx)));
        let counts = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let tiles = tiles.read(cx);
                (tiles.tab_count(), tiles.panes().len())
            })
        };
        // The new tab's lone panel takes its tab with it.
        cx.simulate_keystrokes("secondary-w");
        assert_eq!(counts(cx), (1, 2));
        // Then one panel of the split at a time, and the tab stays.
        cx.simulate_keystrokes("secondary-w");
        assert_eq!(counts(cx), (1, 1));
        cx.simulate_keystrokes("secondary-w");
        assert_eq!(counts(cx), (1, 1));
        assert!(cx.update(|_, cx| !tiles.read(cx).has_items(cx)));
        assert!(
            window.update(cx, |_, _, _| ()).is_ok(),
            "one empty panel keeps the window"
        );
        cx.simulate_keystrokes("secondary-w");
        assert!(
            window.update(cx, |_, _, _| ()).is_err(),
            "then the window closes"
        );
    }
}
