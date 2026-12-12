//! Helpers for drags that outgrow their viewport.

use gpui::{Axis, Bounds, Pixels, Point, ScrollHandle, UniformListScrollHandle, Window, px};
use web_time::{Duration, Instant};

/// How close to a viewport's edge, in pixels, a drag's pointer starts it scrolling. The same
/// distance outside the edge still scrolls, at full speed.
pub const EDGE_ZONE: f32 = 48.0;

/// The fastest an edge scroll moves, in pixels a second, reached at the edge itself.
pub const EDGE_SPEED: f32 = 1200.0;

/// The longest step one frame may take, so a stalled frame doesn't jump the view.
const MAX_STEP: Duration = Duration::from_millis(50);

/// The step the first frame of a scroll takes, before there is a previous frame to measure from.
const FIRST_STEP: Duration = Duration::from_millis(16);

/// Scrolls a viewport along one axis while a drag holds the pointer near its edge.
///
/// Call [`scroll`](Self::scroll) (or [`scroll_list`](Self::scroll_list) for a
/// `uniform_list`) from the dragging view's `render` with the pointer and the viewport's
/// bounds. While the pointer stays within [`EDGE_ZONE`] of an edge it moves the handle, faster
/// nearer the edge, and asks for another frame with `request_animation_frame`, so the view
/// keeps scrolling while the pointer holds still. The speed is per second, so the scroll is as
/// fast at 30 frames a second as at 120.
#[derive(Clone, Debug)]
pub struct EdgeScroll {
    axis: Axis,
    /// When the last step was taken, while a scroll is under way.
    last: Option<Instant>,
}

impl EdgeScroll {
    /// An edge scroll along `axis`.
    pub fn new(axis: Axis) -> Self {
        Self { axis, last: None }
    }

    /// The signed speed, in pixels a second, for a pointer at `pointer` along a viewport from
    /// `start` to `end`: negative toward `start`, positive toward `end`, and 0 away from both
    /// edges or further than [`EDGE_ZONE`] outside them. It rises linearly to [`EDGE_SPEED`]
    /// at the edge and stays there outside it.
    pub fn speed(pointer: f32, start: f32, end: f32) -> f32 {
        let ramp = |inside: f32| {
            if inside <= -EDGE_ZONE || inside >= EDGE_ZONE {
                0.0
            } else {
                EDGE_SPEED * (1.0 - inside.max(0.0) / EDGE_ZONE)
            }
        };
        let (to_start, to_end) = (pointer - start, end - pointer);
        // A viewport narrower than two zones has both edges in reach: the nearer one wins.
        if to_start <= to_end {
            -ramp(to_start)
        } else {
            ramp(to_end)
        }
    }

