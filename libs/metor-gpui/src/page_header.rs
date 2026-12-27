//! The header every page starts with: a title row, then optional meta and tabs rows, the same
//! height and divider everywhere.

use gpui::{AnyElement, App, IntoElement, RenderOnce, Window, div, prelude::*};

use crate::{theme, ui_px};

/// Height of the title row, whatever the page.
pub const TITLE_ROW_HEIGHT: f32 = 44.0;

/// A page's header.
///
/// The title row holds a leading control (such as a menu button on a phone), the title or a
/// breadcrumb ending in it, what follows the title (a state pill, a filter button), and the
/// page's actions on the right. The title gives way first: it ellipsises before anything after
/// it moves, and when even that isn't enough the actions wrap under it rather than leaving the
/// page.
#[derive(IntoElement)]
pub struct PageHeader {
    leading: Option<AnyElement>,
    title: AnyElement,
    after_title: Vec<AnyElement>,
    fill: Option<AnyElement>,
    actions: Vec<AnyElement>,
    meta: Option<AnyElement>,
    tabs: Option<AnyElement>,
}

impl PageHeader {
    /// A header titled `title`: text, or an element such as a breadcrumb.
    pub fn new(title: impl IntoElement) -> Self {
        Self {
            leading: None,
            title: title.into_any_element(),
            after_title: Vec::new(),
            fill: None,
            actions: Vec::new(),
            meta: None,
            tabs: None,
        }
    }

    /// Put `el` before the title, such as the menu button that opens a hidden sidebar.
    pub fn leading(mut self, el: Option<impl IntoElement>) -> Self {
        self.leading = el.map(IntoElement::into_any_element);
        self
    }

    /// Add `el` after the title, such as a state pill.
    pub fn after_title(mut self, el: impl IntoElement) -> Self {
        self.after_title.push(el.into_any_element());
        self
    }

    /// Put `el` in the room between the title and the actions, such as a search field. It shrinks
    /// before the title does.
    pub fn fill(mut self, el: Option<impl IntoElement>) -> Self {
        self.fill = el.map(IntoElement::into_any_element);
        self
    }

    /// Add an action at the right end of the title row.
    pub fn action(mut self, el: impl IntoElement) -> Self {
        self.actions.push(el.into_any_element());
        self
    }

    /// Add the actions in `els`, in order.
    pub fn actions(mut self, els: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.actions
            .extend(els.into_iter().map(IntoElement::into_any_element));
        self
    }

    /// One wrapping line of compact fields under the title.
    pub fn meta(mut self, el: Option<impl IntoElement>) -> Self {
        self.meta = el.map(IntoElement::into_any_element);
        self
    }

    /// Tabs under everything else, scrolling sideways when they don't fit.
    pub fn tabs(mut self, el: Option<impl IntoElement>) -> Self {
        self.tabs = el.map(IntoElement::into_any_element);
        self
    }
}

impl RenderOnce for PageHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let title = div()
            .flex_shrink(1.0)
            .min_w(ui_px(40.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(ui_px(15.0))
            .text_color(theme.text_primary)
            .child(self.title);
        let title_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(ui_px(10.0))
            .min_h(ui_px(TITLE_ROW_HEIGHT))
            .children(self.leading)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(ui_px(10.0))
                    .flex_1()
                    .min_w(ui_px(120.0))
                    .h(ui_px(TITLE_ROW_HEIGHT))
                    .child(title)
                    .children(
                        self.after_title
                            .into_iter()
                            .map(|el| div().flex_none().child(el)),
                    )
                    .children(
                        self.fill
                            .map(|el| div().flex_1().min_w(ui_px(120.0)).child(el)),
                    ),
            )
            .when(!self.actions.is_empty(), |row| {
                row.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(ui_px(8.0))
                        .min_h(ui_px(TITLE_ROW_HEIGHT))
                        .ml_auto()
                        .children(self.actions),
                )
            });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .px(ui_px(16.0))
            .border_b_1()
            .border_color(theme.border_primary)
            // Raised above the base background, as list rows and selections are.
            .bg(theme.bg_primary)
            .child(title_row)
            .children(self.meta.map(|meta| {
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_x(ui_px(8.0))
                    .gap_y(ui_px(2.0))
                    .pb(ui_px(10.0))
                    .text_size(ui_px(12.0))
                    .text_color(theme.text_secondary)
                    .child(meta)
            }))
            .children(self.tabs.map(|tabs| {
                div()
                    .id("page-header-tabs")
                    .flex()
                    .flex_row()
                    .pb(ui_px(8.0))
                    .overflow_x_scroll()
                    .child(tabs)
            }))
    }
}
