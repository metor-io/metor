use std::sync::Arc;

use gpui::{AnyElement, App, Hsla, Pixels, SharedString, Window, div, prelude::*, px};
use smallvec::SmallVec;

use super::{
    InspectorRow, RowAction, label_budget, measure, path_label, render_label_row, row_base,
};
use crate::{Avatar, Icon, Theme, theme};

/// The widest a [`CommandRow`]'s summary gets before it ellipsizes.
const SUMMARY_WIDTH: f32 = 260.0;

/// What leads a [`CommandRow`]'s label.
#[derive(Clone, Debug, PartialEq)]
pub enum Leading {
    Icon(Icon, Hsla),
    /// A small filled square, such as a label's color.
    Swatch(Hsla),
    /// A state's badge: its icon on a square tinted with its color, or an empty dashed square
    /// for a state without one.
    Badge(Option<Icon>, Hsla),
    /// A user's avatar, drawn 16 pixels across.
    Avatar(Avatar),
    /// Three rising bars, the first so many of them lit, such as a priority.
    Level(u8, Hsla),
    /// A character on a filled badge, such as an urgent priority's `!`.
    Mark(&'static str, Hsla),
}

impl Leading {
    fn element(self, theme: &Theme) -> AnyElement {
        match self {
            Self::Icon(icon, color) => icon.svg(14.0, color).into_any_element(),
            Self::Level(level, color) => div()
                .flex()
                .items_end()
                .justify_center()
                .gap(px(1.5))
                .size(px(14.0))
                .children((1..=3u8).map(|n| {
                    div()
                        .w(px(3.0))
                        .h(px(3.0 + 3.0 * f32::from(n)))
                        .rounded(px(1.0))
                        .bg(match n <= level {
                            true => color,
                            false => Theme::dim(theme.text_tertiary, 0.35),
                        })
                }))
                .into_any_element(),
            Self::Mark(mark, color) => div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(14.0))
                .rounded(px(3.0))
                .bg(color)
                .text_size(px(11.0))
                .text_color(gpui::black())
                .child(mark)
                .into_any_element(),
            Self::Swatch(color) => div()
                .size(px(10.0))
                .rounded(px(2.0))
                .bg(color)
                .border_1()
                .border_color(Theme::dim(theme.text_primary, 0.2))
                .into_any_element(),
            Self::Badge(icon, color) => {
                let badge = div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(14.0))
                    .rounded(px(3.0));
                match icon {
                    Some(icon) => badge
                        .bg(Theme::dim(color, 0.25))
                        .child(icon.svg(8.5, color))
                        .into_any_element(),
                    None => badge
                        .border_1()
                        .border_dashed()
                        .border_color(color)
                        .into_any_element(),
                }
            }
            Self::Avatar(avatar) => avatar.size(16.0).into_any_element(),
        }
    }
}

/// Leaf row that runs a callback when activated.
///
/// Three flavors share one type because they render alike and differ
/// only in what happens after the callback:
/// - [`CommandRow::new`] takes a plain `Fn` and dismisses the inspector —
///   the common case (e.g. "Reset Camera", "Add Model").
/// - [`CommandRow::action`] takes a callback that returns its own
///   [`RowAction`], for rows that drill into a sub-page or stay open.
/// - [`CommandRow::toggle`] flips its check and stays open, for a choice
///   among several that may all be taken (labels, assignees).
pub struct CommandRow {
    pub label: SharedString,
    callback: Arc<dyn Fn(&mut Window, &mut App) -> RowAction>,
    /// What keeps the row apart from others with its label, for a live list that rebuilds.
    identity: Option<SharedString>,
    /// Muted text after the label, such as what the row adds or how big it is.
    summary: Option<SharedString>,
    consumes_search: bool,
    /// Colours shown after the label, for a row that picks a look.
    swatches: SmallVec<[Hsla; 4]>,
    leading: Option<Leading>,
    /// Shows a check after the label: the current choice, or a toggle that is on.
    checked: bool,
    /// A check read on every render, for a choice that follows shared state.
    live_check: Option<Arc<dyn Fn(&App) -> bool>>,
    on_toggle: Option<Arc<dyn Fn(bool, &mut Window, &mut App)>>,
}

impl CommandRow {
    pub fn new(
        label: impl Into<SharedString>,
        callback: Arc<dyn Fn(&mut Window, &mut App)>,
    ) -> Self {
        Self::action(
            label,
            Arc::new(move |window, cx| {
                callback(window, cx);
                RowAction::Dismiss
            }),
        )
    }

    pub fn action(
        label: impl Into<SharedString>,
        callback: Arc<dyn Fn(&mut Window, &mut App) -> RowAction>,
    ) -> Self {
        Self {
            label: label.into(),
            callback,
            identity: None,
            summary: None,
            consumes_search: false,
            swatches: SmallVec::new(),
            leading: None,
            checked: false,
            live_check: None,
            on_toggle: None,
        }
    }

