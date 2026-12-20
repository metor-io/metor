//! The connection dialog: a spacious centered surface that explains what
//! connecting does, pins favorites front and center, and lists everything
//! else in a searchable table.
//!
//! Deliberately unlike the command palette: no selection pills, no
//! filter-first chrome. The shape follows hardware-discovery dialogs — a
//! compact caption bar that says what's streaming, favorite cards up
//! top, then a full-width table with hairline dividers where rows select
//! and explicit buttons act, and a connect-by-address footer. Opened from
//! the palette's "Connect…" command, the titlebar identity segment, or
//! automatically on first open when nothing is connected.

use crate::theme::PanelThemeExt;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render, SharedString,
    Window, deferred, div, prelude::*, px,
};

use super::options::option_rows;
use super::{ConnectionStatus, ConnectionTarget, ConnectionsStore, PickerEntry, TargetId, persist};
use crate::inspector::{Inspector, InspectorMode};
use crate::query::fuzzy_scores;
use metor_gpui::Icon;
use metor_gpui::{TextField, TextFieldHost};
use metor_gpui::{Theme, theme};

const DIALOG_WIDTH: f32 = 640.0;
const STARTUP_SIDEBAR_WIDTH: f32 = 300.0;
const ROW_HEIGHT: f32 = 36.0;

/// What the dialog is currently doing: browsing, configuring one target,
/// typing an ad-hoc address, or answering the load-saved-layout question
/// shown right after connecting.
enum Phase {
    Browse,
    /// One target's knobs, rendered by an inline [`Inspector`] so the page
    /// inherits the palette's whole keyboard model instead of growing its
    /// own. Escape at the inspector's root dismisses it, which
    /// [`Render`] reads as "back to browsing".
    Options {
        target: ConnectionTarget,
        inspector: Entity<Inspector>,
    },
    ManualAddress {
        error: Option<SharedString>,
    },
    LayoutChoice {
        layout: String,
        choice: usize,
    },
}

/// Everything the keyboard can land on, in visual order: favorite cards,
/// then table rows, then the address footer.
enum Slot {
    Favorite(PickerEntry),
    Row(PickerEntry),
    ManualAddress,
    WriteLocation,
    OpenRecording,
}

pub struct ConnectionPicker {
    store: Entity<ConnectionsStore>,
    /// The session a pick connects into; `None` on the startup screen,
    /// where the startup flow opens one for it.
    session: Option<crate::Session>,
    /// Choosing storage for a new session: on the startup screen, or for
    /// one opened beside the others.
    startup: Option<Entity<crate::session::startup::SessionStartup>>,
    /// The full-window startup screen, rather than a dialog over the app.
    splash: bool,
    logo: Option<super::logo::Logo>,
    search: TextField,
    phase: Phase,
    selected: usize,
    /// Auto-shown at first open: dismissal is suppressed until something
    /// connects, so the picker can't be escaped into an empty, dead app.
    require_connection: bool,
    focus_handle: FocusHandle,
    parent_focus: Option<FocusHandle>,
    should_move: bool,
    storage_picker: Option<Entity<Inspector>>,
    storage_button_bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    /// Consumer-supplied overlays, populated only when this picker *is* the
    /// startup window. In the in-app case [`AppRoot`](crate::app::AppRoot)
    /// already renders them, so building them here too would put two live
    /// instances over one window.
    overlays: Vec<gpui::AnyView>,
    pub dismissed: bool,
}

impl ConnectionPicker {
    pub fn new(
        store: Entity<ConnectionsStore>,
        session: Option<crate::Session>,
        require_connection: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        if let Some(session) = &session {
            cx.observe(session.connections(), |_, _, cx| cx.notify())
                .detach();
        }
        Self {
            store,
            session,
            startup: None,
            splash: false,
            logo: None,
            search: TextField::new("Search systems...", cx),
            phase: Phase::Browse,
            selected: 0,
            require_connection,
            focus_handle: cx.focus_handle(),
            parent_focus: None,
            should_move: false,
            storage_picker: None,
            storage_button_bounds: Default::default(),
            overlays: Vec::new(),
            dismissed: false,
        }
    }

