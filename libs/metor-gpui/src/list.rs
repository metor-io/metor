//! A list of two-line row cards, after Buildkite's list view: a status glyph, a title over a
//! muted subtitle, right-aligned metadata and a chevron that expands the row in place.
//!
//! Like [`Table`](crate::Table), the list is generic over a delegate that owns the rows. Rows
//! may differ in height, since an expanded row shows its detail under it, so the list uses
//! gpui's variable-height [`list`](gpui::list): only the rows in view are built and laid out,
//! and the heights of the rest are remembered from when they were last seen.

use gpui::{
    AnyElement, App, Context, Div, ElementId, FocusHandle, Focusable, KeyDownEvent, ListAlignment,
    ListState, MouseButton, MouseDownEvent, Pixels, Point, Render, SharedString, Stateful, Window,
    div, list, prelude::*,
};

use crate::{Icon, StateTone, Theme, theme, ui_px};

/// Height of a row's line, borders included: the job page's task rows'.
const ROW_HEIGHT: f32 = 34.0;

/// The space between row cards.
const ROW_GAP: f32 = 4.0;

/// The list's padding around its rows.
const PADDING: f32 = 16.0;

/// How far past the viewport rows are built, so they don't pop in while scrolling.
const OVERDRAW: f32 = 400.0;

/// The hover group of a row card, which shows its actions.
const ROW_GROUP: &str = "list-row";

/// One row as a [`List`] draws it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListRow {
    /// The status glyph's tone, or none.
    pub state: Option<StateTone>,
    pub title: SharedString,
    /// A short pill after the title, such as `rev 3` or `paused`.
    pub badge: Option<SharedString>,
    /// The muted second line.
    pub subtitle: Option<SharedString>,
    /// Named values shown as pills after the subtitle, such as a run's arguments. They are
    /// clipped first when the line runs short.
    pub args: Vec<(SharedString, SharedString)>,
    /// Labels drawn as pills after the arguments, such as a commit or a coverage figure; they
    /// clip with the arguments.
    pub tags: Vec<crate::Pill>,
    /// How far the row's work has got, drawn before the meta with its `finished/total`.
    pub progress: Option<crate::ProgressBar>,
    /// Right-aligned values, such as a runner, a duration and an age.
    pub meta: Vec<SharedString>,
    /// `None` for a row with nothing to expand; otherwise whether it is expanded.
    pub expanded: Option<bool>,
    /// A heading drawn above the row, such as "Recently finished".
    pub section: Option<SharedString>,
}

impl ListRow {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }
}

/// The icon for a state.
pub fn state_icon(tone: StateTone) -> Icon {
    match tone {
        StateTone::Success => Icon::Check,
        StateTone::Failure => Icon::Close,
        StateTone::Active => Icon::Play,
        StateTone::Queued => Icon::Pause,
        StateTone::Cancelled => Icon::Cancel,
        StateTone::Skipped => Icon::SkipForward,
        StateTone::Allowed => Icon::Close,
        StateTone::Idle => Icon::Dot,
    }
}

/// A state as a square badge `size` tall: the state's icon on a dimmed fill of its color, like
/// the alarm panel's acknowledge button.
pub fn state_badge(tone: StateTone, size: f32, theme: &Theme) -> gpui::Div {
    let color = theme.state_color(tone);
    div()
        .flex_none()
        .size(ui_px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(ui_px(crate::CONTROL_RADIUS))
        .bg(Theme::dim(color, 0.25))
        .child(state_icon(tone).svg(size * 0.55, color))
}

/// The data behind a [`List`].
pub trait ListDelegate: Sized + 'static {
    fn rows_count(&self) -> usize;
    fn row(&self, ix: usize, cx: &App) -> ListRow;
    /// What an expanded row shows under it.
    fn detail(
        &mut self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        None
    }
    /// The row was clicked outside its chevron, or `enter` was pressed on it.
    fn open(&mut self, ix: usize, window: &mut Window, cx: &mut Context<List<Self>>);
    /// The row's chevron was clicked.
    fn toggle(&mut self, _ix: usize, _cx: &mut Context<List<Self>>) {}
    /// The row was right-clicked at `position`, in window coordinates, for a context menu.
    fn menu(
        &mut self,
        _ix: usize,
        _position: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<List<Self>>,
    ) {
    }
    /// Buttons shown at the row's end while it is hovered, before the chevron, such as a
    /// re-run and a `⋯` that opens [`menu`](Self::menu). They should stop their clicks'
    /// propagation, so the row doesn't open.
    fn actions(
        &mut self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        None
    }
    /// What to show when there are no rows.
    fn empty(&self) -> Option<SharedString> {
        None
    }
    /// What follows the last row, such as a "Load more" button.
    fn footer(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        None
    }
    /// Called at the start of each render, before rows are read.
    fn before_render(&mut self, _cx: &mut Context<List<Self>>) {}
}

