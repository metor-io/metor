//! Toasts: short notices stacked in the window's bottom-right corner, such as an action that
//! failed, so they never cover the page's own header or controls.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Global, Pixels, SharedString, Window, canvas, div,
    prelude::*, px,
};
use web_time::Instant;

use crate::button::icon_button;
use crate::menu::MENU_RADIUS;
use crate::{Icon, StateTone, Theme, theme};

/// How long a toast that isn't a failure stays before it dismisses itself.
pub const TOAST_LIFETIME: Duration = Duration::from_secs(5);

/// The most toasts shown at once; a new one past it drops the oldest.
pub const MAX_TOASTS: usize = 4;

/// How long a dismissed toast takes to fade, the rest closing over it.
const TOAST_EXIT: Duration = crate::motion::SECTION_SLIDE;

/// The space over each toast.
const TOAST_GAP: f32 = 8.0;

/// The widest a toast grows before its message wraps.
const TOAST_WIDTH: f32 = 360.0;

/// One notice: its tone and message.
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub tone: StateTone,
    pub message: SharedString,
}

/// The window's toasts, oldest first. Failures stay until dismissed, since the reader may be
/// looking away; anything else leaves after [`TOAST_LIFETIME`].
#[derive(Default)]
pub struct Toasts {
    items: Vec<Toast>,
    /// Toasts fading out, with the time each left.
    leaving: Vec<(Toast, Instant)>,
    /// How tall each toast was last drawn, so the rest close over one that leaves.
    heights: Rc<RefCell<HashMap<u64, Pixels>>>,
    next: u64,
}

impl Global for Toasts {}

impl Toasts {
    /// The toasts shown now, oldest first.
    pub fn items(cx: &App) -> &[Toast] {
        cx.try_global::<Self>().map_or(&[], |t| &t.items)
    }

