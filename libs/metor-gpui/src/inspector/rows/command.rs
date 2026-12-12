use std::sync::Arc;

use gpui::{AnyElement, App, Hsla, SharedString, Window, div, prelude::*, px};
use smallvec::SmallVec;

use super::{
    InspectorRow, RowAction, label_budget, measure, path_label, render_label_row, row_base,
    tag_pill,
};
use crate::{Avatar, Icon, Theme, theme};

/// What leads a [`CommandRow`]'s label.
#[derive(Clone, Debug, PartialEq)]
pub enum Leading {
    Icon(Icon, Hsla),
    /// A small filled square, such as a label's color.
    Swatch(Hsla),
    /// A user's avatar, drawn 16 pixels across.
    Avatar(Avatar),
}

impl Leading {
    fn element(self, theme: &Theme) -> AnyElement {
        match self {
            Self::Icon(icon, color) => icon.svg(14.0, color).into_any_element(),
            Self::Swatch(color) => div()
                .size(px(10.0))
                .rounded(px(2.0))
                .bg(color)
                .border_1()
                .border_color(Theme::dim(theme.text_primary, 0.2))
                .into_any_element(),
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
    tag: Option<SharedString>,
    /// A tag read on every render, for one that follows shared state.
    live_tag: Option<Arc<dyn Fn(&App) -> Option<SharedString>>>,
    consumes_search: bool,
    /// Colours shown after the label, for a row that picks a look.
    swatches: SmallVec<[Hsla; 4]>,
    leading: Option<Leading>,
    /// Shows a check after the label: the current choice, or a toggle that is on.
    checked: bool,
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
            tag: None,
            live_tag: None,
            consumes_search: false,
            swatches: SmallVec::new(),
            leading: None,
            checked: false,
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

    pub fn with_tag(mut self, tag: impl Into<SharedString>) -> Self {
        self.tag = Some(tag.into());
        self
    }

    /// Show the tag `tag` answers, read on every render.
    pub fn with_live_tag(mut self, tag: Arc<dyn Fn(&App) -> Option<SharedString>>) -> Self {
        self.live_tag = Some(tag);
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

    /// The row with a leading element or a check, which the plain label
    /// row has no room for.
    fn render_choice(
        &self,
        row_ix: usize,
        selected: bool,
        tag: Option<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let theme = theme(cx);
        let mut budget = label_budget(cx);
        if let Some(budget) = budget.as_mut() {
            *budget -= px(48.0);
            if let Some(tag) = &tag {
                *budget -= measure(tag, px(10.0), window) + px(24.0);
            }
        }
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
            .children(tag.map(|t| tag_pill(t, cx)))
            .when(self.checked, |t| t.child(Icon::Check.svg(12.0, theme.text_secondary)));
        row_base(row_ix, selected, cx).child(lead).child(trail).into_any_element()
    }
}

impl InspectorRow for CommandRow {
    fn identity(&self) -> SharedString {
        format!("command:{:?}:{}", self.tag, self.label).into()
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn consumes_search(&self) -> bool {
        self.consumes_search
    }

    fn render_row(
        &self,
        row_ix: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let color = theme(cx).text_primary;
        let tag = match &self.live_tag {
            Some(live) => live(cx),
            None => self.tag.clone(),
        };
        if self.leading.is_some() || self.checked || self.on_toggle.is_some() {
            return self.render_choice(row_ix, selected, tag, window, cx);
        }
        let row = render_label_row(row_ix, selected, self.label.clone(), tag, color, window, cx);
        if self.swatches.is_empty() {
            return row;
        }
        let strip = self.swatches.iter().fold(
            div().flex().flex_row().flex_none().ml_auto(),
            |strip, color| strip.child(div().w(px(12.0)).h(px(12.0)).bg(*color)),
        );
        div()
            .flex()
            .flex_row()
            .items_center()
            .child(div().flex_1().min_w_0().child(row))
            .child(strip.mr(px(10.0)).rounded(px(3.0)).overflow_hidden())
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