    pub(crate) fn for_startup(
        store: Entity<ConnectionsStore>,
        startup: Entity<crate::session::startup::SessionStartup>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&startup, |_, _, cx| cx.notify()).detach();
        let mut picker = Self::new(store, None, true, cx);
        picker.startup = Some(startup);
        picker.splash = true;
        picker.logo = Some(super::logo::Logo::for_splash(cx));
        picker.overlays = crate::app::build_overlays(cx);
        picker
    }

    /// Start a new session from inside the app, shown in `tiles`' window.
    /// The picker closes once it has opened (or found an open session on
    /// the chosen target).
    pub(crate) fn for_new_session(
        store: Entity<ConnectionsStore>,
        tiles: gpui::WeakEntity<crate::tiles::TileGroup>,
        cx: &mut Context<Self>,
    ) -> Self {
        let startup = cx.new(|_| crate::session::startup::SessionStartup::in_app(tiles));
        cx.observe(&startup, |this, startup, cx| {
            if startup.read(cx).finished() {
                this.dismissed = true;
            }
            cx.notify();
        })
        .detach();
        let mut picker = Self::new(store, None, false, cx);
        picker.startup = Some(startup);
        picker
    }

    /// Whether a pick here starts a new session beside the open ones.
    #[cfg(test)]
    pub(crate) fn starts_session(&self) -> bool {
        self.startup.is_some() && !self.splash
    }

    pub fn set_parent_focus(&mut self, handle: FocusHandle) {
        self.parent_focus = Some(handle);
    }

    /// What the picker's session is connected to; nothing before there is
    /// a session.
    fn active<'a>(&self, cx: &'a App) -> &'a [super::ActiveConnection] {
        match &self.session {
            Some(session) => session.connections().read(cx).active(),
            None => &[],
        }
    }

    /// Connected in the picker's session; for a new session, open in any.
    fn is_connected(&self, id: &TargetId, cx: &App) -> bool {
        let has = |active: &[super::ActiveConnection]| active.iter().any(|c| &c.target.id == id);
        match &self.session {
            Some(session) => has(session.connections().read(cx).active()),
            None => crate::Session::all(cx)
                .iter()
                .any(|session| has(session.connections().read(cx).active())),
        }
    }

    fn dismissable(&self, cx: &App) -> bool {
        !self.require_connection || !self.active(cx).is_empty()
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dismissable(cx) {
            return;
        }
        self.dismissed = true;
        if let Some(parent) = &self.parent_focus {
            window.focus(parent, cx);
        }
    }

    /// Favorites (always shown, unfiltered) and the searchable remainder:
    /// recents first, then discovery order. Unavailable custom-backend
    /// recents ride along for continuity but aren't selectable.
    fn favorites(&self, cx: &App) -> Vec<PickerEntry> {
        self.store.read(cx).state().sections().favorites
    }

    fn table_entries(&self, cx: &App) -> Vec<PickerEntry> {
        let sections = self.store.read(cx).state().sections();
        let mut entries: Vec<PickerEntry> = sections
            .recents
            .into_iter()
            .chain(sections.discovered)
            .collect();
        let query = self.search.text.trim().to_string();
        if !query.is_empty() {
            let scored = fuzzy_scores(
                &query,
                entries.iter().map(|e| format!("{} {}", e.name, e.detail)),
            );
            entries = entries
                .into_iter()
                .zip(scored)
                .filter_map(|(e, score)| score.map(|_| e))
                .collect();
        }
        entries
    }

    /// The keyboard order over the whole dialog.
    fn slots(&self, cx: &App) -> Vec<Slot> {
        let mut slots: Vec<Slot> = self
            .favorites(cx)
            .into_iter()
            .filter(|e| e.target.is_some())
            .map(Slot::Favorite)
            .collect();
        slots.extend(
            self.table_entries(cx)
                .into_iter()
                .filter(|e| e.target.is_some())
                .map(Slot::Row),
        );
        slots.push(Slot::ManualAddress);
        if self.startup.is_some() {
            slots.push(Slot::WriteLocation);
        }
        if self.splash {
            slots.push(Slot::OpenRecording);
        }
        slots
    }

    fn clamp_selection(&mut self, len: usize) {
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &App) {
        let len = self.slots(cx).len();
        if len == 0 {
            return;
        }
        let next = self.selected as isize + delta;
        if next >= 0 && (next as usize) < len {
            self.selected = next as usize;
        }
    }

    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slots = self.slots(cx);
        match slots.get(self.selected) {
            Some(Slot::Favorite(entry)) | Some(Slot::Row(entry)) => {
                if let Some(target) = entry.target.clone() {
                    self.toggle_connection(target, window, cx);
                }
            }
            Some(Slot::ManualAddress) => self.enter_manual_address(cx),
            Some(Slot::WriteLocation) => self.open_storage_picker(window, cx),
            Some(Slot::OpenRecording) => self.open_recording(window, cx),
            None => {}
        }
    }

    /// Whether `target` has anything to configure — its own declaration or
    /// the panel-wide fallback. Drives the gear affordance and the palette
    /// entry alike, so an unconfigurable target never advertises a page
    /// that would render empty.
    fn configurable(&self, target: &ConnectionTarget, cx: &App) -> bool {
        !self.store.read(cx).state().spec_for(target).is_empty()
    }

    fn enter_options(
        &mut self,
        target: ConnectionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = option_rows(self.store.clone(), target.clone(), cx);
        let parent_focus = self.focus_handle.clone();
        let inspector = cx.new(|cx| {
            let mut insp = Inspector::new(rows, InspectorMode::Inline, cx);
            insp.set_parent_focus(parent_focus);
            insp
        });
        inspector.focus_handle(cx).focus(window, cx);
        self.phase = Phase::Options { target, inspector };
    }

    fn enter_manual_address(&mut self, cx: &App) {
        self.phase = Phase::ManualAddress { error: None };
        self.search.clear();
        let placeholder = self.store.read(cx).state().resolver().placeholder.clone();
        self.search.set_placeholder(placeholder.to_string());
    }

    fn toggle_connection(
        &mut self,
        target: ConnectionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(startup) = self.startup.clone() {
            startup.update(cx, |startup, cx| startup.connect(target, window, cx));
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let connected = self.is_connected(&target.id, cx);
        let id = target.id.clone();
        self.store.update(cx, |store, cx| {
            if connected {
                store.disconnect(&id, &session, cx);
            } else {
                store.connect(target, &session, cx);
            }
        });
        if !connected {
            self.require_connection = false;
            self.offer_saved_layout(&id, window, cx);
        }
    }

    /// Right after connecting: restore the target's saved layout — silently
    /// into an untouched tile tree, or with consent when the user has
    /// something on screen the load would replace.
    fn offer_saved_layout(&mut self, id: &TargetId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = persist::load_layout(id) else {
            self.dismiss(window, cx);
            return;
        };
        if crate::workspace::any_window_has_items(cx) {
            self.phase = Phase::LayoutChoice { layout, choice: 0 };
        } else {
            self.load_layout(layout, window, cx);
        }
    }

    fn load_layout(&mut self, layout: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        crate::workspace::restore_workspace(&layout, session, None, cx);
        self.dismiss(window, cx);
    }

    fn submit_manual_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.search.text.trim().to_string();
        let resolved = (self.store.read(cx).state().resolver().resolve)(&text);
        match resolved {
            Ok(target) => {
                self.store
                    .update(cx, |store, cx| store.upsert_target(target.clone(), cx));
                self.leave_manual_address();
                self.toggle_connection(target, window, cx);
            }
            Err(error) => {
                self.phase = Phase::ManualAddress { error: Some(error) };
            }
        }
    }

    fn leave_manual_address(&mut self) {
        self.phase = Phase::Browse;
        self.search.clear();
        self.search.set_placeholder("Search systems...");
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The anchored inspector owns its keys; bubbled events must not
        // also activate a connection or edit the system search.
        if self
            .storage_picker
            .as_ref()
            .is_some_and(|picker| !picker.read(cx).dismissed)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        if let Some(startup) = &self.startup {
            if startup.read(cx).busy() {
                if key == "escape" {
                    startup.update(cx, |startup, cx| startup.cancel(cx));
                }
                return;
            }
            if self.splash && key == "o" && event.keystroke.modifiers.platform {
                self.open_recording(window, cx);
                return;
            }
        }

        match &self.phase {
            // The embedded inspector holds focus and handles its own keys;
            // events bubble up here afterwards, so the dialog stays out of
            // the way entirely rather than double-handling them.
            Phase::Options { .. } => return,
            Phase::ManualAddress { .. } => {
                match key {
                    "escape" => self.leave_manual_address(),
                    "enter" | "return" => self.submit_manual_address(window, cx),
                    _ => {
                        if self.search.handle_key_down(event, cx) {
                            // Or the platform inserts the key's text again.
                            cx.stop_propagation();
                        }
                    }
                }
                cx.notify();
                return;
            }
            Phase::LayoutChoice { layout, choice } => {
                let layout = layout.clone();
                let choice = *choice;
                match key {
                    "up" | "down" | "left" | "right" | "tab" => {
                        self.phase = Phase::LayoutChoice {
                            layout,
                            choice: 1 - choice,
                        };
                    }
                    "enter" | "return" => {
                        if choice == 0 {
                            self.load_layout(layout, window, cx);
                        } else {
                            self.dismiss(window, cx);
                        }
                    }
                    "escape" => self.dismiss(window, cx),
                    _ => {}
                }
                cx.notify();
                return;
            }
            Phase::Browse => {}
        }

        match key {
            "escape" => self.dismiss(window, cx),
            "up" | "left" => self.move_selection(-1, cx),
            "down" | "right" => self.move_selection(1, cx),
            "tab" => self.move_selection(
                if event.keystroke.modifiers.shift {
                    -1
                } else {
                    1
                },
                cx,
            ),
            "enter" | "return" => self.activate_selected(window, cx),
            _ => {
                if self.search.handle_key_down(event, cx) {
                    // Or the platform inserts the key's text again.
                    cx.stop_propagation();
                    self.selected = 0;
                    let len = self.slots(cx).len();
                    self.clamp_selection(len);
                }
            }
        }
        cx.notify();
    }

    fn status_of(&self, id: &TargetId, cx: &App) -> Option<ConnectionStatus> {
        self.active(cx)
            .iter()
            .find(|c| &c.target.id == id)
            .map(|c| c.status())
    }

    fn status_color(status: &Option<ConnectionStatus>, theme: &Theme) -> gpui::Hsla {
        match status {
            Some(ConnectionStatus::Connected) => theme.control_active,
            Some(ConnectionStatus::Connecting) | Some(ConnectionStatus::Reconnecting) => {
                theme.text_secondary
            }
            Some(ConnectionStatus::Failed(_)) => theme.error_accent,
            Some(ConnectionStatus::Disconnected) | None => theme.text_tertiary,
        }
    }

    /// The star that pins a target: a real toggle with its own hit area,
    /// visibly separate from the row so it never reads as part of a
    /// row-wide click. Clicking never connects.
    fn star(
        &self,
        id: &TargetId,
        favorite: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = id.clone();
        div()
            .id(SharedString::from(format!("star-{id}")))
            .flex_shrink_0()
            .w(px(26.0))
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .text_color(if favorite {
                theme.alarm_color(1)
            } else {
                theme.text_tertiary
            })
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_primary).text_color(theme.alarm_color(1)))
            .child(if favorite {
                Icon::Favorite.svg(8.0, theme.alarm_color(1))
            } else {
                Icon::Favorite.svg(8.0, theme.text_secondary)
            })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    cx.stop_propagation();
                    this.store
                        .update(cx, |store, cx| store.toggle_favorite(&id, cx));
                    cx.notify();
                }),
            )
    }

    /// The gear that opens a target's knobs: its own hit area beside the
    /// star, so clicking it configures rather than connects. Absent when
    /// the target has nothing to configure.
    fn gear(
        &self,
        target: &ConnectionTarget,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let target = target.clone();
        div()
            .id(SharedString::from(format!("gear-{}", target.id)))
            .flex_shrink_0()
            .w(px(26.0))
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_primary))
            .child(Icon::Setting.svg(11.0, theme.text_tertiary))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.enter_options(target.clone(), window, cx);
                    cx.notify();
                }),
            )
    }

    /// A bright outline and tinted fill echo the event flags, with a red
    /// accent for disconnecting. The row itself only selects.
    fn action_button(
        &self,
        target: ConnectionTarget,
        connected: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (label, accent) = if connected {
            (SharedString::new_static("Disconnect"), theme.error_accent)
        } else {
            (SharedString::new_static("Connect"), theme.control_active)
        };
        div()
            .id(SharedString::from(format!("action-{}", target.id)))
            .flex_shrink_0()
            .h(px(26.0))
            .mr(px(8.0))
            .px(px(10.0))
            .flex()
            .min_w(px(75.))
            .items_center()
            .justify_center()
            .border_1()
            .border_color(accent)
            .rounded(px(4.0))
            .bg(Theme::dim(accent, 0.18))
            .text_size(px(12.0))
            .text_color(accent)
            .cursor_pointer()
            .hover(|s| s.bg(Theme::dim(accent, 0.26)))
            .child(label)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.toggle_connection(target.clone(), window, cx);
                    cx.notify();
                }),
            )
    }

    /// One favorite card: a bordered tile with the status dot, name, and
    /// detail stacked. The keyboard highlight is an accent border.
    fn render_favorite_card(
        &self,
        entry: &PickerEntry,
        selected: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let status = self.status_of(&entry.id, cx);
        let connected = status.is_some();
        let target = entry.target.clone();
        let border = if selected {
            theme.control_active
        } else {
            theme.border_primary
        };
        div()
            .id(SharedString::from(format!("fav-{}", entry.id)))
            .w(px(200.0))
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .bg(theme.bg_secondary)
            .border_1()
            .border_color(border)
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_primary))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if let Some(target) = target.clone() {
                        this.toggle_connection(target, window, cx);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(Self::status_color(&status, theme))
                            .child("\u{25cf}"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(px(13.0))
                            .text_color(theme.text_primary)
                            .child(entry.name.clone()),
                    )
                    .when_some(
                        entry
                            .target
                            .as_ref()
                            .filter(|t| self.configurable(t, cx))
                            .cloned(),
                        |row, target| row.child(self.gear(&target, theme, cx)),
                    )
                    .child(self.star(&entry.id, entry.favorite, theme, cx)),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_secondary)
                    .overflow_hidden()
                    .child(if connected {
                        SharedString::new_static("connected")
                    } else {
                        entry.detail.clone()
                    }),
            )
            .into_any_element()
    }

    /// One table row: star toggle, status dot, then name with its detail
    /// right beside it, and an explicit action button on the right. The
    /// row itself only selects — the button and star each own their click.
    fn render_table_row(
        &self,
        entry: &PickerEntry,
        row_ix: usize,
        selected: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let available = entry.target.is_some();
        let status = self.status_of(&entry.id, cx);
        let connected = status.is_some();

        // Every cell is a full-height flex box centering its content, so
        // the star, dot, and text all sit on the same visual centerline
        // regardless of glyph metrics.
        let cell = || div().h_full().flex().flex_row().items_center();

        let mut row = div()
            .id(SharedString::from(format!("row-{}", entry.id)))
            // The table scrolls; a row squeezed to fit would lose its padding.
            .flex_shrink_0()
            .h(px(ROW_HEIGHT))
            .pl(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .when(selected, |r| r.bg(theme.bg_secondary));

        if available {
            row = row.child(cell().child(self.star(&entry.id, entry.favorite, theme, cx)));
        } else {
            row = row.child(div().w(px(26.0)).flex_shrink_0());
        }

        row = row
            .child(
                cell()
                    .w(px(10.0))
                    .flex_shrink_0()
                    .text_size(px(10.0))
                    .text_color(Self::status_color(&status, theme))
                    .child("\u{25cf}"),
            )
            .child(
                cell()
                    .flex_shrink_0()
                    .when(self.splash, |cell| cell.max_w(px(160.)).overflow_hidden())
                    .text_size(px(13.0))
                    .text_color(if available {
                        theme.text_primary
                    } else {
                        theme.text_tertiary
                    })
                    .child(entry.name.clone()),
            )
            .child(
                cell()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(px(12.0))
                    .text_color(theme.text_secondary)
                    .child(entry.detail.clone()),
            );

        if let Some(ConnectionStatus::Failed(reason)) = &status {
            row = row.child(
                cell()
                    .flex_shrink_0()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(theme.error_accent)
                    .child(reason.clone()),
            );
        }
        if let Some(target) = entry.target.clone() {
            if self.configurable(&target, cx) {
                row = row.child(cell().child(self.gear(&target, theme, cx)));
            }
            row = row.child(self.action_button(target, connected, theme, cx));
        } else {
            row = row.child(
                cell()
                    .flex_shrink_0()
                    .pr(px(10.0))
                    .text_size(px(11.0))
                    .text_color(theme.text_tertiary)
                    .child(SharedString::new_static("not available")),
            );
        }
        if available {
            row = row.on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.selected = row_ix;
                    cx.notify();
                }),
            );
        }
        row.into_any_element()
    }

    fn render_browse(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let favorites = self.favorites(cx);
        let table = self.table_entries(cx);
        let slots = self.slots(cx);
        self.clamp_selection(slots.len());
        let selectable_favorites = favorites.iter().filter(|e| e.target.is_some()).count();

        let mut body = div()
            .flex()
            .flex_col()
            .min_h_0()
            .when(self.splash, |body| body.flex_1());

        // Pinned systems first — the fast path sits right under the caption.
        if !favorites.is_empty() {
            let mut card_ix = 0usize;
            let mut cards = div()
                .id("favorite-systems")
                // Held at full height and scrolled past a few rows, so a long
                // pin list neither squeezes the cards nor buries the table.
                .flex_shrink_0()
                .max_h(px(132.))
                .overflow_y_scroll()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_center()
                .gap(px(10.0))
                .px(px(16.0))
                .pt(px(14.0))
                .pb(px(14.0));
            for entry in &favorites {
                if entry.target.is_some() {
                    let selected = card_ix == self.selected;
                    cards = cards.child(self.render_favorite_card(entry, selected, theme, cx));
                    card_ix += 1;
                }
            }
            body = body.child(cards);
        }

        // The searchable remainder, Revel-table style; the search field
        // lives up in the caption bar.
        let mut list = div()
            .id("connection-table")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .when(!self.splash, |list| list.max_h(px(288.0)))
            .when(self.splash, |list| list.flex_1())
            // The caption bar already draws a bottom border; only a card
            // strip above needs its own separator.
            .when(!favorites.is_empty(), |l| {
                l.border_t_1().border_color(theme.border_primary)
            });
        if table.is_empty() {
            list = list.child(
                div()
                    .px(px(16.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_tertiary)
                    .child(SharedString::new_static("No other systems")),
            );
        }
        let mut row_ix = selectable_favorites;
        for entry in &table {
            let selected = entry.target.is_some() && row_ix == self.selected;
            list = list.child(self.render_table_row(entry, row_ix, selected, theme, cx));
            if entry.target.is_some() {
                row_ix += 1;
            }
        }
        body = body.child(list);

        // Footer: the ad-hoc escape hatch.
        let footer_selected = matches!(slots.get(self.selected), Some(Slot::ManualAddress));
        body = body.child(
            div()
                .id("manual-address")
                .flex_shrink_0()
                .h(px(ROW_HEIGHT))
                .px(px(16.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .when(footer_selected, |r| r.bg(theme.bg_secondary))
                .cursor_pointer()
                .hover(|s| s.bg(theme.bg_secondary))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _window, cx| {
                        this.enter_manual_address(cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_secondary)
                        .child(SharedString::new_static("+ Connect to address\u{2026}")),
                ),
        );

        body.into_any_element()
    }

    fn open_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(startup) = &self.startup {
            startup.update(cx, |startup, cx| startup.choose_open(window, cx));
        }
    }

    fn open_storage_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::inspector::rows::CommandRow;
        use std::sync::Arc;
        let Some(startup) = self
            .startup
            .clone()
            .filter(|startup| !startup.read(cx).busy())
        else {
            return;
        };
        let temporary = startup.read(cx).is_temporary();
        let temporary_startup = startup.clone();
        let rows: Vec<Box<dyn crate::inspector::rows::InspectorRow>> = vec![
            Box::new(
                CommandRow::new(
                    "Temporary",
                    Arc::new(move |_, cx| {
                        temporary_startup.update(cx, |startup, cx| startup.temporary(cx));
                    }),
                )
                .with_check(temporary),
            ),
            Box::new(
                CommandRow::new(
                    "Record to…",
                    Arc::new(move |window, cx| {
                        startup.update(cx, |startup, cx| startup.record_to(window, cx));
                    }),
                )
                .with_check(!temporary),
            ),
        ];
        let anchor = self.storage_button_bounds.get().bottom_left();
        let parent_focus = window
            .focused(cx)
            .unwrap_or_else(|| self.focus_handle.clone());
        let picker = cx.new(|cx| {
            let mut picker = Inspector::new(rows, InspectorMode::Anchored(anchor), cx);
            picker.set_parent_focus(parent_focus);
            picker
        });
        cx.subscribe(
            &picker,
            |this, picker, _: &metor_gpui::motion::Closed, cx| {
                if this
                    .storage_picker
                    .as_ref()
                    .is_some_and(|current| current == &picker)
                {
                    this.storage_picker = None;
                    cx.notify();
                }
            },
        )
        .detach();
        picker.focus_handle(cx).focus(window, cx);
        self.storage_picker = Some(picker);
        cx.notify();
    }

    fn render_storage(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let startup = self.startup.as_ref().unwrap().read(cx);
        let label = startup.write_location_label();
        let summary = startup.summary();
        let error = startup.error.clone();
        let first_slot = self
            .slots(cx)
            .iter()
            .position(|slot| matches!(slot, Slot::WriteLocation))
            .unwrap_or_default();
        let button_bounds = self.storage_button_bounds.clone();
        let location = div()
            .id("db-write-location")
            .debug_selector(|| "db-write-location".into())
            .relative()
            .text_color(theme.text_primary)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_w_0()
            .px(px(10.))
            .py(px(6.))
            .border_1()
            .rounded(px(4.))
            .border_color(if self.selected == first_slot {
                theme.control_active
            } else {
                theme.border_primary
            })
            .bg(theme.bg_secondary)
            .cursor_pointer()
            .hover(|s| s.bg(theme.bg_primary))
            .child(div().min_w_0().truncate().child(label))
            .child(Icon::ChevronDown.svg(10., theme.text_secondary))
            .child(
                gpui::canvas(
                    move |bounds, _, _| button_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.selected = first_slot;
                    this.open_storage_picker(window, cx);
                }),
            );
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .text_size(px(12.))
            .border_t_1()
            .border_color(theme.border_primary)
            .child(
                div()
                    .px(px(16.))
                    .py(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(location)
                    .when_some(summary, |view, summary| {
                        view.child(div().text_color(theme.text_tertiary).child(summary))
                    })
                    .when_some(error, |view, error| {
                        view.child(div().text_color(theme.error_accent).child(error))
                    }),
            )
            .when(self.splash, |storage| {
                storage.child(
                    div()
                        .id("open-saved-recording")
                        .border_t_1()
                        .border_color(theme.border_primary)
                        .px(px(16.))
                        .py(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.bg_secondary))
                        .when(self.selected == first_slot + 1, |s| {
                            s.bg(theme.bg_secondary)
                        })
                        .child(Icon::Folder.svg(14., theme.text_secondary))
                        .child("Open recording…")
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.selected = first_slot + 1;
                                this.open_recording(window, cx);
                                cx.notify();
                            }),
                        ),
                )
            })
            .into_any_element()
    }

    /// One target's knobs: a back affordance and title, the inline
    /// inspector holding the rows, and the same connect/disconnect button
    /// the browse rows use — so a knob can be set and the connection made
    /// without stepping back out.
    fn render_options(
        &self,
        target: &ConnectionTarget,
        inspector: &Entity<Inspector>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let connected = self.is_connected(&target.id, cx);
        let title = SharedString::from(format!("{} \u{00b7} options", target.name));

        div()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .px(px(16.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .child(
                        div()
                            .id("options-back")
                            .text_size(px(11.0))
                            .text_color(theme.text_tertiary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text_primary))
                            .child(SharedString::new_static("\u{2190} back to systems"))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.leave_options(window, cx);
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(px(12.0))
                            .text_color(theme.text_primary)
                            .child(title),
                    ),
            )
            .child(inspector.clone())
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .border_t_1()
                    .border_color(theme.border_primary)
                    .child(self.action_button(target.clone(), connected, theme, cx)),
            )
            .into_any_element()
    }

    fn leave_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.phase = Phase::Browse;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn render_manual_address(
        &self,
        error: &Option<SharedString>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let mut body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.0))
            .pt(px(24.0))
            .pb(px(28.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .text_color(theme.text_primary)
                    .child(SharedString::new_static("Connect to an address")),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_secondary)
                    .child(SharedString::new_static(
                        "Type an address and press enter to connect.",
                    )),
            )
            .child(
                div()
                    .w(px(300.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border_primary)
                    .rounded(px(4.0))
                    .text_size(px(13.0))
                    .child(
                        self.search
                            .input_element(&self.focus_handle, cx.entity().downgrade()),
                    ),
            );
        if let Some(error) = error {
            body = body.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.error_accent)
                    .child(error.clone()),
            );
        }
        body = body.child(
            div()
                .id("manual-back")
                .text_size(px(11.0))
                .text_color(theme.text_tertiary)
                .cursor_pointer()
                .hover(|s| s.text_color(theme.text_primary))
                .child(SharedString::new_static("\u{2190} back to systems"))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _window, cx| {
                        this.leave_manual_address();
                        cx.notify();
                    }),
                ),
        );
        body.into_any_element()
    }

    fn render_layout_choice(
        &self,
        layout: &str,
        choice: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let layout = layout.to_string();
        let mut body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.0))
            .pt(px(24.0))
            .pb(px(28.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .text_color(theme.text_primary)
                    .child(SharedString::new_static("Restore saved layout?")),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_secondary)
                    .child(SharedString::new_static(
                        "This system has a layout from your last session.",
                    )),
            );
        let mut buttons = div().flex().flex_row().gap(px(12.0)).pt(px(8.0));
        for (ix, label) in ["Load saved layout", "Keep current layout"]
            .into_iter()
            .enumerate()
        {
            let layout = layout.clone();
            let selected = ix == choice;
            buttons = buttons.child(
                div()
                    .id(SharedString::from(format!("layout-choice-{ix}")))
                    .px(px(16.0))
                    .py(px(6.0))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(if selected {
                        theme.control_active
                    } else {
                        theme.border_primary
                    })
                    .rounded(px(5.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_primary)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.bg_primary))
                    .child(SharedString::new_static(label))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if ix == 0 {
                                this.load_layout(layout.clone(), window, cx);
                            } else {
                                this.dismiss(window, cx);
                            }
                            cx.notify();
                        }),
                    ),
            );
        }
        body = body.child(buttons);
        body.into_any_element()
    }
}

