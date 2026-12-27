//! The unified inspector: command palette and right-click property editor.
//!
//! The inspector is a row-list backed by a page stack. Any action that needs
//! to "drill into" another view pushes a new page instead of opening a
//! separate window, giving the palette and the property inspector a single
//! implementation and a consistent keyboard model. [`InspectorMode`]
//! controls whether the panel anchors to a point or centers in the window.

// Rows hold their callbacks as `Arc<dyn Fn>`, which clones into each
// element's handlers; gpui is single-threaded, so the closures needn't be
// `Send` or `Sync`.
#![allow(clippy::arc_with_non_send_sync)]

use std::ops::Range;

use gpui::{
    Anchor, AnimationExt, AnyElement, AnyView, App, Axis, Bounds, Context, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, Pixels, Point, Render, ScrollStrategy, SharedString, Size,
    UniformListScrollHandle, Window, anchored, canvas, deferred, div, prelude::*, px, uniform_list,
};

pub mod drag_paint;
#[cfg(test)]
mod motion_tests;
pub mod rows;
pub mod scrubber;
pub mod value_box;

use crate::theme;
use crate::{Fade, motion};
use crate::{Scrollbar, TextAlign, TextFieldHost};
use rows::{InspectorRow, PreviewSpec, ROW_HEIGHT, RowAction, TextField, tag_pill};

/// Horizontal padding inside a row, both sides together.
const ROW_PADDING: Pixels = px(24.0);
/// What a row needs beyond its label: padding, and room for a chevron or a
/// short summary.
const ROW_CHROME: Pixels = px(72.0);
const ANCHORED_MIN_WIDTH: Pixels = px(280.0);
const ANCHORED_MAX_WIDTH: Pixels = px(480.0);
const CENTERED_WIDTH: Pixels = px(500.0);

/// Graphical draft edits feed the same query field used by text completion.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(no_json)]
pub struct EditInspectorQuery {
    pub text: String,
}

/// Activate the selected row as Enter would. A row's value box stops the
/// mouse-down that would activate the row, since the press may become a
/// drag, and dispatches this instead when the press is released as a click.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(no_json)]
pub struct ActivateSelectedRow;

/// Where the inspector draws itself relative to the window.
#[derive(Clone, Copy)]
pub enum InspectorMode {
    /// Snap the panel to a window point, used for right-click menus.
    Anchored(Point<Pixels>),
    /// Float near the top-center, used for the command palette.
    Centered,
    /// Draw as a plain child of a host view rather than a floating overlay:
    /// no anchoring, no deferred layer, no dismiss-on-outside-click. The
    /// host sizes the surrounding column and polls
    /// [`dismissed`](Inspector::dismissed) the way the window root does.
    /// Lets a dialog embed a row form and inherit the whole keyboard model —
    /// page stack, breadcrumbs, search, inline edit — instead of
    /// reimplementing it.
    Inline,
}

/// Rebuilds an inspector's root page when what it lists has changed:
/// `Some` replaces the rows, `None` keeps them. Asked on every render, so it
/// must be cheap when nothing moved.
pub type LiveRows = Box<dyn FnMut(&mut App) -> Option<Vec<Box<dyn InspectorRow>>>>;

/// What a single inspector page renders.
///
/// `Rows` is the standard fuzzy-searchable list. `View` embeds an arbitrary
/// gpui view (e.g. a transient plot), reusing the inspector's overlay chrome
/// — anchored/centered placement, click-outside dismiss, page stack, focus
/// restoration — without forcing the content into the row model.
enum InspectorPageKind {
    Rows(Vec<Box<dyn InspectorRow>>),
    View { view: AnyView, size: Size<Pixels> },
}

struct InspectorPage {
    kind: InspectorPageKind,
    label: Option<SharedString>,
    /// The query and selection this page had when a deeper page was pushed
    /// over it. Popping back restores them, so drilling into one search
    /// result and returning lands on the same results — picking several
    /// similarly named components shouldn't mean retyping the filter each
    /// time.
    resume: Option<(String, usize)>,
}

/// How far a page's rows travel as they slide in.
const PAGE_SLIDE: f32 = 24.0;

/// Row-list panel with page-stack navigation, fuzzy search, and inline
/// editing. Rendered as either an anchored popup or a centered overlay
/// depending on [`InspectorMode`].
pub struct Inspector {
    pages: Vec<InspectorPage>,
    live_rows: Option<LiveRows>,
    mode: InspectorMode,
    /// A docked inspector never closes: dismissing returns to the root page.
    /// See [`Inspector::set_persistent`].
    persistent: bool,
    focus_handle: FocusHandle,
    parent_focus: Option<FocusHandle>,
    /// Set once the inspector closes; the host polls it to drop the entity.
    pub dismissed: bool,
    fade: Fade,
    exit_complete: bool,
    search: TextField,
    /// What a provider row made of the current query, when one did. Shown in
    /// place of the page's fuzzy-filtered rows and re-asked on every query
    /// change; owned here because the page's own rows stay untouched behind
    /// it. See [`InspectorRow::query_rows`].
    query_rows: Option<Vec<Box<dyn InspectorRow>>>,
    query_revision: u64,
    selected_index: usize,
    editing: Option<EditState>,
    /// Where the panel was last painted, border included. A closing panel stays there.
    panel_bounds: Option<Bounds<Pixels>>,
    /// The highest an anchored panel has sat. The window's edge pushes a tall panel up, and it
    /// stays up as its results narrow rather than dropping back from under the search field.
    pinned_top: Option<Pixels>,
    /// The widest an anchored page has needed, with the page turn it belongs to, so the panel
    /// keeps its width as results narrow.
    page_width: (usize, Pixels),
    /// Where the pointer last moved to. A row scrolling under a resting pointer is not the user
    /// choosing it.
    pointer: Option<Point<Pixels>>,
    accessory: Option<rows::AccessorySpec>,
    accessory_expanded: bool,
    scroll_handle: UniformListScrollHandle,
    /// How many times the page has changed, which keys the slide each change
    /// starts, and which way the latest went: `1.0` into a page (it comes
    /// from the right), `-1.0` back out (from the left).
    page_turns: usize,
    turn_direction: f32,
    /// `false` for hover-style previews. Suppresses both keyboard focus
    /// capture and the full-window occluding overlay used for
    /// click-outside dismissal — together those keep the underlying
    /// surface fully interactive while the preview is up.
    dismiss_on_outside_click: bool,
    /// A completion list under a host's own field: no search of its own,
    /// and never focused, so typing stays in the host. See
    /// [`Inspector::set_completion`].
    completion: bool,
}

impl TextFieldHost for Inspector {
    fn text_field(&mut self) -> Option<&mut TextField> {
        match &mut self.editing {
            Some(edit) => Some(&mut edit.field),
            None => Some(&mut self.search),
        }
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_none() {
            self.query_edited(cx);
            self.select_first();
        }
    }
}

struct EditState {
    row_index: usize,
    field: TextField,
    on_commit: Option<Box<dyn FnOnce(String, &mut Window, &mut App)>>,
}