/// A list of row cards, keyboard-navigable with `j`, `k` and `enter`.
pub struct List<D: ListDelegate> {
    delegate: D,
    selected: Option<usize>,
    focus: FocusHandle,
    /// The rows' measured heights and the scroll position. Its items are the delegate's rows
    /// followed by one for the footer.
    rows: ListState,
}

impl<D: ListDelegate> Focusable for List<D> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<D: ListDelegate> List<D> {
    pub fn new(delegate: D, cx: &mut Context<Self>) -> Self {
        Self {
            delegate,
            selected: None,
            focus: cx.focus_handle(),
            rows: ListState::new(1, ListAlignment::Top, gpui::px(OVERDRAW))
                .with_uniform_item_height(gpui::px(ROW_HEIGHT + ROW_GAP)),
        }
    }

    pub fn delegate(&self) -> &D {
        &self.delegate
    }

    pub fn delegate_mut(&mut self) -> &mut D {
        &mut self.delegate
    }

    /// The selected row.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Moves the selection by `by` rows, clamped to the list.
    pub fn select_next(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.delegate.rows_count();
        if n == 0 {
            return;
        }
        let next = match self.selected {
            None if by >= 0 => 0,
            None => n - 1,
            Some(at) => (at as isize + by).clamp(0, n as isize - 1) as usize,
        };
        self.selected = Some(next);
        self.rows.scroll_to_reveal_item(next);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "j" | "down" => self.select_next(1, cx),
            "k" | "up" => self.select_next(-1, cx),
            "enter" => {
                if let Some(ix) = self.selected {
                    self.delegate.open(ix, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(
        &mut self,
        ix: usize,
        mut row: ListRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx);
        let hover = theme.selection_bg;
        let chevron = row.expanded.map(|open| {
            let icon = if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            div()
                .id(("list-toggle", ix))
                .flex_none()
                .size(ui_px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(ui_px(crate::CONTROL_RADIUS))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(icon.svg(12.0, theme.text_secondary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.delegate.toggle(ix, cx);
                    this.rows.remeasure_items(ix..ix + 1);
                    cx.notify();
                }))
                .into_any_element()
        });
        let detail = (row.expanded == Some(true))
            .then(|| self.delegate.detail(ix, window, cx))
            .flatten();
        // Hover actions sit before the chevron and show only while the row is hovered.
        let trailing = match self.delegate.actions(ix, window, cx) {
            Some(actions) => Some(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(ui_px(4.0))
                    .child(
                        div()
                            .invisible()
                            .group_hover(ROW_GROUP, |s| s.visible())
                            .child(actions),
                    )
                    .children(chevron)
                    .into_any_element(),
            ),
            None => chevron,
        };
        let section = row.section.take();
        let card = row
            .card(
                ("list-row", ix),
                self.selected == Some(ix),
                trailing,
                &theme,
            )
            .group(ROW_GROUP)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.selected = Some(ix);
                    this.delegate.menu(ix, event.position, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .children(detail.map(|d| div().pl(ui_px(28.0)).pb(ui_px(6.0)).child(d)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected = Some(ix);
                this.delegate.open(ix, window, cx);
                cx.notify();
            }));
        match section {
            Some(title) => div()
                .flex()
                .flex_col()
                .gap(ui_px(8.0))
                .child(
                    div()
                        .pt(ui_px(if ix == 0 { 0.0 } else { 8.0 }))
                        .text_size(ui_px(12.0))
                        .text_color(theme.text_secondary)
                        .child(title),
                )
                .child(card)
                .into_any_element(),
            None => card.into_any_element(),
        }
    }
}

impl ListRow {
    /// The row as a card, for a [`List`] or for a host that draws rows of its own inside a
    /// page that already scrolls. `trailing` ends the line, such as a [`List`]'s chevron; the
    /// caller adds the click and anything under the line. `section` is not drawn.
    pub fn card(
        self,
        id: impl Into<ElementId>,
        selected: bool,
        trailing: Option<AnyElement>,
        theme: &Theme,
    ) -> Stateful<Div> {
        // Rows stay neutral: only the state badge carries color, so the few rows that need
        // attention aren't lost among tinted ones. Cards are raised to `bg_primary` above the
        // `bg_secondary` base, as a selected side tab is.
        let (fill, rest, strong) = (theme.bg_primary, theme.border_primary, theme.text_tertiary);
        let glyph = self.state.map(|tone| state_badge(tone, 20.0, theme));
        let progress = self.progress.filter(|p| p.total() > 0).map(|p| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(ui_px(6.0))
                .child(p.render(64.0, theme))
                .child(
                    div()
                        .text_size(ui_px(12.0))
                        .text_color(theme.text_tertiary)
                        .whitespace_nowrap()
                        .child(p.label()),
                )
        });
        let meta = self.meta.into_iter().fold(
            div()
                .flex_none()
                .ml_auto()
                .flex()
                .flex_row()
                .items_center()
                .gap(ui_px(14.0))
                .children(progress),
            |m, v| {
                m.child(
                    div()
                        .text_size(ui_px(12.0))
                        .text_color(theme.text_tertiary)
                        .whitespace_nowrap()
                        .child(v),
                )
            },
        );
        // One line, like the job page's task rows: the title and badge keep their room, the
        // subtitle and then the arguments give way, clipped, when the line runs short.
        let args = self.args.into_iter().enumerate().fold(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_center()
                .gap(ui_px(4.0)),
            |line, (ix, (key, value))| {
                line.child(
                    crate::Pill::new(value)
                        .key(key)
                        .render(("meta-arg", ix), theme),
                )
            },
        );
        let args = self.tags.iter().enumerate().fold(args, |line, (ix, tag)| {
            line.child(tag.render(("meta-tag", ix), theme))
        });
        // The line wraps when it can't hold the title and the meta together, as on a phone:
        // the meta and chevron move under the title instead of running past the card.
        let head = div()
            .min_h(ui_px(ROW_HEIGHT - 2.0))
            .py(ui_px(5.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(ui_px(10.0))
            .gap_y(ui_px(4.0))
            .children(glyph)
            .child(
                div()
                    .flex_shrink(1.0)
                    .min_w(ui_px(48.0))
                    .max_w(ui_px(320.0))
                    .truncate()
                    .text_color(theme.text_primary)
                    .child(self.title),
            )
            .children(
                self.badge
                    .map(|b| crate::Pill::new(b).render("meta-badge", theme)),
            )
            .children(self.subtitle.map(|s| {
                div()
                    .flex_shrink(1.0)
                    .min_w_0()
                    .truncate()
                    .text_size(ui_px(12.0))
                    .text_color(theme.text_tertiary)
                    .child(s)
            }))
            .child(args)
            .child(meta)
            .children(trailing);
        div()
            .id(id)
            .flex()
            .flex_col()
            .px(ui_px(10.0))
            .rounded(ui_px(crate::CONTROL_RADIUS))
            .border_1()
            .border_color(if selected { strong } else { rest })
            .bg(fill)
            .text_size(ui_px(13.0))
            .cursor_pointer()
            .hover(move |s| s.border_color(strong))
            .child(head)
    }
}

impl<D: ListDelegate> List<D> {
    /// Item `ix` of the list element: row `ix` with the gap under it, or the footer after the
    /// last row. Items carry the list's side padding, since gpui's list applies only its
    /// vertical padding.
    fn render_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let n = self.delegate.rows_count();
        if ix >= n {
            return div()
                .px(ui_px(PADDING))
                .children(self.delegate.footer(window, cx))
                .into_any_element();
        }
        let row = self.delegate.row(ix, cx);
        div()
            .px(ui_px(PADDING))
            .pb(ui_px(ROW_GAP))
            .child(self.render_row(ix, row, window, cx))
            .into_any_element()
    }

    /// Matches the list state's item count to the delegate's rows plus the footer. Rows are
    /// added or dropped at the end, which keeps the scroll position; rows still in place are
    /// remeasured when they are next in view.
    fn sync_count(&mut self, n: usize) {
        let old = self.rows.item_count();
        let new = n + 1;
        if new > old {
            self.rows.splice(old..old, new - old);
        } else if new < old {
            self.rows.splice(new..old, 0);
        }
    }
}

impl<D: ListDelegate> Render for List<D> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.delegate.before_render(cx);
        let theme = theme(cx);
        let n = self.delegate.rows_count();
        if self.selected.is_some_and(|s| s >= n) {
            self.selected = None;
        }
        self.sync_count(n);
        let body = (n == 0).then(|| self.delegate.empty()).flatten();
        let frame = div()
            .id("list")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .text_size(ui_px(13.0));
        if let Some(empty) = body {
            return frame
                .p(ui_px(PADDING))
                .child(div().text_color(theme.text_tertiary).child(empty));
        }
        frame.child(
            list(self.rows.clone(), cx.processor(Self::render_item))
                .size_full()
                .py(ui_px(PADDING)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_states_have_check_and_cross_icons() {
        assert_eq!(state_icon(StateTone::Success), Icon::Check);
        assert_eq!(state_icon(StateTone::Failure), Icon::Close);
    }

    #[test]
    fn rows_start_without_state_or_chevron() {
        let row = ListRow::new("release #3");
        assert_eq!(row.title.as_ref(), "release #3");
        assert!(row.state.is_none() && row.expanded.is_none());
    }
}