    /// Shows `message` in `tone`, and returns its id.
    pub fn push(tone: StateTone, message: impl Into<SharedString>, cx: &mut App) -> u64 {
        let toasts = cx.default_global::<Self>();
        let id = toasts.next;
        toasts.next += 1;
        toasts.items.push(Toast {
            id,
            tone,
            message: message.into(),
        });
        let over = toasts.items.len().saturating_sub(MAX_TOASTS);
        toasts.items.drain(..over);
        if tone != StateTone::Failure {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(TOAST_LIFETIME).await;
                cx.update(|cx| Self::dismiss(id, cx));
            })
            .detach();
        }
        cx.refresh_windows();
        id
    }

    /// Removes toast `id`, if it is still shown.
    pub fn dismiss(id: u64, cx: &mut App) {
        let motion = crate::motion::enabled(cx);
        let toasts = cx.default_global::<Self>();
        let Some(at) = toasts.items.iter().position(|t| t.id == id) else {
            return;
        };
        let toast = toasts.items.remove(at);
        if motion {
            toasts.leaving.push((toast, Instant::now()));
            cx.spawn(async move |cx| {
                cx.background_executor().timer(TOAST_EXIT).await;
                cx.update(|cx| Self::forget(id, cx));
            })
            .detach();
        } else {
            toasts.heights.borrow_mut().remove(&id);
        }
        cx.refresh_windows();
    }

    /// Drops toast `id` once it has faded out.
    fn forget(id: u64, cx: &mut App) {
        let toasts = cx.default_global::<Self>();
        toasts.leaving.retain(|(t, _)| t.id != id);
        toasts.heights.borrow_mut().remove(&id);
        cx.refresh_windows();
    }

    /// The stack, pinned to the bottom-right corner over the page, or nothing when empty.
    /// The root view draws it last, so it sits above the page.
    pub fn render(window: &mut Window, cx: &App) -> Option<AnyElement> {
        let toasts = cx.try_global::<Self>()?;
        if toasts.items.is_empty() && toasts.leaving.is_empty() {
            return None;
        }
        let theme = theme(cx);
        let motion = crate::motion::enabled(cx);
        // Ids count up, so they order toasts leaving among the ones that stay.
        let mut shown: Vec<(&Toast, Option<Instant>)> = toasts
            .items
            .iter()
            .map(|t| (t, None))
            .chain(toasts.leaving.iter().map(|(t, at)| (t, Some(*at))))
            .collect();
        shown.sort_by_key(|(t, _)| t.id);
        if !toasts.leaving.is_empty() {
            window.request_animation_frame();
        }
        let stack = shown.into_iter().fold(
            div()
                .absolute()
                .bottom(px(16.0))
                .right(px(16.0))
                .left(px(16.0))
                .flex()
                .flex_col()
                .items_end(),
            |stack, (toast, left)| {
                let (id, heights) = (toast.id, toasts.heights.clone());
                let measure = canvas(
                    move |bounds, _, _| {
                        heights.borrow_mut().insert(id, bounds.size.height);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full();
                // The gap is part of what closes.
                let slot = div()
                    .relative()
                    .flex_none()
                    .pt(px(TOAST_GAP))
                    .child(card(toast, &theme));
                if let Some(left) = left {
                    let t = (left.elapsed().as_secs_f32() / TOAST_EXIT.as_secs_f32()).min(1.0);
                    let height = toasts.heights.borrow().get(&id).copied();
                    return stack.child(slot.opacity(1.0 - t).when_some(height, |slot, h| {
                        slot.h(h * (1.0 - crate::motion::ease_out(t)))
                    }));
                }
                let slot = slot.child(measure);
                if motion {
                    stack.child(slot.with_animation(
                        ("toast-in", toast.id),
                        Animation::new(crate::motion::MENU_ENTER * 2),
                        |slot, t| slot.opacity(t).top(px(8.0 * (1.0 - t))),
                    ))
                } else {
                    stack.child(slot)
                }
            },
        );
        Some(stack.into_any_element())
    }
}

/// One toast's card: the tone's dot, the message, and a close button.
fn card(toast: &Toast, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let accent = theme.state_color(toast.tone);
    let id = toast.id;
    div()
        .id(("toast", id))
        .occlude()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .max_w(px(TOAST_WIDTH))
        .pl(px(12.0))
        .pr(px(4.0))
        .py(px(4.0))
        .rounded(px(MENU_RADIUS))
        .border_1()
        .border_color(Theme::dim(accent, 0.6))
        .bg(theme.bg_elevated)
        .shadow_lg()
        .text_size(px(12.0))
        .text_color(theme.text_primary)
        .child(
            div()
                .flex_none()
                .mt(px(9.0))
                .size(px(6.0))
                .rounded(px(1.0))
                .bg(accent),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .py(px(4.0))
                .line_height(px(16.0))
                .child(toast.message.clone()),
        )
        .child(
            crate::button::pressable(
                icon_button(
                    ("toast-close", id),
                    Icon::Close,
                    theme.text_tertiary,
                    gpui::transparent_black(),
                    "Dismiss",
                    24.0,
                ),
                theme,
            )
            .on_click(move |_, _, cx| Toasts::dismiss(id, cx)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn failures_stay_and_the_oldest_drops_past_the_cap(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            for n in 0..MAX_TOASTS + 1 {
                Toasts::push(StateTone::Failure, format!("failed {n}"), cx);
            }
            let shown: Vec<_> = Toasts::items(cx)
                .iter()
                .map(|t| t.message.clone())
                .collect();
            assert_eq!(shown.len(), MAX_TOASTS);
            assert_eq!(shown[0].as_ref(), "failed 1", "the oldest went");
            let first = Toasts::items(cx)[0].id;
            Toasts::dismiss(first, cx);
            assert_eq!(Toasts::items(cx).len(), MAX_TOASTS - 1);
        });
    }

    #[gpui::test]
    fn other_tones_leave_on_their_own(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| Toasts::push(StateTone::Success, "saved", cx));
        cx.executor()
            .advance_clock(TOAST_LIFETIME + Duration::from_millis(10));
        cx.run_until_parked();
        cx.update(|cx| assert!(Toasts::items(cx).is_empty()));
    }
}