impl TextFieldHost for ConnectionPicker {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.search)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.selected = 0;
        let len = self.slots(cx).len();
        self.clamp_selection(len);
    }
}

impl Focusable for ConnectionPicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConnectionPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dismissed {
            return div().into_any_element();
        }
        let theme = theme(cx);
        let logo = self.logo.as_ref().map(|logo| logo.render(window, cx));

        // Caption bar: sized like the app's other bars — title on the left,
        // search living in the bar itself, close affordance only when
        // leaving is allowed.
        let mut caption_right = div()
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0));
        if matches!(self.phase, Phase::Browse) {
            caption_right = caption_right.child(
                div()
                    .w(px(220.0))
                    .px(px(8.0))
                    .py(px(2.0))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border_primary)
                    .rounded(px(4.0))
                    .text_size(px(12.0))
                    .child(
                        self.search
                            .input_element(&self.focus_handle, cx.entity().downgrade()),
                    ),
            );
        }
        if self.dismissable(cx) {
            caption_right = caption_right.child(
                div()
                    .id("picker-close")
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.bg_secondary))
                    .child(metor_gpui::Icon::Close.svg(12.0, theme.text_secondary))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.dismiss(window, cx);
                            cx.notify();
                        }),
                    ),
            );
        }
        let caption = div()
            .id("connection-caption")
            .relative()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(16.0))
            .py(px(5.0))
            .when(!self.splash, |caption| {
                caption.border_b_1().border_color(theme.border_primary)
            })
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_primary)
                    .child("Connections"),
            )
            .child(caption_right)
            .when(self.splash, |caption| {
                caption
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .occlude()
                    .h(px(32.))
                    .py_0()
                    .pl(px(STARTUP_SIDEBAR_WIDTH + 16.))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(STARTUP_SIDEBAR_WIDTH - 1.))
                            .w(px(1.))
                            .bg(theme.border_primary),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.should_move = true;
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, _, window, _| {
                        if this.should_move {
                            this.should_move = false;
                            window.start_window_move();
                        }
                    }))
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.should_move = false;
                        }),
                    )
                    .on_mouse_down_out(cx.listener(|this, _, _, _| this.should_move = false))
                    .when(
                        crate::window_controls::needs_window_controls(window),
                        |caption| {
                            caption.pr_0().child(
                                crate::window_controls::window_controls_with_close(
                                    &theme,
                                    window,
                                    false,
                                    |_, cx| cx.quit(),
                                ),
                            )
                        },
                    )
            });

        // The inline inspector reports Escape-at-root as a dismissal; for
        // this host that means "back to browsing", not "close the dialog".
        if let Phase::Options { inspector, .. } = &self.phase
            && inspector.read(cx).dismissed
        {
            self.leave_options(window, cx);
        }

        let body = match &self.phase {
            Phase::Browse => self.render_browse(&theme.clone(), cx),
            Phase::Options { target, inspector } => {
                self.render_options(&target.clone(), &inspector.clone(), &theme.clone(), cx)
            }
            Phase::ManualAddress { error } => {
                self.render_manual_address(&error.clone(), &theme.clone(), cx)
            }
            Phase::LayoutChoice { layout, choice } => {
                self.render_layout_choice(&layout.clone(), *choice, &theme.clone(), cx)
            }
        };

        let body = if self.splash {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("recording-sidebar")
                        .w(px(STARTUP_SIDEBAR_WIDTH))
                        .flex_shrink_0()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .border_r_1()
                        .border_color(theme.border_primary)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .p(px(8.))
                                .child(div().flex_1().min_h_0().children(logo)),
                        )
                        .child(
                            div()
                                .id("recording-controls")
                                .flex_shrink_0()
                                .max_h(px(230.))
                                .overflow_y_scroll()
                                .child(self.render_storage(&theme, cx)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .id("connection-body")
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(body),
                        ),
                )
                .into_any_element()
        } else if self.startup.is_some() {
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .child(body)
                .child(self.render_storage(&theme, cx))
                .into_any_element()
        } else {
            body
        };

        let mut panel = div()
            .id("connection-picker-panel")
            .relative()
            .key_context("ConnectionPicker TextInput")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .flex()
            .flex_col()
            .when(!self.splash, |panel| {
                panel
                    .bg(theme.bg_elevated)
                    .w(px(DIALOG_WIDTH))
                    .max_h(px(560.))
                    .border_1()
                    .border_color(theme.border_primary)
                    .rounded(px(8.))
            })
            .when(self.splash, |panel| panel.size_full())
            .child(caption)
            .child(body);

        if self.dismissable(cx) {
            panel = panel.on_mouse_down_out(cx.listener(
                |this, _: &gpui::MouseDownEvent, window, cx| {
                    // A click in the storage menu, which draws outside the
                    // panel, is not a click away from the dialog.
                    if this.storage_picker.is_some() {
                        return;
                    }
                    this.dismiss(window, cx);
                    cx.notify();
                },
            ));
        }

        if self.splash {
            let root = div()
                .relative()
                .size_full()
                .bg(if cfg!(target_os = "macos") {
                    theme.splash_sidebar_bg()
                } else {
                    theme.bg_elevated
                })
                .text_color(theme.text_primary)
                .font_family(metor_gpui::font_family(cx))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(STARTUP_SIDEBAR_WIDTH))
                        .right_0()
                        .bg(theme.bg_elevated),
                )
                .child(panel)
                .when_some(self.storage_picker.clone(), |root, picker| {
                    root.child(picker)
                });
            // Consumer overlays mount last so they draw over the whole screen,
            // matching where `AppRoot` puts them.
            let root = self
                .overlays
                .iter()
                .fold(root, |root, view| root.child(view.clone()));
            return crate::window_controls::client_side_decorations(root, false, window, cx)
                .into_any_element();
        }

        let centered = div()
            .id("connection-picker-overlay")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(70.0))
            .child(panel)
            .when_some(self.storage_picker.clone(), |overlay, picker| {
                overlay.child(picker)
            })
            .shadow_sm();

        deferred(centered).with_priority(1).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn typing_in_the_search_inserts_each_key_once(cx: &mut gpui::TestAppContext) {
        let store = cx.update(|cx| {
            cx.set_global(metor_gpui::ActiveTheme(std::sync::Arc::new(
                metor_gpui::DARK.clone(),
            )));
            cx.set_global(crate::config::PanelConfig::default());
            cx.set_global(metor_gpui::UiSettings {
                font_family: "monospace".into(),
                ..Default::default()
            });
            crate::PanelApp::choose_session().prepare_connections(false, cx)
        });
        let (picker, cx) = cx.add_window_view(|_, cx| ConnectionPicker::new(store, None, true, cx));
        cx.update(|window, cx| picker.focus_handle(cx).focus(window, cx));
        cx.run_until_parked();

        cx.simulate_keystrokes("a b c");
        cx.update(|_, cx| assert_eq!(picker.read(cx).search.text, "abc"));

        picker.update(cx, |picker, cx| {
            picker.search.clear();
            picker.phase = Phase::ManualAddress { error: None };
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("a b c");
        cx.update(|_, cx| assert_eq!(picker.read(cx).search.text, "abc"));
    }

    /// Starting a session from inside the app, the storage choice opens
    /// over the dialog, and picking in it leaves the dialog up.
    #[gpui::test]
    fn the_in_app_storage_choice_opens_over_the_dialog(cx: &mut gpui::TestAppContext) {
        let store = cx.update(|cx| {
            cx.set_global(metor_gpui::ActiveTheme(std::sync::Arc::new(
                metor_gpui::DARK.clone(),
            )));
            cx.set_global(crate::config::PanelConfig::default());
            cx.set_global(metor_gpui::UiSettings {
                font_family: "monospace".into(),
                ..Default::default()
            });
            crate::inspector::palette::ItemRegistry::init(cx);
            crate::PanelApp::choose_session().prepare_connections(false, cx)
        });
        let (picker, cx) = cx.add_window_view(|_, cx| {
            ConnectionPicker::for_new_session(store, gpui::WeakEntity::new_invalid(), cx)
        });
        cx.update(|window, cx| picker.focus_handle(cx).focus(window, cx));
        cx.run_until_parked();
        cx.refresh().unwrap();

        let location = cx.debug_bounds("db-write-location").unwrap().center();
        cx.simulate_click(location, Default::default());
        cx.run_until_parked();
        cx.refresh().unwrap();
        let menu = cx.update(|_, cx| picker.read(cx).storage_picker.clone());
        let menu = menu.expect("the storage choice opens");
        assert!(cx.update(|_, cx| !menu.read(cx).dismissed), "and draws");

        // Its first row, "Temporary", lies below the button.
        cx.simulate_click(
            gpui::point(location.x, location.y + px(44.0)),
            Default::default(),
        );
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(!picker.read(cx).dismissed, "the dialog stays up");
            assert!(menu.read(cx).dismissed, "the choice closes");
        });
    }
}
