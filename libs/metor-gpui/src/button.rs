//! Buttons: square icon buttons and the text buttons of chip headers.

use gpui::{Div, ElementId, Hsla, SharedString, Stateful, div, prelude::*, px};

use crate::Icon;
use crate::TooltipText;
use crate::table::HEADER_CONTROL_HEIGHT;
use crate::{Theme, ui_px};

/// Icon buttons taller than this draw the larger icon. It is the height of the panel's value
/// boxes, which icon buttons in a row of them share.
const LARGE_ICON_HEIGHT: f32 = 25.5;

/// How opaque a button is while it is held down.
pub(crate) const PRESSED: f32 = 0.75;

/// A square button `height` tall showing `icon`, named by `tooltip` on
/// hover. Inert until [`pressable`] makes it act on click.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    color: Hsla,
    bg: Hsla,
    tooltip: impl Into<SharedString>,
    height: f32,
) -> Stateful<Div> {
    let id = id.into();
    let selector = id.to_string();
    let tooltip = tooltip.into();
    div()
        .id(id)
        .debug_selector(move || selector)
        .flex_none()
        .size(ui_px(height))
        .flex()
        .items_center()
        .justify_center()
        .rounded(ui_px(4.0))
        .bg(bg)
        .tooltip(move |_window, cx| TooltipText::build(tooltip.clone(), cx))
        .child(icon.svg(
            if height > LARGE_ICON_HEIGHT {
                15.0
            } else {
                13.0
            },
            color,
        ))
}

/// The pointer and hover tint of an [`icon_button`] that acts on click.
/// Inert ones (a command the channel won't take now) keep neither, so they
/// don't read as pressable.
pub fn pressable(button: Stateful<Div>, theme: &Theme) -> Stateful<Div> {
    let hover = theme.selection_bg;
    button
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(PRESSED))
}

/// A text button in a chip header, the caller adding its id and click.
pub fn header_button(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .h(px(HEADER_CONTROL_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .px_2()
        .rounded(px(3.0))
        .bg(theme.bg_elevated)
        .text_color(theme.text_secondary)
        .text_size(px(11.0))
        .cursor_pointer()
        .hover(|style| style.text_color(theme.text_primary))
        .child(label.into())
}

/// Called with a click on a [`SplitButton`]'s primary part.
type OnClick = std::rc::Rc<dyn Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App)>;

/// Called with where a [`SplitButton`]'s chevron was clicked, in window coordinates.
type OnMenu = std::rc::Rc<dyn Fn(gpui::Point<gpui::Pixels>, &mut gpui::Window, &mut gpui::App)>;

/// A primary action with a chevron beside it that opens a menu of related actions, such as
/// "Squash and merge" with the other merge methods.
///
/// The host opens the menu, an [`Inspector`](crate::Inspector) anchored at the point the
/// chevron reports. Like a dialog button, it is filled in a state's color when given a tone.
#[derive(IntoElement)]
pub struct SplitButton {
    id: ElementId,
    label: SharedString,
    icon: Option<Icon>,
    tone: Option<crate::StateTone>,
    disabled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<OnClick>,
    on_menu: Option<OnMenu>,
}

impl SplitButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            tone: None,
            disabled: false,
            tooltip: None,
            on_click: None,
            on_menu: None,
        }
    }

    /// An icon before the label.
    #[must_use]
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Fills the button in `tone`'s color, for the page's primary action.
    #[must_use]
    pub fn tone(mut self, tone: crate::StateTone) -> Self {
        self.tone = Some(tone);
        self
    }

    /// Greys the primary part out and ignores its clicks; the menu still opens, so another
    /// action can be picked.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Hover text for the primary part, such as why it is disabled.
    #[must_use]
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    ) -> Self {
        self.on_click = Some(std::rc::Rc::new(handler));
        self
    }

    /// Calls `handler` with the click's position when the chevron is clicked.
    #[must_use]
    pub fn on_menu(
        mut self,
        handler: impl Fn(gpui::Point<gpui::Pixels>, &mut gpui::Window, &mut gpui::App) + 'static,
    ) -> Self {
        self.on_menu = Some(std::rc::Rc::new(handler));
        self
    }
}

impl gpui::RenderOnce for SplitButton {
    fn render(self, _window: &mut gpui::Window, cx: &mut gpui::App) -> impl IntoElement {
        let theme = crate::theme(cx);
        let (bg, border, text) = match self.tone {
            Some(tone) => {
                let color = theme.state_color(tone);
                (Theme::dim(color, 0.2), color, theme.text_primary)
            }
            None => (
                theme.bg_elevated,
                theme.border_primary,
                theme.text_secondary,
            ),
        };
        let text = match self.disabled {
            true => theme.text_tertiary,
            false => text,
        };
        // A toned button keeps its tone under the pointer, stronger.
        let hover = match self.tone {
            Some(tone) => Theme::dim(theme.state_color(tone), 0.32),
            None => theme.selection_bg,
        };
        let radius = ui_px(crate::CONTROL_RADIUS);
        let mut primary = div()
            .id("split-primary")
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(6.0))
            .px(ui_px(12.0))
            .rounded_l(radius)
            .text_color(text)
            .children(self.icon.map(|i| i.svg(13.0, text)))
            .child(self.label);
        if !self.disabled {
            primary = primary
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(PRESSED));
            if let Some(on_click) = self.on_click {
                primary = primary.on_click(move |event, window, cx| on_click(event, window, cx));
            }
        }
        if let Some(tip) = self.tooltip {
            primary = primary.tooltip(move |_, cx| TooltipText::build(tip.clone(), cx));
        }
        let mut chevron = div()
            .id("split-menu")
            .h_full()
            .w(ui_px(crate::CONTROL_HEIGHT - 4.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_r(radius)
            .border_l_1()
            .border_color(border)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(Icon::ChevronDown.svg(12.0, theme.text_secondary));
        if let Some(on_menu) = self.on_menu {
            chevron = chevron.on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_menu(event.position(), window, cx)
            });
        }
        div()
            .id(self.id)
            .flex_none()
            .h(ui_px(crate::CONTROL_HEIGHT))
            .flex()
            .flex_row()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_size(ui_px(12.0))
            .child(primary)
            .child(chevron)
    }
}
