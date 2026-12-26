//! Minimal text tooltip widget.
//!
//! gpui's `tooltip` builder must return an `AnyView`, but the panel doesn't
//! depend on zed's `ui::Tooltip`. This fills that gap so any view can attach
//! a one-line label without pulling in heavier UI dependencies.

use gpui::{
    AnyView, App, Context, Global, IntoElement, Pixels, Point, Render, SharedString, Window,
    canvas, div, prelude::*, px,
};

use crate::{CONTROL_RADIUS, font_family, theme};

/// Where the pointer was when a popup last opened.
#[derive(Default)]
struct Covered(Option<Point<Pixels>>);

impl Global for Covered {}

/// Notes that a popup opened over the page. The tooltip of the button that opened it is often
/// still due, and gpui shows it on time though the popup covers the button; one that comes up
/// while the pointer hasn't moved since is left blank.
pub fn cover(window: &Window, cx: &mut App) {
    cx.set_global(Covered(Some(window.mouse_position())));
}

/// An element that [`cover`]s the page while it is drawn, for popups that keep no state.
pub(crate) fn cover_element() -> impl IntoElement {
    canvas(|_, window, cx| cover(window, cx), |_, _, _, _| {})
        .absolute()
        .size_0()
}

pub struct TooltipText {
    text: SharedString,
    /// Whether a popup covers what the tooltip is for, once drawn.
    covered: Option<bool>,
}

impl TooltipText {
    pub fn build(text: SharedString, cx: &mut App) -> AnyView {
        cx.new(|_cx| Self {
            text,
            covered: None,
        })
        .into()
    }
}

impl Render for TooltipText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let covered = *self.covered.get_or_insert_with(|| {
            cx.try_global::<Covered>()
                .is_some_and(|c| c.0 == Some(window.mouse_position()))
        });
        if covered {
            return div();
        }
        let theme = theme(cx);
        // A tooltip is its own root, outside the app's, so it inherits none
        // of the app's text style.
        div()
            .font_family(font_family(cx))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(CONTROL_RADIUS))
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.border_primary)
            .text_size(px(11.0))
            .text_color(theme.text_primary)
            .child(self.text.clone())
    }
}
