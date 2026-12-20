//! A row of tabs underlined at the active one, for switching views of the same page, such as a
//! list's saved views or an issue's activity and details. Hosts put it in
//! [`PageHeader::tabs`](crate::PageHeader::tabs).

use std::rc::Rc;

use gpui::{App, ElementId, IntoElement, RenderOnce, SharedString, Window, div, prelude::*, px};

use crate::{CONTROL_HEIGHT, theme};

/// Called with the index of the tab clicked.
pub type OnSelect = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// One tab: its label and an optional count after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub label: SharedString,
    pub count: Option<usize>,
}

impl Tab {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            count: None,
        }
    }

    #[must_use]
    pub fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }
}

/// The row. The host owns which tab is active.
#[derive(IntoElement)]
pub struct Tabs {
    id: ElementId,
    tabs: Vec<Tab>,
    active: usize,
    on_select: Option<OnSelect>,
}

impl Tabs {
    pub fn new(id: impl Into<ElementId>, tabs: Vec<Tab>, active: usize) -> Self {
        Self {
            id: id.into(),
            tabs,
            active,
            on_select: None,
        }
    }

    #[must_use]
    pub fn on_select(mut self, on_select: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let tabs = self.tabs.into_iter().enumerate().map(|(i, tab)| {
            let active = i == self.active;
            let on_select = self.on_select.clone();
            div()
                .id(i)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .h(px(CONTROL_HEIGHT))
                .px(px(4.0))
                .border_b_2()
                .border_color(if active {
                    theme.control_active
                } else {
                    gpui::transparent_black()
                })
                .text_size(px(12.0))
                .text_color(if active {
                    theme.text_primary
                } else {
                    theme.text_secondary
                })
                .cursor_pointer()
                .hover(|s| s.text_color(theme.text_primary))
                .child(tab.label)
                .when_some(tab.count, |el, n| {
                    el.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_tertiary)
                            .child(n.to_string()),
                    )
                })
                .when_some(on_select, |el, f| el.on_click(move |_, w, cx| f(i, w, cx)))
        });
        div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_end()
            .gap(px(16.0))
            .children(tabs)
    }
}
