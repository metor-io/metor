//! A segmented progress bar: how many of a set of items are in each state, as colored
//! segments sized by count, such as the tasks of a job and every job below it.

use gpui::{Div, SharedString, div, prelude::*};

use crate::{StateTone, Theme, ui_px};

/// Counts by state, drawn as one bar. Segments show in the order given; empty ones are left
/// out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgressBar {
    pub segments: Vec<(StateTone, u32)>,
}

impl ProgressBar {
    pub fn new(segments: Vec<(StateTone, u32)>) -> Self {
        Self { segments }
    }

    /// Everything counted.
    pub fn total(&self) -> u32 {
        self.segments.iter().map(|(_, n)| n).sum()
    }

    /// The count in tones that have ended: success, failure, cancelled and skipped.
    pub fn finished(&self) -> u32 {
        self.segments
            .iter()
            .filter(|(tone, _)| {
                matches!(
                    tone,
                    StateTone::Success
                        | StateTone::Failure
                        | StateTone::Cancelled
                        | StateTone::Skipped
                )
            })
            .map(|(_, n)| n)
            .sum()
    }

    /// `finished/total`, as shown beside the bar.
    pub fn label(&self) -> SharedString {
        format!("{}/{}", self.finished(), self.total()).into()
    }

    /// The bar, `width` wide: a pill-colored track with a segment per state. Waiting states
    /// are drawn faintly, so the bar reads as filling up.
    pub fn render(&self, width: f32, theme: &Theme) -> Div {
        let height = 6.0;
        let total = self.total().max(1) as f32;
        self.segments.iter().filter(|(_, n)| *n > 0).fold(
            div()
                .flex_none()
                .w(ui_px(width))
                .h(ui_px(height))
                .flex()
                .flex_row()
                .overflow_hidden()
                .rounded(ui_px(height / 2.0))
                .bg(theme.pill_bg),
            |bar, (tone, n)| {
                let color = theme.state_color(*tone);
                let color = match tone {
                    StateTone::Queued | StateTone::Idle => Theme::dim(color, 0.35),
                    _ => color,
                };
                bar.child(
                    div()
                        .flex_none()
                        .h_full()
                        .w(ui_px(width * *n as f32 / total))
                        .bg(color),
                )
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_counts_ended_tones_only() {
        let bar = ProgressBar::new(vec![
            (StateTone::Success, 3),
            (StateTone::Failure, 1),
            (StateTone::Active, 2),
            (StateTone::Queued, 4),
        ]);
        assert_eq!((bar.finished(), bar.total()), (4, 10));
        assert_eq!(bar.label().as_ref(), "4/10");
    }
}
