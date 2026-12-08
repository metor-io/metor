//! The one pill: short labels beside a title or in a cell, in four kinds with fixed looks, so a
//! state, a piece of metadata, a count and a toggle never look alike.

use gpui::{Div, ElementId, Hsla, SharedString, Stateful, div, prelude::*};

use crate::row::{ACCENT_FILL, PILL_RADIUS};
use crate::{StateTone, Theme, ui_px};

/// What a [`Pill`] says, which decides how it looks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PillKind {
    /// A lifecycle state: the state's icon and the label, the state's border around a dimmed
    /// fill. The icon is the one [`crate::list::state_badge`] uses, so a pill and a list row
    /// mark a state the same way.
    State(StateTone),
    /// A piece of metadata, such as a branch, a commit, an arguments hash or a run: the
    /// control fill and border.
    #[default]
    Meta,
    /// A count in a color, such as coverage or warnings: the color's border around a dimmed
    /// fill, with no dot.
    Count(Hsla),
    /// A choice that can be turned on and off, such as a filter or one of several inputs:
    /// button-like, filled in the accent with a check mark when on.
    Toggle(bool),
}

/// A labelled pill: maybe a glyph, the text, and maybe a link and a tooltip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pill {
    pub kind: PillKind,
    /// A glyph in the bundled Nerd Font, such as a branch or the GitHub mark.
    pub glyph: Option<SharedString>,
    /// A muted name before the text, as in `ref main`.
    pub key: Option<SharedString>,
    pub text: SharedString,
    /// Where a click goes, in a new tab.
    pub href: Option<SharedString>,
    /// Hover text, such as the full key and value.
    pub tooltip: Option<SharedString>,
}

impl Pill {
    /// A [`PillKind::Meta`] pill reading `text`.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// A state pill reading `text` in `tone`.
    pub fn state(tone: StateTone, text: impl Into<SharedString>) -> Self {
        Self::new(text).kind(PillKind::State(tone))
    }

    /// A count pill reading `text` in `color`.
    pub fn count(color: Hsla, text: impl Into<SharedString>) -> Self {
        Self::new(text).kind(PillKind::Count(color))
    }

    /// A toggle pill reading `text`, on or off.
    pub fn toggle(on: bool, text: impl Into<SharedString>) -> Self {
        Self::new(text).kind(PillKind::Toggle(on))
    }

    pub fn kind(mut self, kind: PillKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn glyph(mut self, glyph: impl Into<SharedString>) -> Self {
        self.glyph = Some(glyph.into());
        self
    }

    pub fn key(mut self, key: impl Into<SharedString>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn href(mut self, href: impl Into<SharedString>) -> Self {
        self.href = Some(href.into());
        self
    }

    /// The pill as an element with `id`. A link opens on click without the click reaching the
    /// row under it; a toggle's click is the caller's to add.
    pub fn render(&self, id: impl Into<ElementId>, theme: &Theme) -> Stateful<Div> {
        let (bg, border, text, glyph) = match self.kind {
            PillKind::State(tone) => {
                let c = theme.state_color(tone);
                (Theme::dim(c, ACCENT_FILL), c, theme.text_primary, c)
            }
            // The control look, so neutral pills add no grey of their own (D230).
            PillKind::Meta => (
                theme.bg_elevated,
                theme.border_primary,
                theme.text_primary,
                theme.text_secondary,
            ),
            PillKind::Count(c) => (
                Theme::dim(c, ACCENT_FILL),
                Theme::dim(c, 0.6),
                theme.text_primary,
                c,
            ),
            PillKind::Toggle(true) => {
                let c = theme.state_color(StateTone::Active);
                (Theme::dim(c, 0.25), c, theme.text_primary, c)
            }
            PillKind::Toggle(false) => (
                theme.bg_elevated,
                theme.border_primary,
                theme.text_secondary,
                theme.text_tertiary,
            ),
        };
        let lead = match self.kind {
            PillKind::State(tone) => Some(
                crate::list::state_icon(tone)
                    .svg(9.0, theme.state_color(tone))
                    .flex_none()
                    .into_any_element(),
            ),
            PillKind::Toggle(on) => Some(
                div()
                    .flex_none()
                    .w(ui_px(9.0))
                    .text_color(glyph)
                    .child(if on { "✓" } else { "" })
                    .into_any_element(),
            ),
            _ => None,
        };
        let toggle = matches!(self.kind, PillKind::Toggle(_));
        let hover = theme.selection_bg;
        let mut pill = div()
            .id(id)
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(4.0))
            .px(ui_px(if toggle { 8.0 } else { 6.0 }))
            .when(toggle, |p| p.h(ui_px(22.0)).cursor_pointer())
            .rounded(ui_px(PILL_RADIUS))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_size(ui_px(11.0))
            .line_height(gpui::relative(1.4))
            .whitespace_nowrap()
            .children(lead)
            .children(self.glyph.clone().map(|g| div().text_color(glyph).child(g)))
            .children(
                self.key
                    .clone()
                    .map(|k| div().text_color(theme.text_tertiary).child(k)),
            )
            .child(div().text_color(text).child(self.text.clone()));
        if toggle && self.kind == PillKind::Toggle(false) {
            pill = pill.hover(move |s| s.bg(hover));
        }
        if let Some(tip) = self.tooltip.clone() {
            pill = pill.tooltip(move |_, cx| crate::TooltipText::build(tip.clone(), cx));
        }
        if let Some(href) = self.href.clone() {
            let strong = theme.text_secondary;
            pill = pill
                .cursor_pointer()
                .hover(move |s| s.border_color(strong))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&href);
                });
        }
        pill
    }
}
