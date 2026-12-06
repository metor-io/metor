//! A segmented progress bar: how many of a set of items are in each state, as colored
//! segments sized by count, such as the tasks of a job and every job below it.

use std::time::Duration;

use gpui::{Animation, AnimationExt, Div, SharedString, div, pattern_slash, prelude::*};

use crate::{StateTone, Theme, ui_px};

/// Counts by state, drawn as one bar. Segments show in the order given; empty ones are left
/// out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgressBar {
    pub segments: Vec<(StateTone, u32)>,
    /// Whether running segments pulse; they hold still when motion is turned down.
    pub pulse: bool,
}

impl ProgressBar {
    pub fn new(segments: Vec<(StateTone, u32)>) -> Self {
        Self {
            segments,
            pulse: false,
        }
    }

    /// Let running segments pulse, unless `cx`'s motion preference turns it down.
    pub fn pulse(mut self, cx: &gpui::App) -> Self {
        self.pulse = crate::motion::enabled(cx);
        self
    }

    /// Everything counted.
    pub fn total(&self) -> u32 {
        self.segments.iter().map(|(_, n)| n).sum()
    }

    /// The count in tones that have ended: success, failure, cancelled, skipped and allowed.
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
                        | StateTone::Allowed
                )
            })
            .map(|(_, n)| n)
            .sum()
    }

    /// `finished/total`, as shown beside the bar.
    pub fn label(&self) -> SharedString {
        format!("{}/{}", self.finished(), self.total()).into()
    }

    /// The bar, `width` wide: a bordered track in the control look (D231) with a segment per
    /// state. Waiting states
    /// are drawn faintly and running ones at half strength, pulsing if [`pulse`](Self::pulse)
    /// is set, so only finished work reads as filled. Allowed failures are hatched.
    pub fn render(&self, width: f32, theme: &Theme) -> Div {
        let height = 8.0;
        let total = self.total().max(1) as f32;
        // Inside the 1 px border on each side.
        let inner = width - 2.0;
        let pulse = self.pulse;
        self.segments
            .iter()
            .filter(|(_, n)| *n > 0)
            .enumerate()
            .fold(
                div()
                    .flex_none()
                    .w(ui_px(width))
                    .h(ui_px(height))
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .rounded(ui_px(crate::row::PILL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_elevated),
                |bar, (ix, (tone, n))| {
                    let color = theme.state_color(*tone);
                    let segment = div()
                        .flex_none()
                        .h_full()
                        .w(ui_px(inner * *n as f32 / total));
                    let segment = match tone {
                        StateTone::Queued | StateTone::Idle => {
                            segment.bg(Theme::dim(color, 0.35)).into_any_element()
                        }
                        StateTone::Allowed => segment
                            .bg(Theme::dim(theme.state_color(StateTone::Failure), 0.25))
                            .child(div().size_full().bg(pattern_slash(color, 1.5, 3.0)))
                            .into_any_element(),
                        StateTone::Active if pulse => segment
                            .with_animation(
                                ("progress-pulse", ix),
                                Animation::new(Duration::from_millis(1400))
                                    .repeat()
                                    .with_easing(gpui::pulsating_between(0.3, 0.8)),
                                move |el, alpha| el.bg(Theme::dim(color, alpha)),
                            )
                            .into_any_element(),
                        StateTone::Active => segment.bg(Theme::dim(color, 0.55)).into_any_element(),
                        _ => segment.bg(color).into_any_element(),
                    };
                    bar.child(segment)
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

    #[test]
    fn allowed_failures_count_as_done() {
        let bar = ProgressBar::new(vec![(StateTone::Success, 4), (StateTone::Allowed, 1)]);
        assert_eq!(bar.label().as_ref(), "5/5");
    }
}
