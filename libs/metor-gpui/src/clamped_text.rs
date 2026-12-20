//! Text wrapped to a few lines, the last cut short with an ellipsis.

use gpui::{
    App, Div, IntoElement, RenderOnce, SharedString, StyleRefinement, Styled, Window, div,
    prelude::*,
};

use crate::ui_px;

/// Text wrapped to the width it is given and shown on at most `lines` lines, the last ending in
/// an ellipsis when the text runs past it, such as a card's title.
///
/// Shorter text takes only the lines it needs; [`reserve`](Self::reserve) keeps the full height
/// regardless, so cards with short and long titles line up. Size and color are inherited, or set
/// through [`Styled`]. Give [`line_height`](Self::line_height) when the height must be exact:
/// the clamp is then exactly `lines` times it.
///
/// gpui's `line_clamp` with `text_ellipsis` does the work: it wraps the text and cuts it at
/// the last allowed line, so the ellipsis lands where the text stops rather than at the end of
/// an unwrapped line.
#[derive(IntoElement)]
pub struct ClampedText {
    base: Div,
    text: SharedString,
    lines: usize,
    line_height: Option<f32>,
    reserve: bool,
}

impl ClampedText {
    /// `text` on at most `lines` lines; 0 is taken as 1.
    pub fn new(text: impl Into<SharedString>, lines: usize) -> Self {
        Self {
            base: div(),
            text: text.into(),
            lines: lines.max(1),
            line_height: None,
            reserve: false,
        }
    }

    /// The height of a line, in unscaled pixels.
    #[must_use]
    pub fn line_height(mut self, height: f32) -> Self {
        self.line_height = Some(height);
        self
    }

    /// Keeps the height of every line even when the text needs fewer. Needs a
    /// [`line_height`](Self::line_height).
    #[must_use]
    pub fn reserve(mut self) -> Self {
        self.reserve = true;
        self
    }

    /// The height `lines` lines of `line_height` take, in unscaled pixels.
    pub fn height(lines: usize, line_height: f32) -> f32 {
        lines.max(1) as f32 * line_height
    }
}

impl Styled for ClampedText {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for ClampedText {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let lines = self.lines;
        let mut text = self
            .base
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .line_clamp(lines)
            .text_ellipsis();
        if let Some(height) = self.line_height {
            let full = ui_px(Self::height(lines, height));
            text = text.line_height(ui_px(height)).max_h(full);
            if self.reserve {
                text = text.h(full);
            }
        }
        text.child(self.text)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, sync::Arc};

    use gpui::{Bounds, Context, Pixels, Render, canvas, px};

    use super::*;

    const LONG: &str = "a title long enough to wrap onto many more lines than the two a card shows";

    /// A 120px-wide column holding one two-line [`ClampedText`], recording the height it took.
    struct Host {
        text: SharedString,
        line_height: Option<f32>,
        reserve: bool,
        height: Rc<Cell<Pixels>>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let height = self.height.clone();
            let mut text = ClampedText::new(self.text.clone(), 2);
            if let Some(line_height) = self.line_height {
                text = text.line_height(line_height);
            }
            if self.reserve {
                text = text.reserve();
            }
            div().w(px(120.0)).text_size(px(12.0)).child(
                div().relative().child(text).child(
                    canvas(
                        move |bounds: Bounds<Pixels>, _, _| height.set(bounds.size.height),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                ),
            )
        }
    }

    fn measure(
        text: &str,
        line_height: Option<f32>,
        reserve: bool,
        cx: &mut gpui::TestAppContext,
    ) -> Pixels {
        let height = Rc::new(Cell::new(px(0.0)));
        let text = SharedString::from(text.to_string());
        let (_, cx) = cx.add_window_view(|_, cx| {
            crate::set_theme(cx, Arc::new(crate::DARK.clone()));
            Host {
                text,
                line_height,
                reserve,
                height: height.clone(),
            }
        });
        cx.refresh().unwrap();
        height.get()
    }

    #[gpui::test]
    fn long_text_wraps_to_the_clamp_and_stops(cx: &mut gpui::TestAppContext) {
        // Without a line height there is no max height: the clamp alone stops the text.
        let line = measure("short", None, false, cx);
        assert!(line > px(0.0));
        assert_eq!(measure(LONG, None, false, cx), line * 2.0);
        assert_eq!(measure(LONG, Some(16.0), false, cx), px(32.0));
    }

    #[gpui::test]
    fn short_text_takes_its_own_lines_unless_reserved(cx: &mut gpui::TestAppContext) {
        assert_eq!(measure("short", Some(16.0), false, cx), px(16.0));
        assert_eq!(measure("short", Some(16.0), true, cx), px(32.0));
    }
}