impl Inspector {
    /// An inspector listing `rows` on its root page, drawn as `mode` says.
    ///
    /// A row may seed the search field ([`InspectorRow::initial_query`]); the
    /// selection starts on the first row that is not a header.
    pub fn new(
        rows: Vec<Box<dyn InspectorRow>>,
        mode: InspectorMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::from_page(
            InspectorPage {
                kind: InspectorPageKind::Rows(rows),
                label: None,
                resume: None,
            },
            mode,
            cx,
        );
        this.seed_query(cx);
        this.selected_index = this.first_selectable_index();
        this
    }

    /// Open the inspector on a view-hosting page rather than a row list.
    /// The spec's `size` is the preferred panel size; the inspector
    /// forwards it to the embedded view's container.
    pub fn with_view(spec: PreviewSpec, mode: InspectorMode, cx: &mut Context<Self>) -> Self {
        Self::from_page(
            InspectorPage {
                kind: InspectorPageKind::View {
                    view: spec.view,
                    size: spec.size,
                },
                label: Some(spec.label),
                resume: None,
            },
            mode,
            cx,
        )
    }

    fn from_page(page: InspectorPage, mode: InspectorMode, cx: &mut Context<Self>) -> Self {
        Self {
            pages: vec![page],
            live_rows: None,
            mode,
            persistent: false,
            focus_handle: cx.focus_handle(),
            parent_focus: None,
            dismissed: false,
            fade: Fade::entrance(match mode {
                InspectorMode::Centered => motion::PALETTE_ENTER,
                InspectorMode::Anchored(_) => motion::MENU_ENTER,
                InspectorMode::Inline => std::time::Duration::ZERO,
            }),
            exit_complete: false,
            search: TextField::new("Search...", cx),
            query_rows: None,
            query_revision: 0,
            selected_index: 0,
            editing: None,
            panel_bounds: None,
            pinned_top: None,
            page_width: (0, px(0.0)),
            pointer: None,
            accessory: None,
            accessory_expanded: matches!(mode, InspectorMode::Centered),
            scroll_handle: UniformListScrollHandle::new(),
            page_turns: 0,
            turn_direction: 1.0,
            dismiss_on_outside_click: true,
            completion: false,
        }
    }

    /// Keep the root page in step with `source`. The selection follows its
    /// row by identity across rebuilds.
    pub fn follow(&mut self, source: LiveRows) {
        self.live_rows = Some(source);
    }

    /// Make this an inspector that lives in a pane rather than over one:
    /// commands and escape return to the root page instead of closing it,
    /// the row list fills the host's height, and an accessory stays open.
    /// Only meaningful with [`InspectorMode::Inline`].
    pub fn set_persistent(&mut self) {
        self.persistent = true;
        self.accessory_expanded = true;
    }

    fn refresh_live_rows(&mut self, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        let Some(source) = &mut self.live_rows else {
            return;
        };
        let Some(rows) = source(cx) else {
            return;
        };
        let selected = self
            .filtered_indices()
            .get(self.selected_index)
            .and_then(|&index| self.current_rows()?.get(index))
            .map(|row| row.identity());
        self.pages[0].kind = InspectorPageKind::Rows(rows);
        if self.pages.len() == 1 {
            self.refresh_query_rows(cx);
            self.selected_index = selected
                .and_then(|key| {
                    self.filtered_indices()
                        .iter()
                        .position(|&index| self.current_rows().unwrap()[index].identity() == key)
                })
                .unwrap_or_else(|| self.first_selectable_index());
        }
    }

    /// Give focus to `handle` when the inspector closes with focus inside it,
    /// rather than leaving the window without a focused element.
    pub fn set_parent_focus(&mut self, handle: FocusHandle) {
        self.parent_focus = Some(handle);
    }

    /// Sets what the search shows while empty, for a menu whose rows don't
    /// say. A page change sets it again from that page's rows.
    pub fn set_placeholder(&mut self, text: &str) {
        self.search.set_placeholder(text);
    }

    /// Make the inspector a passive overlay: no focus capture, no
    /// click-outside dismissal. The caller becomes responsible for the
    /// lifecycle (typically dropping the entity on some external signal).
    pub fn set_passive(&mut self) {
        self.dismiss_on_outside_click = false;
        self.fade = Fade::settled(1.0);
    }

    /// Make the inspector a completion list for a field the host owns, as a
    /// search bar's suggestions: passive, with no search field, and a click
    /// on a row activates it without taking focus from the host's field.
    /// The host forwards the keys it wants the list to have (arrows,
    /// Escape) to [`handle_key_down`](Self::handle_key_down), accepts with
    /// [`confirm_selected`](Self::confirm_selected), and changes the rows
    /// with [`follow`](Self::follow).
    pub fn set_completion(&mut self) {
        self.set_passive();
        self.completion = true;
    }