    /// A row that flips its check when activated and keeps the inspector
    /// open, telling `on_toggle` the new state.
    pub fn toggle(
        label: impl Into<SharedString>,
        checked: bool,
        on_toggle: Arc<dyn Fn(bool, &mut Window, &mut App)>,
    ) -> Self {
        let mut row = Self::action(label, Arc::new(|_, _| RowAction::Handled));
        row.checked = checked;
        row.on_toggle = Some(on_toggle);
        row
    }

    /// Keep the row visible whatever the search says, for pinned
    /// affordances like a page's "Done".
    pub fn pinned(mut self) -> Self {
        self.consumes_search = true;
        self
    }

    /// Key the row by `identity` as well as its label, for rows whose label can repeat while
    /// a live list rebuilds, so the selection stays on the same row.
    pub fn with_identity(mut self, identity: impl Into<SharedString>) -> Self {
        self.identity = Some(identity.into());
        self
    }

    /// Show `summary` in muted text after the label: a description, or a count.
    pub fn with_summary(mut self, summary: impl Into<SharedString>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    /// Show `colors` as a strip after the label: a palette, say.
    pub fn with_swatches(mut self, colors: impl IntoIterator<Item = Hsla>) -> Self {
        self.swatches = colors.into_iter().collect();
        self
    }

    /// Lead the label with an icon, a colour dot or an avatar.
    pub fn with_leading(mut self, leading: Leading) -> Self {
        self.leading = Some(leading);
        self
    }

    /// Show a check after the label when `checked`: the value a choice
    /// currently has.
    pub fn with_check(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// Show a check after the label while `checked` answers true, read on every render.
    pub fn with_live_check(mut self, checked: Arc<dyn Fn(&App) -> bool>) -> Self {
        self.live_check = Some(checked);
        self
    }

    fn is_checked(&self, cx: &App) -> bool {
        self.live_check
            .as_ref()
            .map_or(self.checked, |checked| checked(cx))
    }

    /// The row's colours side by side.
    fn swatch_strip(&self) -> gpui::Div {
        let strip = div()
            .flex()
            .flex_row()
            .flex_none()
            .rounded(px(3.0))
            .overflow_hidden();
        self.swatches.iter().fold(strip, |strip, color| {
            strip.child(div().w(px(12.0)).h(px(12.0)).bg(*color))
        })
    }

    /// The row with a leading element, a summary or a check, which the plain
    /// label row has no room for.
    fn render_choice(
        &self,
        row_ix: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let theme = theme(cx);
        // The summary takes up to its cap from the label, as a NavRow's does.
        let summary_w = self.trailing_width(window);
        let budget = label_budget(cx).map(|budget| budget - px(48.0) - summary_w);
        let label = path_label(&self.label, theme.text_primary, budget, window, cx);
        let lead = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .children(self.leading.clone().map(|l| l.element(&theme)))
            .child(label);
        let trail = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            // Clear of a label that fills the row.
            .pl(px(8.0))
            .children(self.summary.clone().map(|summary| {
                div()
                    .max_w(px(SUMMARY_WIDTH))
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(theme.text_secondary)
                    .child(summary)
            }))
            .when(!self.swatches.is_empty(), |t| t.child(self.swatch_strip()))
            .when(self.is_checked(cx), |t| {
                t.child(Icon::Check.svg(12.0, theme.text_secondary))
            });
        row_base(row_ix, selected, cx)
            .child(lead)
            .child(trail)
            .into_any_element()
    }
}

impl InspectorRow for CommandRow {
    fn identity(&self) -> SharedString {
        format!("command:{:?}:{}", self.identity, self.label).into()
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn consumes_search(&self) -> bool {
        self.consumes_search
    }

    fn trailing_width(&self, window: &Window) -> Pixels {
        self.summary.as_ref().map_or(px(0.0), |summary| {
            measure(summary, px(12.0), window).min(px(SUMMARY_WIDTH)) + px(16.0)
        })
    }

    fn render_row(
        &self,
        row_ix: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let color = theme(cx).text_primary;
        if self.leading.is_some()
            || self.summary.is_some()
            || self.is_checked(cx)
            || self.on_toggle.is_some()
        {
            return self.render_choice(row_ix, selected, window, cx);
        }
        let row = render_label_row(row_ix, selected, self.label.clone(), color, window, cx);
        if self.swatches.is_empty() {
            return row;
        }
        let strip = self.swatch_strip().ml_auto();
        div()
            .flex()
            .flex_row()
            .items_center()
            .child(div().flex_1().min_w_0().child(row))
            .child(strip.mr(px(10.0)))
            .into_any_element()
    }

    fn activate(&mut self, window: &mut Window, cx: &mut App) -> RowAction {
        if let Some(on_toggle) = &self.on_toggle {
            self.checked = !self.checked;
            on_toggle(self.checked, window, cx);
            return RowAction::Handled;
        }
        (self.callback)(window, cx)
    }
}
