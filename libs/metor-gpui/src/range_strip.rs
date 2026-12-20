//! A strip of chips, such as a pull request's revisions, with a range between two of them: the
//! ends are handles and the chips between are tinted. A click picks the right end, a
//! shift-click the left.

use std::rc::Rc;

use gpui::{App, ElementId, IntoElement, RenderOnce, SharedString, Window, div, prelude::*};

use crate::{CONTROL_HEIGHT, Theme, TooltipText, theme, ui_px};

/// Called with the range a click picked, as `(left, right)` chip indices.
pub type OnRange = Rc<dyn Fn((usize, usize), &mut Window, &mut App)>;

/// One chip of a [`RangeStrip`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RangeChip {
    pub label: SharedString,
    /// Hover text, such as who pushed the revision and when.
    pub tooltip: Option<SharedString>,
    /// Struck through, such as a revision GitHub no longer has.
    pub struck: bool,
    /// Drawn in the accent, such as a revision pushed since the page opened.
    pub fresh: bool,
}

impl RangeChip {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    #[must_use]
    pub fn struck(mut self, struck: bool) -> Self {
        self.struck = struck;
        self
    }

    #[must_use]
    pub fn fresh(mut self, fresh: bool) -> Self {
        self.fresh = fresh;
        self
    }
}

/// The strip. The host owns the range.
#[derive(IntoElement)]
pub struct RangeStrip {
    id: ElementId,
    chips: Vec<RangeChip>,
    range: (usize, usize),
    on_pick: Option<OnRange>,
}

impl RangeStrip {
    /// A strip of `chips` with the range from chip `range.0` to chip `range.1`.
    pub fn new(id: impl Into<ElementId>, chips: Vec<RangeChip>, range: (usize, usize)) -> Self {
        Self {
            id: id.into(),
            chips,
            range,
            on_pick: None,
        }
    }

    #[must_use]
    pub fn on_pick(
        mut self,
        on_pick: impl Fn((usize, usize), &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_pick = Some(Rc::new(on_pick));
        self
    }

    /// The range after a click on chip `ix` of `count`, with shift for the left end.
    ///
    /// A click moves the right end there, and the left end below it if it was not already.
    /// A shift-click moves the left end, and the right end above it if it was not already.
    /// The first chip, the base, can only be a left end.
    pub fn pick(range: (usize, usize), ix: usize, shift: bool, count: usize) -> (usize, usize) {
        let last = count.saturating_sub(1);
        let ix = ix.min(last);
        match (shift, ix) {
            (false, 0) | (true, _) => {
                let right = match range.1 > ix {
                    true => range.1,
                    false => (ix + 1).min(last),
                };
                (ix.min(right.saturating_sub(1)), right)
            }
            (false, _) => (range.0.min(ix - 1), ix),
        }
    }
}

impl RenderOnce for RangeStrip {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let (left, right) = (
            self.range.0.min(self.range.1),
            self.range.0.max(self.range.1),
        );
        let count = self.chips.len();
        // Drawn as the selector is (a `Switch::choice` sunk into the header): a track, with the
        // range's ends raised as its knob and the revisions between them on a fainter band.
        let height = CONTROL_HEIGHT - 4.0;
        let inset = height / 7.0;
        let knob_radius = ui_px(height * 3.0 / 14.0 - inset);
        let band = Theme::dim(theme.bg_primary, 0.5);
        let chips = self.chips.into_iter().enumerate().map(|(ix, chip)| {
            let inside = (left..=right).contains(&ix);
            let handle = ix == left || ix == right;
            let on_pick = self.on_pick.clone();
            let range = self.range;
            let hover = theme.text_primary;
            let text = match (chip.fresh, inside) {
                (true, _) => theme.line_color,
                (_, true) => theme.text_primary,
                _ => theme.text_secondary,
            };
            let mut label = div()
                .id(ix)
                .h_full()
                .px(ui_px(height / 3.0))
                .flex()
                .items_center()
                .when(handle, |d| d.bg(theme.bg_primary))
                .when(inside && !handle, |d| d.bg(band))
                .when(ix == left, |d| d.rounded_l(knob_radius))
                .when(ix == right, |d| d.rounded_r(knob_radius))
                .text_color(text)
                .when(chip.struck, |d| d.line_through())
                .cursor_pointer()
                .hover(move |s| s.text_color(hover))
                .child(chip.label);
            if let Some(tip) = chip.tooltip {
                label = label.tooltip(move |_, cx| TooltipText::build(tip.clone(), cx));
            }
            if let Some(on_pick) = on_pick {
                label = label.on_click(move |event, window, cx| {
                    let shift = event.modifiers().shift;
                    on_pick(Self::pick(range, ix, shift, count), window, cx)
                });
            }
            label
        });
        div()
            .id(self.id)
            .flex()
            .flex_row()
            .flex_none()
            .h(ui_px(height))
            .p(ui_px(inset))
            .rounded(ui_px(height * 3.0 / 14.0))
            .bg(theme.bg_secondary)
            .text_size(ui_px(height * 11.0 / 24.0))
            .line_height(gpui::relative(1.0))
            .whitespace_nowrap()
            .children(chips)
    }
}

#[cfg(test)]
mod tests {
    use super::RangeStrip;

    #[test]
    fn clicks_move_the_right_end_and_shift_clicks_the_left() {
        // base v1 v2 v3 v4, showing base → v4.
        let range = (0, 4);
        assert_eq!(RangeStrip::pick(range, 2, false, 5), (0, 2));
        assert_eq!(RangeStrip::pick(range, 3, true, 5), (3, 4));
        // A right end at or below the left pulls the left down.
        assert_eq!(RangeStrip::pick((3, 4), 2, false, 5), (1, 2));
        // A left end at or above the right pushes the right up.
        assert_eq!(RangeStrip::pick((1, 2), 3, true, 5), (3, 4));
        // The last chip can't be a left end: it takes the one below.
        assert_eq!(RangeStrip::pick((1, 2), 4, true, 5), (3, 4));
        // The base is only ever a left end.
        assert_eq!(RangeStrip::pick((2, 3), 0, false, 5), (0, 3));
    }
}