    /// Activate the selected row, as Enter would.
    pub fn confirm_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm(window, cx);
        cx.notify();
    }

    /// The label of the row the keyboard selection is on.
    pub fn selected_label(&self) -> Option<&str> {
        let index = *self.filtered_indices().get(self.selected_index)?;
        self.current_rows()?.get(index).map(|row| row.label())
    }

    /// Labels of the rows the panel shows, in order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn visible_labels(&self) -> Vec<String> {
        let rows = self.current_rows().unwrap_or_default();
        self.filtered_indices()
            .into_iter()
            .map(|ix| rows[ix].label().to_string())
            .collect()
    }

    /// Activate the `nth` visible row labelled `label`, as a click would.
    #[cfg(any(test, feature = "test-support"))]
    pub fn activate_label(
        &mut self,
        label: &str,
        nth: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.current_rows().unwrap_or_default();
        let ix = self
            .filtered_indices()
            .into_iter()
            .filter(|&ix| rows[ix].label() == label)
            .nth(nth)
            .unwrap_or_else(|| panic!("no row {label:?}"));
        self.activate_row(ix, window, cx);
    }

    /// The search field, to set its text and cursor without the side effects
    /// of typing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn search_field_mut(&mut self) -> &mut TextField {
        &mut self.search
    }

    /// Put the keyboard selection on the row at visible position `index`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn select(&mut self, index: usize) {
        self.selected_index = index;
    }

    /// The row the keyboard selection is on.
    #[cfg(any(test, feature = "test-support"))]
    pub fn selected_row(&self) -> Option<&dyn InspectorRow> {
        let index = *self.filtered_indices().get(self.selected_index)?;
        self.current_rows()?.get(index).map(|row| row.as_ref())
    }

    /// The search text: the fuzzy filter, or a provider page's query.
    pub fn query(&self) -> &str {
        &self.search.text
    }

    /// Replace the search text with `text`, cursor at its end, as if the user
    /// had typed it: providers see the edit and the selection starts over.
    pub fn set_query(&mut self, text: impl Into<String>, cx: &mut App) {
        self.search.set_text(text);
        self.search.cursor = self.search.text.len();
        self.search.mark = self.search.cursor;
        self.query_edited(cx);
        self.select_first();
    }

    /// The companion view the current page shows, if it has one.
    pub fn accessory(&self) -> Option<&rows::AccessorySpec> {
        self.accessory.as_ref()
    }

    /// Where the panel was last painted, in window coordinates.
    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.panel_bounds
    }

    fn current_page(&self) -> &InspectorPage {
        self.pages.last().expect("page stack must never be empty")
    }

    /// Close the inspector, fading it out when motion allows, and hand focus
    /// back to the parent. A persistent inspector returns to its root page
    /// instead.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        if self.persistent {
            self.editing = None;
            while self.pop_page(cx) {}
            return;
        }
        self.dismissed = true;
        self.fade.exit(match self.mode {
            InspectorMode::Centered => motion::PALETTE_EXIT,
            _ => motion::MENU_EXIT,
        });
        let can_fade = self.dismiss_on_outside_click
            && !matches!(self.mode, InspectorMode::Inline)
            && self.accessory.is_none()
            && self.current_rows().is_some();
        if !can_fade || !motion::enabled(cx) {
            self.fade.finish();
        }
        if self.focus_handle.contains_focused(window, cx) {
            if let Some(parent) = &self.parent_focus {
                parent.focus(window, cx);
            } else {
                window.blur(cx);
            }
        }
        cx.notify();
    }

    fn push_page(
        &mut self,
        outgoing_label: Option<SharedString>,
        incoming_label: Option<SharedString>,
        kind: InspectorPageKind,
        cx: &mut Context<Self>,
    ) {
        // The outgoing page's label becomes a breadcrumb pill above the search box.
        if let Some(current) = self.pages.last_mut() {
            if current.label.is_none() {
                current.label = outgoing_label;
            }
            current.resume = Some((self.search.text.clone(), self.selected_index));
        }
        self.pages.push(InspectorPage {
            kind,
            label: incoming_label,
            resume: None,
        });
        self.page_turns += 1;
        self.turn_direction = 1.0;
        self.search.clear();
        self.query_rows = None;
        self.seed_query(cx);
        self.select_first();
        cx.notify();
    }

    /// Pop back until the page at stack index `page` is on top.
    pub fn return_to_page(&mut self, page: usize, cx: &mut Context<Self>) {
        while self.pages.len() > page + 1 && self.pop_page(cx) {}
    }

    fn pop_page(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pages.len() > 1 {
            self.pages.pop();
            self.page_turns += 1;
            self.turn_direction = -1.0;
            let resume = self.pages.last_mut().and_then(|current| {
                current.label = None;
                current.resume.take()
            });
            self.search.clear();
            self.query_rows = None;
            self.seed_query(cx);
            self.select_first();
            if let Some((query, selected)) = resume {
                if !query.is_empty() {
                    self.search.set_text(query);
                    self.search.cursor = self.search.text.len();
                    self.search.mark = self.search.cursor;
                    self.refresh_query_rows(cx);
                }
                let visible = self.filtered_indices();
                if selected < visible.len() && !self.is_header_at(&visible, selected) {
                    self.selected_index = selected;
                    self.scroll_handle
                        .scroll_to_item(selected, ScrollStrategy::Bottom);
                }
            }
            cx.notify();
            true
        } else {
            false
        }
    }

    /// The rows the panel currently shows: a provider's take on the query
    /// when there is one, the page's own rows otherwise.
    fn current_rows(&self) -> Option<&[Box<dyn InspectorRow>]> {
        if let Some(rows) = &self.query_rows {
            return Some(rows.as_slice());
        }
        match &self.current_page().kind {
            InspectorPageKind::Rows(rows) => Some(rows.as_slice()),
            InspectorPageKind::View { .. } => None,
        }
    }

    /// Initialize the page's search placeholder and query, then compute its rows.
    fn seed_query(&mut self, cx: &mut App) {
        let placeholder = match &self.current_page().kind {
            InspectorPageKind::Rows(rows) => rows.iter().find_map(|r| r.query_placeholder()),
            _ => None,
        }
        .unwrap_or("Search...")
        .to_string();
        self.search.set_placeholder(&placeholder);
        if let InspectorPageKind::Rows(rows) = &self.current_page().kind
            && let Some(query) = rows.iter().find_map(|row| row.initial_query())
        {
            self.search.set_text(query);
            self.search.cursor = self.search.text.len();
            self.search.mark = self.search.cursor;
        }
        self.refresh_query_rows(cx);
    }

    fn query_edited(&mut self, cx: &mut App) {
        if let InspectorPageKind::Rows(rows) = &self.current_page().kind {
            for row in rows {
                row.query_edited(&self.search.text, cx);
            }
        }
        self.refresh_query_rows(cx);
    }

    /// The first provider that answers supplies the rows, including for an empty
    /// query. If no provider answers, the inspector uses the page's own rows.
    fn refresh_query_rows(&mut self, cx: &mut App) {
        self.query_rows = None;
        let query = self.search.text.clone();
        let cursor = self.search.cursor;
        let computed = match &self.current_page().kind {
            InspectorPageKind::Rows(rows) => rows
                .iter()
                .find_map(|row| row.query_rows(&query, cursor, cx)),
            InspectorPageKind::View { .. } => None,
        };
        self.query_rows = computed;
    }

    fn filtered_indices(&self) -> Vec<usize> {
        let Some(rows) = self.current_rows() else {
            return Vec::new();
        };
        let filter = &self.search.text;
        // A provider's rows are already the answer to the query — fuzzy
        // re-filtering them against expression text would drop candidates
        // whose labels don't happen to resemble the whole expression.
        if filter.is_empty() || self.query_rows.is_some() {
            return (0..rows.len()).collect();
        }

        use nucleo_matcher::{
            Matcher,
            pattern::{CaseMatching, Normalization, Pattern},
        };

        let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
        let pattern = Pattern::parse(filter, CaseMatching::Ignore, Normalization::Smart);

        let mut scored: Vec<(usize, u32)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                // Section headers describe the unfiltered grouping; once a
                // query is active the results are already narrowed, so a
                // header (possibly now empty) only adds noise.
                if row.is_header() {
                    return None;
                }
                // Search-consuming rows (prompts / filter builders) stay
                // pinned to the bottom so the query-as-input affordance
                // is always reachable, even when the query doesn't
                // fuzzy-match the hint label.
                if row.consumes_search() {
                    return Some((i, 0));
                }
                let mut buf = Vec::new();
                let haystack = nucleo_matcher::Utf32Str::new(row.label(), &mut buf);
                let score = pattern.score(haystack, &mut matcher)?;
                Some((i, score))
            })
            .collect();

        scored.sort_by_key(|a| std::cmp::Reverse(a.1));
        scored.into_iter().map(|(i, _)| i).collect()
    }

    /// Whether the row at visible position `vis_ix` is a non-selectable
    /// section header. `filtered` is passed in so callers that already hold
    /// the index list don't recompute it.
    /// Move the keyboard selection one selectable row down (or up), skipping
    /// headers, and scroll it into view from the direction of travel.
    fn step_selection(&mut self, down: bool) {
        let filtered = self.filtered_indices();
        let mut i = self.selected_index;
        loop {
            i = match (down, i) {
                (true, i) if i + 1 < filtered.len() => i + 1,
                (false, i) if i > 0 => i - 1,
                _ => return,
            };
            if !self.is_header_at(&filtered, i) {
                self.selected_index = i;
                let strategy = if down {
                    ScrollStrategy::Bottom
                } else {
                    ScrollStrategy::Top
                };
                // The first row brings the header over it back into view.
                let shown = match i == self.first_selectable_index() {
                    true => 0,
                    false => i,
                };
                self.scroll_handle.scroll_to_item(shown, strategy);
                return;
            }
        }
    }

    /// The pointer moved to `position` over the row at visible position `vis_ix`: the selection
    /// goes with it, unless a row is being edited.
    fn point_at(&mut self, vis_ix: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        let moved = self.pointer.replace(position) != Some(position);
        if moved && self.selected_index != vis_ix && self.editing.is_none() && !self.dismissed {
            self.selected_index = vis_ix;
            cx.notify();
        }
    }

    /// Where an anchored panel opens from: `position`, or higher once the window's edge has
    /// pushed it up.
    fn anchor(&self, position: Point<Pixels>) -> Point<Pixels> {
        gpui::point(
            position.x,
            self.pinned_top
                .map_or(position.y, |top| top.min(position.y)),
        )
    }

    fn is_header_at(&self, filtered: &[usize], vis_ix: usize) -> bool {
        let Some(rows) = self.current_rows() else {
            return false;
        };
        filtered
            .get(vis_ix)
            .and_then(|&i| rows.get(i))
            .is_some_and(|r| r.is_header())
    }

    /// First visible position that isn't a section header, so the initial
    /// and post-filter selection lands on an activatable row rather than a
    /// group label.
    fn first_selectable_index(&self) -> usize {
        let filtered = self.filtered_indices();
        (0..filtered.len())
            .find(|&vis_ix| !self.is_header_at(&filtered, vis_ix))
            .unwrap_or(0)
    }

    /// Start a changed list over: the selection on its first row, scrolled to its top.
    fn select_first(&mut self) {
        self.selected_index = self.first_selectable_index();
        let mut scroll = self.scroll_handle.0.borrow_mut();
        scroll.deferred_scroll_to_item = None;
        scroll.base_handle.set_offset(gpui::point(px(0.0), px(0.0)));
    }

    fn current_rows_mut(&mut self) -> Option<&mut [Box<dyn InspectorRow>]> {
        if self.query_rows.is_some() {
            return self.query_rows.as_deref_mut();
        }
        match &mut self.pages.last_mut()?.kind {
            InspectorPageKind::Rows(rows) => Some(rows),
            InspectorPageKind::View { .. } => None,
        }
    }

    fn activate_row(&mut self, row_idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        let search = self.search.text.clone();
        let Some(rows) = self.current_rows_mut() else {
            return;
        };
        let Some(row) = rows.get_mut(row_idx) else {
            return;
        };
        let action = row.activate_with_search(&search, window, cx);
        self.handle_action(action, row_idx, window, cx);
    }

    /// Tab on the selected row: insert instead of commit.
    fn insert_row(&mut self, row_idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.search.text.clone();
        let Some(rows) = self.current_rows_mut() else {
            return;
        };
        let Some(row) = rows.get_mut(row_idx) else {
            return;
        };
        let action = row.insert(&search, window, cx);
        self.handle_action(action, row_idx, window, cx);
    }

    fn handle_action(
        &mut self,
        action: RowAction,
        row_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            RowAction::Handled => {
                cx.notify();
            }
            RowAction::Cascade(child_rows) => {
                let outgoing = self
                    .current_rows()
                    .and_then(|rows| rows.get(row_idx))
                    .map(|r| SharedString::from(r.label().to_string()));
                self.push_page(outgoing, None, InspectorPageKind::Rows(child_rows), cx);
            }
            RowAction::CascadeWith { rows, query } => {
                let outgoing = self
                    .current_rows()
                    .and_then(|rows| rows.get(row_idx))
                    .map(|r| SharedString::from(r.label().to_string()));
                self.push_page(outgoing, None, InspectorPageKind::Rows(rows), cx);
                self.search.set_text(query);
                self.refresh_query_rows(cx);
                self.select_first();
                cx.notify();
            }
            RowAction::CascadeView(spec) => {
                let outgoing = self
                    .current_rows()
                    .and_then(|rows| rows.get(row_idx))
                    .map(|r| SharedString::from(r.label().to_string()));
                self.push_page(
                    outgoing,
                    Some(spec.label),
                    InspectorPageKind::View {
                        view: spec.view,
                        size: spec.size,
                    },
                    cx,
                );
            }
            RowAction::Pop => {
                self.pop_page(cx);
            }
            RowAction::Dismiss => {
                self.dismiss(window, cx);
            }
            RowAction::ReplaceQuery { text, cursor } => {
                self.search.text = text;
                self.search.cursor = cursor.min(self.search.text.len());
                self.search.mark = self.search.cursor;
                self.query_edited(cx);
                self.select_first();
                cx.notify();
            }
            RowAction::StartEdit {
                current_text,
                on_commit,
            } => {
                let mut edit_field = TextField::new("", cx);
                edit_field.text = current_text;
                edit_field.cursor = edit_field.text.len();
                edit_field.mark = edit_field.cursor;
                edit_field.set_align(TextAlign::Right);
                self.editing = Some(EditState {
                    row_index: row_idx,
                    field: edit_field,
                    on_commit: Some(on_commit),
                });
                cx.notify();
            }
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let indices = self.filtered_indices();
        let Some(&row_idx) = indices.get(self.selected_index) else {
            return;
        };
        if self.is_header_at(&indices, self.selected_index) {
            return;
        }
        self.activate_row(row_idx, window, cx);
    }

    fn commit_edit(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(mut edit) = self.editing.take()
            && let Some(on_commit) = edit.on_commit.take()
        {
            on_commit(edit.field.text.clone(), window, cx);
        }
    }

    /// Handle a key press the way the panel's own key listener does: editing,
    /// navigation, the search field and the accessory's shortcuts.
    pub fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.alt && key == "t" {
            if let Some(accessory) = &self.accessory {
                accessory.focus.focus(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.alt && key == "e" && self.accessory.is_some() {
            self.accessory_expanded = !self.accessory_expanded;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // View pages only respond to navigation keys; everything else is
        // ignored so it can propagate to the embedded view's focus tree.
        if matches!(self.current_page().kind, InspectorPageKind::View { .. }) {
            match key {
                "escape" => {
                    if !self.pop_page(cx) {
                        self.dismiss(window, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                "backspace" if self.pages.len() > 1 => {
                    self.pop_page(cx);
                }
                _ => {}
            }
            return;
        }

        if self.editing.is_some() {
            match key {
                "escape" => {
                    self.editing = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" | "return" => {
                    self.commit_edit(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {
                    if let Some(edit) = &mut self.editing
                        && edit.field.handle_key_down(event, cx)
                    {
                        // Or the platform inserts the key's text again.
                        cx.stop_propagation();
                    }
                    cx.notify();
                    return;
                }
            }
        }

        match key {
            "escape" => {
                if !self.pop_page(cx) {
                    self.dismiss(window, cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            "backspace" => {
                if self.search.text.is_empty() && self.pages.len() > 1 {
                    self.pop_page(cx);
                    cx.stop_propagation();
                    return;
                }
            }
            "up" | "down" => {
                self.step_selection(key == "down");
                cx.stop_propagation();
                cx.notify();
                return;
            }
            "left" | "right" if self.search.text.is_empty() => {
                let direction = if key == "right" { 1.0 } else { -1.0 };
                let fine = event.keystroke.modifiers.shift;
                let indices = self.filtered_indices();
                if let Some(&row_idx) = indices.get(self.selected_index)
                    && let Some(row) = self
                        .current_rows_mut()
                        .and_then(|rows| rows.get_mut(row_idx))
                    && row.nudge(direction, fine, window, cx)
                {
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
            }
            "enter" | "return" => {
                self.confirm(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            "tab" => {
                let filtered = self.filtered_indices();
                if let Some(&row_idx) = filtered.get(self.selected_index)
                    && !self.is_header_at(&filtered, self.selected_index)
                {
                    self.insert_row(row_idx, window, cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            _ => {}
        }

        let previous = self.search.text.clone();
        if self.search.handle_key_down(event, cx) {
            // Or the platform inserts the key's text again.
            cx.stop_propagation();
            if self.search.text != previous {
                self.query_edited(cx);
                self.select_first();
            } else if self.query_rows.is_some() {
                // A provider's rows may depend on where the cursor is.
                self.refresh_query_rows(cx);
                self.select_first();
            }
        }
    }

    fn render_input_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            // The rows' own padding, so the query lines up with their labels.
            .px(ROW_PADDING / 2.0)
            .py(px(4.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .text_size(px(12.0));

        // The trail is context, the field is the point: only the nearest two
        // crumbs show, each capped, and anything before them folds into one
        // ellipsis so the field always keeps its room.
        // Clicking a crumb returns to its page; the ellipsis stands for
        // several and goes nowhere.
        let crumbs: Vec<(usize, &SharedString)> = self.pages[..self.pages.len().saturating_sub(1)]
            .iter()
            .enumerate()
            .filter_map(|(ix, page)| Some((ix, page.label.as_ref()?)))
            .collect();
        let shown = crumbs.len().min(2);
        let mut labels: Vec<(Option<usize>, SharedString)> = Vec::with_capacity(shown + 1);
        if crumbs.len() > shown {
            labels.push((None, SharedString::new_static("…")));
        }
        labels.extend(
            crumbs[crumbs.len() - shown..]
                .iter()
                .map(|(ix, label)| (Some(*ix), (*label).clone())),
        );
        for (page, label) in labels {
            let pill = div()
                .id(("inspector-crumb", page.unwrap_or(usize::MAX)))
                .flex_none()
                .max_w(px(140.0))
                .truncate()
                .px(px(6.0))
                .py(px(1.0))
                .mr(px(4.0))
                .bg(theme.pill_bg)
                .border_1()
                .border_color(theme.pill_border)
                .rounded(px(3.0))
                .text_size(px(10.0))
                .text_color(theme.text_secondary)
                .child(label);
            bar = bar.child(match page {
                Some(page) if !self.dismissed => pill
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme.text_primary))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.return_to_page(page, cx);
                        }),
                    ),
                _ => pill,
            });
        }

        let search = if self.editing.is_none() {
            self.search
                .input_element(&self.focus_handle, cx.entity().downgrade())
                .into_any_element()
        } else {
            self.search.element().into_any_element()
        };
        bar = bar.child(div().flex_1().min_w(px(60.0)).child(search));
        if self.accessory.is_some() {
            bar = bar.child(
                div()
                    .id("time-preview-size")
                    .px(px(4.0))
                    .cursor_pointer()
                    .child(
                        if self.accessory_expanded {
                            crate::Icon::ChevronUp
                        } else {
                            crate::Icon::ChevronDown
                        }
                        .svg(12.0, theme.text_secondary),
                    )
                    .tooltip(|_, cx| {
                        crate::TooltipText::build(
                            "Expand/collapse the panel below (Alt-E); focus it (Alt-T)".into(),
                            cx,
                        )
                    })
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.accessory_expanded = !this.accessory_expanded;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            );
        }

        bar
    }

    fn render_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = theme(cx);

        // It fills the panel inside its border, so the border is added back. A closing panel is
        // drawn at the bounds it had, and measuring it again would walk it inward each frame.
        let view = cx.entity().clone();
        let border = match self.mode {
            InspectorMode::Inline => px(0.0),
            _ => px(1.0),
        };
        let bounds_tracker = canvas(
            move |bounds, _window, cx| {
                view.update(cx, |this, _| {
                    if this.dismissed {
                        return;
                    }
                    let bounds = bounds.dilate(border);
                    this.panel_bounds = Some(bounds);
                    let top = bounds.origin.y;
                    this.pinned_top = Some(this.pinned_top.map_or(top, |pinned| pinned.min(top)));
                });
            },
            |_, _, _, _| {},
        )
        .top_0()
        .left_0()
        .size_full()
        .absolute();

        let frame = div()
            .relative()
            .flex()
            .flex_col()
            .id("inspector-panel")
            // Names this subtree so a leader keybinding gated on `!Inspector`
            // is suppressed while the search field has focus.
            .when(!self.dismissed && !self.completion, |frame| {
                frame
                    .key_context("Inspector TextInput")
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.handle_key_down(event, window, cx);
                        cx.notify();
                    }))
            })
            .border_1()
            .border_color(theme.border_primary)
            .rounded(px(6.0))
            // Floating — the palette and context menus — it frosts what it
            // covers; placed inline in a host's tree, there's nothing under
            // it worth showing.
            .map(|frame| match self.mode {
                InspectorMode::Inline => frame.bg(theme.bg_elevated),
                InspectorMode::Anchored(_) | InspectorMode::Centered => frame
                    .bg(theme.surface_bg())
                    .backdrop_blur(crate::SURFACE_BLUR)
                    .shadow_sm(),
            })
            .child(bounds_tracker);

        let panel = match &self.current_page().kind {
            InspectorPageKind::Rows(_) => self.render_rows_panel(frame, window, cx),
            InspectorPageKind::View { view, size } => {
                let view = view.clone();
                let size = *size;
                self.render_view_panel(frame, view, size, cx)
            }
        };
        let mut group = div()
            .id("inspector-group")
            .flex()
            .flex_col()
            .when(self.persistent, |group| group.size_full())
            .when(!self.dismissed, |group| {
                group
                    .on_action(cx.listener(|this, _: &ActivateSelectedRow, window, cx| {
                        this.confirm(window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_action(cx.listener(|this, action: &EditInspectorQuery, _, cx| {
                        this.set_query(action.text.clone(), cx);
                        cx.stop_propagation();
                        cx.notify();
                    }))
            })
            .child(panel);
        if matches!(self.mode, InspectorMode::Anchored(_)) && self.accessory.is_some() {
            group = group
                .child(div().h(px(6.0)))
                .child(self.render_accessory(cx));
        }
        group
    }

    fn render_accessory(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = theme(cx);
        let height = if self.accessory_expanded { 112.0 } else { 31.0 };
        div()
            .id("inspector-accessory")
            .relative()
            .w_full()
            .h(px(height))
            .flex_shrink_0()
            .bg(theme.surface_bg())
            .backdrop_blur(crate::SURFACE_BLUR)
            .border_1()
            .border_color(theme.border_primary)
            .rounded(px(4.0))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    this.focus_handle.focus(window, cx);
                    cx.stop_propagation();
                } else {
                    this.handle_key_down(event, window, cx);
                }
            }))
            .children(self.accessory.as_ref().map(|a| a.view.clone()))
    }

    fn render_rows_panel(
        &mut self,
        frame: gpui::Stateful<gpui::Div>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = theme(cx);
        let indices = self.filtered_indices();

        // An anchored panel is sized to what it lists, within reason: a
        // component's path is often longer than a fixed menu, and cutting
        // it off hides exactly the part that names it. Rows are told the
        // room that leaves so what still does not fit elides from the front.
        let width = match self.mode {
            InspectorMode::Anchored(_) => {
                let rows = self.current_rows().unwrap_or_default();
                let widest = indices
                    .iter()
                    .take(200)
                    .map(|&i| {
                        rows::measure(rows[i].label(), rows::LABEL_SIZE, window)
                            + rows[i].trailing_width(window)
                    })
                    .fold(px(0.0), Pixels::max);
                let (turn, page) = self.page_width;
                let widest = match turn == self.page_turns {
                    true => widest.max(page),
                    false => widest,
                };
                self.page_width = (self.page_turns, widest);
                Some(if self.accessory.is_some() {
                    ANCHORED_MAX_WIDTH
                } else {
                    (widest + ROW_CHROME).clamp(ANCHORED_MIN_WIDTH, ANCHORED_MAX_WIDTH)
                })
            }
            InspectorMode::Centered => Some(CENTERED_WIDTH),
            InspectorMode::Inline => None,
        };
        let width = if self.dismissed {
            self.panel_bounds.map(|bounds| bounds.size.width).or(width)
        } else {
            width
        };
        cx.set_global(rows::LabelFit {
            row_width: width.map(|w| w - ROW_PADDING),
        });

        let items_element: AnyElement = if indices.is_empty() {
            div()
                .px(px(12.0))
                .py(px(6.0))
                .text_size(px(12.0))
                .text_color(theme.text_tertiary)
                .child(SharedString::new_static("No results"))
                .into_any_element()
        } else {
            let count = indices.len();
            let scroll_handle = self.scroll_handle.clone();
            let accessory_height = if self.accessory.is_some() {
                if self.accessory_expanded { 118.0 } else { 37.0 }
            } else {
                0.0
            };
            let max_items_h = (f32::from(window.viewport_size().height) - 120.0 - accessory_height)
                .clamp(56.0, 360.0);
            let items_h = if self.accessory.is_some() {
                max_items_h.min(280.0)
            } else {
                (count as f32 * ROW_HEIGHT).min(max_items_h)
            };
            let persistent = self.persistent;
            if self.dismissed {
                let offset = self.scroll_handle.0.borrow().base_handle.offset().y;
                let first =
                    ((-f32::from(offset) / ROW_HEIGHT).floor().max(0.0) as usize).min(count);
                let end = (first + (items_h / ROW_HEIGHT).ceil() as usize + 1).min(count);
                let passive_rows = rows::with_passive(cx, |cx| {
                    let rows = self.current_rows().unwrap();
                    (first..end)
                        .map(|vis_ix| {
                            let row = rows[indices[vis_ix]].render_row(
                                vis_ix,
                                vis_ix == self.selected_index,
                                window,
                                cx,
                            );
                            div()
                                .absolute()
                                .top(offset + px(vis_ix as f32 * ROW_HEIGHT))
                                .w_full()
                                .h(px(ROW_HEIGHT))
                                .child(row)
                        })
                        .collect::<Vec<_>>()
                });
                div()
                    .relative()
                    .overflow_hidden()
                    .h(px(items_h))
                    .children(passive_rows)
                    .into_any_element()
            } else {
                // In a floating panel the one highlight follows whichever moved last, the pointer
                // or the arrow keys. A docked one keeps its selection as the pointer passes.
                let follows = !matches!(self.mode, InspectorMode::Inline);
                let list = uniform_list(
                    "inspector-items",
                    count,
                    cx.processor(
                        move |this: &mut Self,
                              range: Range<usize>,
                              window: &mut Window,
                              cx: &mut Context<Self>| {
                            let indices = this.filtered_indices();
                            let mut out = Vec::with_capacity(range.len());
                            for vis_ix in range {
                                let row_idx = indices[vis_ix];
                                let selected = vis_ix == this.selected_index;
                                let is_editing = this
                                    .editing
                                    .as_ref()
                                    .is_some_and(|e| e.row_index == row_idx);

                                let Some(rows) = this.current_rows() else {
                                    unreachable!("render_rows_panel is only entered on Rows pages");
                                };

                                let element = if is_editing {
                                    let edit = this.editing.as_ref().unwrap();
                                    rows[row_idx].render_editing(
                                        vis_ix,
                                        selected,
                                        edit.field
                                            .input_element(
                                                &this.focus_handle,
                                                cx.entity().downgrade(),
                                            )
                                            .into_any_element(),
                                        window,
                                        cx,
                                    )
                                } else if rows[row_idx].is_header() {
                                    // Headers are inert: no click-to-select, no
                                    // selection highlight.
                                    rows[row_idx].render_row(vis_ix, selected, window, cx)
                                } else {
                                    let row_element =
                                        rows::with_pointer_selection(follows, cx, |cx| {
                                            this.current_rows().unwrap()[row_idx]
                                                .render_row(vis_ix, selected, window, cx)
                                        });
                                    let row_idx_click = row_idx;
                                    // Select the row and take focus in the
                                    // capture phase, because a value box
                                    // stops the mouse-down from bubbling up
                                    // to the row.
                                    let select = cx.listener(
                                        move |this, e: &gpui::MouseDownEvent, window, cx| {
                                            if e.button == gpui::MouseButton::Left {
                                                this.selected_index = vis_ix;
                                                if !this.completion {
                                                    this.focus_handle.focus(window, cx);
                                                }
                                            }
                                        },
                                    );
                                    div()
                                        .capture_any_mouse_down(select)
                                        .when(follows, |row| {
                                            row.on_mouse_move(cx.listener(
                                                move |this, e: &gpui::MouseMoveEvent, _, cx| {
                                                    this.point_at(vis_ix, e.position, cx);
                                                },
                                            ))
                                        })
                                        .on_mouse_down(
                                            gpui::MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                this.activate_row(row_idx_click, window, cx);
                                            }),
                                        )
                                        .child(row_element)
                                        .into_any_element()
                                };

                                out.push(element);
                            }
                            out
                        },
                    ),
                )
                .track_scroll(&scroll_handle)
                .map(|list| {
                    if persistent {
                        list.size_full()
                    } else {
                        list.h(px(items_h))
                    }
                });
                let bar = Scrollbar::following(
                    "inspector-scrollbar",
                    Axis::Vertical,
                    &self.scroll_handle.0.borrow().base_handle,
                );
                div()
                    .relative()
                    .when(persistent, |items| items.size_full())
                    .child(list)
                    .child(bar)
                    .into_any_element()
            }
        };

        let frame = match (self.mode, width) {
            (InspectorMode::Anchored(_) | InspectorMode::Centered, Some(width)) => frame.w(width),
            // The host's column owns the width; a border and rounding would
            // draw a panel inside a panel, so inline drops both.
            _ => frame.w_full().border_0().rounded(px(0.0)),
        };

        let mut frame = if self.persistent {
            frame.size_full()
        } else {
            frame.max_h(px(540.0))
        }
        .when(!self.completion, |frame| frame.child(self.render_input_bar(cx)));
        if !matches!(self.mode, InspectorMode::Anchored(_)) && self.accessory.is_some() {
            frame = frame.child(self.render_accessory(cx));
        }
        // A page's rows slide in from the side they come from, the search
        // and breadcrumbs staying put. The first page has the panel's own
        // entrance instead, and a closing panel stays where it is.
        let items = div()
            .debug_selector(|| "inspector-page".into())
            .relative()
            .when(self.persistent, |items| items.size_full())
            .child(items_element);
        let items = match self.page_turns > 0 && !self.dismissed && motion::enabled(cx) {
            true => {
                let from = PAGE_SLIDE * self.turn_direction;
                items
                    .with_animation(
                        ("inspector-page", self.page_turns),
                        gpui::Animation::new(motion::PAGE_TURN).with_easing(gpui::ease_out_quint()),
                        move |items, t| items.left(px(from * (1.0 - t))).opacity(t),
                    )
                    .into_any_element()
            }
            false => items.into_any_element(),
        };
        frame.child(
            div()
                .py(px(2.0))
                .overflow_hidden()
                .when(self.persistent, |items| items.flex_1().min_h_0())
                .child(items),
        )
    }

    fn render_view_panel(
        &self,
        frame: gpui::Stateful<gpui::Div>,
        view: AnyView,
        size: Size<Pixels>,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = theme(cx);

        // Breadcrumb pills for parent pages, plus the current page's label
        // as a header (the input bar slot is reused so the chrome matches
        // the rows path).
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .px(ROW_PADDING / 2.0)
            .py(px(4.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .text_size(px(12.0));
        let last_ix = self.pages.len().saturating_sub(1);
        for page in &self.pages[..last_ix] {
            if let Some(label) = &page.label {
                bar = bar.child(div().mr(px(4.0)).child(tag_pill(label.clone(), cx)));
            }
        }
        if let Some(label) = self.current_page().label.clone() {
            bar = bar.child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_primary)
                    .child(label),
            );
        }

        let body = div().w(size.width).h(size.height).child(view);

        frame.w(size.width).child(bar).child(body)
    }
}

impl gpui::EventEmitter<motion::Closed> for Inspector {}

impl Focusable for Inspector {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Inspector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.panel_bounds.is_none() && self.dismiss_on_outside_click {
            crate::tooltip::cover(window, cx);
        }
        let opacity = self.fade.opacity(window, cx);
        if self.dismissed && opacity == 0.0 {
            if !self.exit_complete {
                self.exit_complete = true;
                cx.emit(motion::Closed);
            }
            return div().into_any_element();
        }
        self.refresh_live_rows(cx);
        let revision = match &self.current_page().kind {
            InspectorPageKind::Rows(rows) => {
                rows.iter().map(|r| r.query_revision(cx)).max().unwrap_or(0)
            }
            _ => 0,
        };
        if !self.dismissed && revision != self.query_revision {
            let selected = self
                .current_rows()
                .and_then(|rows| rows.get(self.selected_index))
                .map(|r| r.label().to_string());
            self.refresh_query_rows(cx);
            self.query_revision = revision;
            self.selected_index = selected
                .and_then(|label| self.current_rows()?.iter().position(|r| r.label() == label))
                .unwrap_or_else(|| self.first_selectable_index());
        }
        if !self.dismissed {
            let had = self.accessory.is_some();
            self.accessory = match &self.current_page().kind {
                InspectorPageKind::Rows(rows) => {
                    rows.iter().find_map(|r| r.accessory(&self.search.text, cx))
                }
                _ => None,
            };
            if !had && self.accessory.as_ref().is_some_and(|a| a.expanded) {
                self.accessory_expanded = true;
            }
        }
        let panel = self.render_panel(window, cx);
        if self.dismissed {
            // `panel_bounds` is in window coordinates, so the fading panel is anchored there: an
            // absolute offset would count from wherever the host draws the inspector.
            let bounds = self.panel_bounds.unwrap_or_default();
            return deferred(
                anchored()
                    .position(bounds.origin)
                    .child(div().opacity(opacity).child(panel)),
            )
            .with_priority(1)
            .into_any_element();
        }
        let panel = panel.opacity(opacity);

        // The full-window occluder used for click-outside dismissal also
        // blocks moves to the surface beneath — incompatible with
        // hover-driven previews, which need the source to keep firing.
        let dismiss_on_outside = self.dismiss_on_outside_click;

        match self.mode {
            InspectorMode::Anchored(position) => {
                let position = self.anchor(position);
                let element = if dismiss_on_outside {
                    let panel = panel.on_mouse_down_out(cx.listener(
                        |this, _: &gpui::MouseDownEvent, window, _cx| {
                            if !this.accessory.as_ref().is_some_and(|a| (a.dragging)(_cx)) {
                                this.dismiss(window, _cx);
                            }
                        },
                    ));
                    let anchored_panel = anchored()
                        .position(position)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(8.0))
                        .child(panel);
                    div()
                        .id("inspector-overlay")
                        .occlude()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(anchored_panel)
                        .into_any_element()
                } else {
                    // A completion list covers what is under it, and only that: a click on a
                    // row must not land on the page too.
                    let panel = panel.when(self.completion, |panel| panel.occlude());
                    anchored()
                        .position(position)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(8.0))
                        .child(panel)
                        .into_any_element()
                };
                deferred(element).with_priority(1).into_any_element()
            }
            InspectorMode::Centered => {
                let panel = panel.on_mouse_down_out(cx.listener(
                    |this, _: &gpui::MouseDownEvent, window, _cx| {
                        if !this.accessory.as_ref().is_some_and(|a| (a.dragging)(_cx)) {
                            this.dismiss(window, _cx);
                        }
                    },
                ));
                let centered = div()
                    .id("inspector-centered")
                    .occlude()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(px(80.0))
                    .child(panel);

                deferred(centered).with_priority(1).into_any_element()
            }
            // No overlay at all: the host places the panel in its own tree.
            InspectorMode::Inline => panel.into_any_element(),
        }
    }
}

#[cfg(test)]
mod scrubber_tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use super::*;
    use gpui::{Entity, Modifiers, MouseButton, Point, VisualTestContext};

    use crate::inspector::rows::{InspectorRow, SliderRow, TextRow};

    fn slider(
        value: &Rc<Cell<f64>>,
        (min, max): (f64, f64),
        integer: bool,
    ) -> Box<dyn InspectorRow> {
        let (read, write) = (value.clone(), value.clone());
        Box::new(SliderRow {
            label: "Opacity".into(),
            read_value: Arc::new(move |_| read.get()),
            min,
            max,
            integer,
            on_change: Arc::new(move |v, _, _| write.set(v)),
        })
    }

    fn inspector(row: Box<dyn InspectorRow>, cx: &mut Context<Inspector>) -> Inspector {
        Inspector::new(
            vec![row],
            InspectorMode::Anchored(gpui::point(px(40.0), px(40.0))),
            cx,
        )
    }

    /// A window showing the inspector `build` makes, and its context.
    fn open<V: Render>(
        cx: &mut gpui::TestAppContext,
        build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    ) -> (Entity<V>, &mut VisualTestContext) {
        cx.update(|cx| {
            crate::set_theme(cx, Arc::new(crate::DARK.clone()));
            cx.set_global(crate::UiSettings {
                font_family: "monospace".into(),
                ..Default::default()
            });
        });
        let (view, cx) = cx.add_window_view(build);
        cx.refresh().unwrap();
        (view, cx)
    }

    fn value_box(cx: &mut VisualTestContext) -> Bounds<Pixels> {
        cx.refresh().unwrap();
        cx.debug_bounds("value-box")
            .expect("the row draws a value box")
    }

    /// Press at `start`, move `dx` to the right in two steps, and release.
    fn drag(cx: &mut VisualTestContext, start: Point<Pixels>, dx: f32, modifiers: Modifiers) {
        cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
        for x in [4.0, dx] {
            let at = start + gpui::point(px(x), px(0.0));
            cx.simulate_mouse_move(at, MouseButton::Left, modifiers);
        }
        cx.simulate_mouse_up(
            start + gpui::point(px(dx), px(0.0)),
            MouseButton::Left,
            modifiers,
        );
    }

    #[gpui::test]
    fn dragging_a_slider_row_scrubs_without_opening_an_edit(cx: &mut gpui::TestAppContext) {
        let value = Rc::new(Cell::new(0.5));
        let row = slider(&value, (0.0, 1.0), false);
        let (inspector, cx) = open(cx, move |_, cx| self::inspector(row, cx));
        let start = value_box(cx).origin + gpui::point(px(10.0), px(10.0));
        drag(cx, start, 30.0, Modifiers::default());
        assert!(
            value.get() > 0.6,
            "moved right from the middle: {}",
            value.get()
        );
        assert!(cx.read(|cx| inspector.read(cx).editing.is_none()));
    }

    #[gpui::test]
    fn shift_dragging_an_integer_slider_keeps_it_whole(cx: &mut gpui::TestAppContext) {
        let value = Rc::new(Cell::new(100.0));
        let row = slider(&value, (25.0, 200.0), true);
        let (_, cx) = open(cx, move |_, cx| self::inspector(row, cx));
        let start = value_box(cx).origin + gpui::point(px(10.0), px(10.0));
        drag(cx, start, 30.0, Modifiers::shift());
        assert!(value.get() > 100.0, "moved: {}", value.get());
        assert_eq!(value.get().fract(), 0.0, "whole: {}", value.get());
    }

    struct Pair(Entity<Inspector>, Entity<Inspector>);

    impl Render for Pair {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let column = |inspector: &Entity<Inspector>| {
                div().w(px(300.0)).h(px(100.0)).child(inspector.clone())
            };
            div().flex().child(column(&self.0)).child(column(&self.1))
        }
    }

    #[gpui::test]
    fn a_drag_moves_only_the_slider_it_began_in(cx: &mut gpui::TestAppContext) {
        let (a, b) = (Rc::new(Cell::new(0.5)), Rc::new(Cell::new(0.5)));
        let rows = (slider(&a, (0.0, 1.0), false), slider(&b, (0.0, 1.0), false));
        let (_, cx) = open(cx, move |_, cx| {
            let inline = |row, cx: &mut Context<Pair>| {
                cx.new(|cx| Inspector::new(vec![row], InspectorMode::Inline, cx))
            };
            Pair(inline(rows.0, cx), inline(rows.1, cx))
        });
        let start = value_box(cx).origin + gpui::point(px(10.0), px(10.0));
        drag(cx, start, 30.0, Modifiers::default());
        let moved = [a.get(), b.get()].iter().filter(|&&v| v != 0.5).count();
        assert_eq!(moved, 1, "a: {}, b: {}", a.get(), b.get());
    }

    #[gpui::test]
    fn clicking_a_slider_row_types_into_its_box(cx: &mut gpui::TestAppContext) {
        let value = Rc::new(Cell::new(0.5));
        let row = slider(&value, (0.0, 1.0), false);
        let (inspector, cx) = open(cx, move |_, cx| self::inspector(row, cx));
        let center = value_box(cx).center();
        cx.simulate_click(center, Modifiers::default());
        assert!(cx.read(|cx| inspector.read(cx).editing.is_some()));
        value_box(cx);

        cx.update(|_, cx| {
            inspector.update(cx, |i, _| {
                i.editing.as_mut().unwrap().field.set_text("0.25")
            })
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(value.get(), 0.25);

        cx.simulate_keystrokes("right");
        assert_eq!(value.get(), 0.26, "arrows step the selected slider");
        cx.simulate_keystrokes("shift-left");
        assert_eq!(value.get(), 0.259);
    }

    #[gpui::test]
    fn typing_inserts_each_key_once(cx: &mut gpui::TestAppContext) {
        let row = Box::new(TextRow::new(
            "Title".into(),
            "".into(),
            Arc::new(|_, _, _| {}),
        ));
        let (inspector, cx) = open(cx, move |_, cx| self::inspector(row, cx));
        let center = value_box(cx).center();
        cx.simulate_click(center, Modifiers::default());
        value_box(cx);
        cx.simulate_keystrokes("a b c");
        cx.read(|cx| {
            let edit = inspector.read(cx).editing.as_ref().unwrap();
            assert_eq!(edit.field.text, "abc", "in a row's value box");
        });

        cx.simulate_keystrokes("escape a b c");
        cx.read(|cx| assert_eq!(inspector.read(cx).search.text, "abc", "in the search"));
    }

    #[gpui::test]
    fn clicking_a_text_row_types_into_its_box(cx: &mut gpui::TestAppContext) {
        let text = Rc::new(std::cell::RefCell::new(String::from("hello")));
        let row = {
            let text = text.clone();
            Box::new(TextRow::new(
                "Title".into(),
                "hello".into(),
                Arc::new(move |value, _, _| *text.borrow_mut() = value),
            ))
        };
        let (inspector, cx) = open(cx, move |_, cx| self::inspector(row, cx));
        let center = value_box(cx).center();
        cx.simulate_click(center, Modifiers::default());
        assert!(cx.read(|cx| inspector.read(cx).editing.is_some()));
        value_box(cx);

        cx.update(|_, cx| {
            inspector.update(cx, |i, _| {
                i.editing.as_mut().unwrap().field.set_text("world")
            })
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(*text.borrow(), "world");
    }
}
