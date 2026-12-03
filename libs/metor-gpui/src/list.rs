//! A list of two-line row cards, after Buildkite's list view: a status glyph, a title over a
//! muted subtitle, right-aligned metadata and a chevron that expands the row in place.
//!
//! Like [`Table`](crate::Table), the list is generic over a delegate that owns the rows. Rows
//! may differ in height, since an expanded row shows its detail under it, so the list is a
//! scrolling column rather than a uniform list; hosts page long lists.

use gpui::{
    AnyElement, App, Context, Div, ElementId, FocusHandle, Focusable, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollHandle, SharedString, Stateful,
    Window, div, prelude::*,
};

use crate::{Icon, StateTone, Theme, theme, ui_px};

/// Height of a row's line, borders included: the job page's task rows'.
const ROW_HEIGHT: f32 = 34.0;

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
    pub tags: Vec<MetaPill>,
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
        StateTone::Idle => Icon::Dot,
    }
}

/// How strongly a row card is tinted in its state's color: lighter than a pill's
/// [`ACCENT_FILL`](crate::row::ACCENT_FILL), since a card covers far more area.
const CARD_FILL: f32 = 0.10;
/// How strongly a row card's border shows its state's color.
const CARD_BORDER: f32 = 0.45;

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

/// A named value as a pill: the name muted, the value in full text color, on the tag pills'
/// A labelled value drawn as a pill: a glyph, text, and maybe a tone and a link. Metadata such
/// as a commit, a branch or a status value looks like this wherever it is shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetaPill {
    /// A glyph in the bundled Nerd Font, such as a branch or the GitHub mark.
    pub glyph: Option<SharedString>,
    pub text: SharedString,
    /// Tints the pill in a theme color, like a state pill: a state's color, or a palette
    /// color such as yellow for a warning.
    pub accent: Option<Hsla>,
    /// Where a click goes, in a new tab.
    pub href: Option<SharedString>,
    /// Hover text, such as the full key and value.
    pub tooltip: Option<SharedString>,
}

impl MetaPill {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// The pill as an element with `id`: an accent pill when it has a tone, a tag pill
    /// otherwise. A link opens on click without the click reaching the row under it.
    pub fn render(&self, id: impl Into<ElementId>, theme: &Theme) -> Stateful<Div> {
        let (bg, border, glyph_color) = match self.accent {
            Some(c) => (Theme::dim(c, crate::row::ACCENT_FILL), c, c),
            None => (theme.pill_bg, theme.pill_border, theme.text_secondary),
        };
        let text = theme.text_primary;
        let mut pill = div()
            .id(id)
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(4.0))
            .px(ui_px(6.0))
            .rounded(ui_px(crate::row::PILL_RADIUS))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_size(ui_px(11.0))
            .line_height(gpui::relative(1.4))
            .whitespace_nowrap()
            .children(
                self.glyph
                    .clone()
                    .map(|g| div().text_color(glyph_color).child(g)),
            )
            .child(div().text_color(text).child(self.text.clone()));
        if let Some(tip) = self.tooltip.clone() {
            pill = pill.tooltip(move |_, cx| crate::TooltipText::build(tip.clone(), cx));
        }
        if let Some(href) = self.href.clone() {
            pill = pill
                .cursor_pointer()
                .hover(move |s| s.border_color(text))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&href);
                });
        }
        pill
    }
}

/// fill. A run's arguments look like this wherever they are shown.
pub fn arg_pill(
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(ui_px(4.0))
        .px(ui_px(6.0))
        .rounded(ui_px(crate::row::PILL_RADIUS))
        .bg(theme.pill_bg)
        .border_1()
        .border_color(theme.pill_border)
        .text_size(ui_px(11.0))
        .line_height(gpui::relative(1.4))
        .whitespace_nowrap()
        .child(div().text_color(theme.text_tertiary).child(key.into()))
        .child(div().text_color(theme.text_primary).child(value.into()))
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
    scroll: ScrollHandle,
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
            scroll: ScrollHandle::new(),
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
        self.scroll.scroll_to_item(next);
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
            .card(("list-row", ix), self.selected == Some(ix), trailing, &theme)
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
        // A row with a state is tinted in its color, a pill's look at a card's scale.
        let accent = self.state.map(|tone| theme.state_color(tone));
        let (fill, rest, strong): (Hsla, Hsla, Hsla) = match accent {
            Some(c) => (Theme::dim(c, CARD_FILL), Theme::dim(c, CARD_BORDER), c),
            None => (theme.bg_elevated, theme.border_primary, theme.text_tertiary),
        };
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
        let args = self.args.into_iter().fold(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_center()
                .gap(ui_px(4.0)),
            |line, (key, value)| line.child(arg_pill(key, value, theme)),
        );
        let args = self.tags.iter().enumerate().fold(args, |line, (ix, tag)| {
            line.child(tag.render(("meta-tag", ix), theme))
        });
        let head = div()
            .h(ui_px(ROW_HEIGHT - 2.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(10.0))
            .children(glyph)
            .child(
                div()
                    .flex_none()
                    .max_w(ui_px(320.0))
                    .truncate()
                    .text_color(theme.text_primary)
                    .child(self.title),
            )
            .children(self.badge.map(|b| {
                div()
                    .flex_none()
                    .px(ui_px(6.0))
                    .rounded(ui_px(crate::row::PILL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .text_size(ui_px(11.0))
                    .text_color(theme.text_secondary)
                    .child(b)
            }))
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

impl<D: ListDelegate> Render for List<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.delegate.before_render(cx);
        let theme = theme(cx);
        let n = self.delegate.rows_count();
        if self.selected.is_some_and(|s| s >= n) {
            self.selected = None;
        }
        let rows: Vec<AnyElement> = (0..n)
            .map(|ix| {
                let row = self.delegate.row(ix, cx);
                self.render_row(ix, row, window, cx)
            })
            .collect();
        let empty = (n == 0).then(|| self.delegate.empty()).flatten();
        let footer = self.delegate.footer(window, cx);
        div()
            .id("list")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap(ui_px(4.0))
            .p(ui_px(16.0))
            .text_size(ui_px(13.0))
            .children(empty.map(|e| div().text_color(theme.text_tertiary).child(e)))
            .children(rows)
            .children(footer)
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