    /// Steps `handle` for this frame, given the pointer and the viewport's on-screen bounds,
    /// both in window coordinates. Returns whether it scrolled; when it did, it has asked for
    /// another frame. A pointer beyond the zone across the axis, such as beside a column
    /// rather than below it, doesn't scroll.
    pub fn scroll(
        &mut self,
        handle: &ScrollHandle,
        pointer: Point<Pixels>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> bool {
        let (along, start, end, across, cross_start, cross_end) = match self.axis {
            Axis::Horizontal => (
                pointer.x,
                bounds.left(),
                bounds.right(),
                pointer.y,
                bounds.top(),
                bounds.bottom(),
            ),
            Axis::Vertical => (
                pointer.y,
                bounds.top(),
                bounds.bottom(),
                pointer.x,
                bounds.left(),
                bounds.right(),
            ),
        };
        let zone = px(EDGE_ZONE);
        let speed = if across < cross_start - zone || across > cross_end + zone {
            0.0
        } else {
            Self::speed(f32::from(along), f32::from(start), f32::from(end))
        };
        if speed == 0.0 {
            self.stop();
            return false;
        }
        let now = Instant::now();
        let step = self
            .last
            .map_or(FIRST_STEP, |last| now.duration_since(last).min(MAX_STEP));
        self.last = Some(now);

        let offset = handle.offset();
        let max = handle.max_offset();
        let delta = px(speed * step.as_secs_f32());
        let mut next = offset;
        match self.axis {
            Axis::Horizontal => next.x = (offset.x - delta).clamp(-max.x, px(0.0)),
            Axis::Vertical => next.y = (offset.y - delta).clamp(-max.y, px(0.0)),
        }
        if next == offset {
            // Already against the end it is heading for.
            self.stop();
            return false;
        }
        handle.set_offset(next);
        window.request_animation_frame();
        true
    }

    /// [`scroll`](Self::scroll) for a `uniform_list`'s handle.
    pub fn scroll_list(
        &mut self,
        handle: &UniformListScrollHandle,
        pointer: Point<Pixels>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> bool {
        let base = handle.0.borrow().base_handle.clone();
        self.scroll(&base, pointer, bounds, window)
    }

    /// Ends the scroll under way, such as when the drag ends. The next step starts afresh.
    pub fn stop(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_speed_rises_toward_each_edge() {
        let (start, end) = (100.0, 600.0);
        // Away from both edges.
        assert_eq!(EdgeScroll::speed(350.0, start, end), 0.0);
        assert_eq!(EdgeScroll::speed(start + EDGE_ZONE, start, end), 0.0);
        // Halfway into the zone is half speed, toward the start.
        assert_eq!(
            EdgeScroll::speed(start + EDGE_ZONE / 2.0, start, end),
            -EDGE_SPEED / 2.0
        );
        // At the edge and just outside it, full speed.
        assert_eq!(EdgeScroll::speed(start, start, end), -EDGE_SPEED);
        assert_eq!(EdgeScroll::speed(start - 10.0, start, end), -EDGE_SPEED);
        // Far outside, nothing.
        assert_eq!(EdgeScroll::speed(start - EDGE_ZONE, start, end), 0.0);
        // The end mirrors the start.
        assert_eq!(
            EdgeScroll::speed(end - EDGE_ZONE / 4.0, start, end),
            EDGE_SPEED * 0.75
        );
        assert_eq!(EdgeScroll::speed(end + 1.0, start, end), EDGE_SPEED);
    }

    #[test]
    fn a_narrow_viewport_scrolls_toward_the_nearer_edge() {
        assert!(EdgeScroll::speed(110.0, 100.0, 150.0) < 0.0);
        assert!(EdgeScroll::speed(140.0, 100.0, 150.0) > 0.0);
    }

    #[gpui::test]
    fn a_held_pointer_scrolls_until_the_end(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, IntoElement, Render, Styled, div, prelude::*, size};

        /// A 200px viewport over 1,000px of content, edge-scrolled toward `pointer` once per
        /// frame, against the viewport's last painted bounds.
        struct Host {
            handle: ScrollHandle,
            edge: EdgeScroll,
            pointer: Option<Point<Pixels>>,
            scrolled: bool,
        }
        impl Render for Host {
            fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                if let Some(pointer) = self.pointer {
                    // Every frame takes the first frame's step, however fast the test runs.
                    self.edge.stop();
                    let bounds = self.handle.bounds();
                    self.scrolled = self.edge.scroll(&self.handle, pointer, bounds, window);
                }
                div()
                    .id("edge-host")
                    .size(px(200.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.handle)
                    .child(div().w_full().h(px(1_000.0)))
            }
        }

        let handle = ScrollHandle::new();
        let (host, cx) = cx.add_window_view(|_, _| Host {
            handle: handle.clone(),
            edge: EdgeScroll::new(Axis::Vertical),
            pointer: None,
            scrolled: false,
        });
        cx.refresh().unwrap();
        let bounds = handle.bounds();
        assert_eq!(bounds.size, size(px(200.0), px(200.0)));

        let point_at = |pointer, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| host.update(cx, |host, _| host.pointer = Some(pointer)));
        };
        point_at(
            gpui::point(bounds.left() + px(100.0), bounds.bottom() - px(1.0)),
            cx,
        );
        let mut frames = 0;
        loop {
            cx.refresh().unwrap();
            if !cx.update(|_, cx| host.read(cx).scrolled) {
                break;
            }
            frames += 1;
            assert!(frames < 1_000, "the scroll stops at the end");
        }
        assert!(frames > 1, "the scroll takes several frames");
        assert_eq!(handle.offset().y, -handle.max_offset().y);

        // Beside the viewport, past the zone, nothing moves.
        point_at(gpui::point(bounds.right() + px(100.0), bounds.top()), cx);
        cx.refresh().unwrap();
        assert!(!cx.update(|_, cx| host.read(cx).scrolled));
        assert_eq!(handle.offset().y, -handle.max_offset().y);
    }
}
