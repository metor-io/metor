use std::rc::Rc;

use gpui::{
    App, Axis, Bounds, DispatchPhase, ElementId, HitboxBehavior, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollHandle, Window, canvas, div,
    prelude::*, px,
};

use crate::theme;

const TRACK_SIZE: f32 = 8.0;
const THUMB_SIZE: f32 = 6.0;
const THUMB_RADIUS: f32 = 3.0;
const MIN_THUMB: f32 = 25.0;
const TRACK_MARGIN: f32 = 1.0;

/// What an interactive scrollbar tells its host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollbarEvent {
    /// The thumb was grabbed, or the track pressed. Hosts whose content height changes as it
    /// is measured, such as a gpui `list`, freeze it until [`DragEnded`](Self::DragEnded).
    DragStarted,
    /// Scroll to this offset, in pixels into the content, already clamped.
    Scrolled(f32),
    /// The button was released.
    DragEnded,
}

/// Called with each [`ScrollbarEvent`].
pub type OnScrollbar = Rc<dyn Fn(ScrollbarEvent, &mut Window, &mut App)>;

/// A scrollbar rendered absolutely within a `relative()` parent.
///
/// By default it only shows where the view is, and the host handles wheel events itself.
/// [`on_event`](Self::on_event) makes it draggable: pressing the track jumps the thumb there,
/// and dragging the thumb scrolls, following the pointer outside the bar until release.
#[derive(IntoElement)]
pub struct Scrollbar {
    axis: Axis,
    span: Span,
    interactive: Option<(ElementId, OnScrollbar)>,
}

/// The sizes a scrollbar shows, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    viewport: f32,
    content: f32,
    offset: f32,
}

impl Span {
    fn max_scroll(self) -> f32 {
        (self.content - self.viewport).max(0.0)
    }

    /// The thumb's length and its offset along a track `track` long.
    fn thumb(self, track: f32) -> (f32, f32) {
        let thumb_frac = (self.viewport / self.content).min(1.0);
        let thumb_len = (track * thumb_frac).max(MIN_THUMB).min(track);
        let scroll_frac = self.offset.clamp(0.0, self.max_scroll()) / self.max_scroll();
        (thumb_len, scroll_frac * (track - thumb_len))
    }

    /// Content pixels per pixel of thumb travel along a track `track` long.
    fn per_px(self, track: f32) -> f32 {
        let (thumb_len, _) = self.thumb(track);
        self.max_scroll() / (track - thumb_len).max(1.0)
    }

    /// The content offset that puts the thumb's start at `at` along a track `track` long.
    fn offset_for(self, at: f32, track: f32) -> f32 {
        (at * self.per_px(track)).clamp(0.0, self.max_scroll())
    }
}

/// Where a drag started: the pointer along the axis, and the offset then.
#[derive(Clone, Copy, Debug)]
struct Grab {
    pointer: f32,
    offset: f32,
}

impl Scrollbar {
    /// Build an indicator for `axis`.
    ///
    /// All sizes are in pixels. `offset` is the positive distance the
    /// viewport has been scrolled into the content.
    pub fn new(axis: Axis, viewport: f32, content: f32, offset: f32) -> Self {
        Self {
            axis,
            span: Span {
                viewport,
                content,
                offset,
            },
            interactive: None,
        }
    }

    /// Makes the bar draggable, reporting to `handler`. `id` keys the drag between frames, so
    /// it must be stable and unique within the host.
    pub fn on_event(
        mut self,
        id: impl Into<ElementId>,
        handler: impl Fn(ScrollbarEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive = Some((id.into(), Rc::new(handler)));
        self
    }

    /// A draggable bar for a scrolling element tracked by `handle`, such as a `div` with
    /// `track_scroll` or a `uniform_list`'s base handle.
    ///
    /// It reads the handle as it paints, so it shows where the content is in that same frame,
    /// however it was scrolled. It must come after the scrolling element in their `relative()`
    /// parent, and `id` must be unique within the host.
    pub fn following(
        id: impl Into<ElementId>,
        axis: Axis,
        handle: &ScrollHandle,
    ) -> FollowingScrollbar {
        FollowingScrollbar {
            id: id.into(),
            axis,
            handle: handle.clone(),
        }
    }

    /// `true` when content overflows the viewport and the bar should render.
    pub fn visible(&self) -> bool {
        self.span.content > self.span.viewport
    }
}

/// `p`'s coordinate along `axis`.
fn along(axis: Axis, p: Point<Pixels>) -> f32 {
    f32::from(match axis {
        Axis::Vertical => p.y,
        Axis::Horizontal => p.x,
    })
}

/// Listens for presses on the track `bounds` and for the drag that follows, anywhere in the
/// window, until the button is released.
fn listen(
    axis: Axis,
    span: Span,
    bounds: Bounds<Pixels>,
    grab: gpui::Entity<Option<Grab>>,
    handler: OnScrollbar,
    window: &mut Window,
) {
    let track = along(axis, Point::new(bounds.size.width, bounds.size.height));
    let start = along(axis, bounds.origin);
    {
        let (handler, grab) = (handler.clone(), grab.clone());
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || e.button != MouseButton::Left
                || !bounds.contains(&e.position)
            {
                return;
            }
            let at = along(axis, e.position) - start;
            let (thumb_len, thumb_at) = span.thumb(track);
            // A press beside the thumb centers it there first.
            let offset = if (thumb_at..thumb_at + thumb_len).contains(&at) {
                span.offset
            } else {
                span.offset_for(at - thumb_len / 2.0, track)
            };
            grab.update(cx, |g, cx| {
                *g = Some(Grab {
                    pointer: along(axis, e.position),
                    offset,
                });
                cx.notify();
            });
            handler(ScrollbarEvent::DragStarted, window, cx);
            if offset != span.offset {
                handler(ScrollbarEvent::Scrolled(offset), window, cx);
            }
            cx.stop_propagation();
        });
    }
    {
        let (handler, grab) = (handler.clone(), grab.clone());
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || e.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let Some(from) = *grab.read(cx) else {
                return;
            };
            let moved = along(axis, e.position) - from.pointer;
            let offset = (from.offset + moved * span.per_px(track)).clamp(0.0, span.max_scroll());
            handler(ScrollbarEvent::Scrolled(offset), window, cx);
        });
    }
    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture
            || e.button != MouseButton::Left
            || grab.read(cx).is_none()
        {
            return;
        }
        grab.update(cx, |g, cx| {
            *g = None;
            cx.notify();
        });
        handler(ScrollbarEvent::DragEnded, window, cx);
    });
}

impl gpui::RenderOnce for Scrollbar {
    fn render(self, window: &mut gpui::Window, cx: &mut gpui::App) -> impl IntoElement {
        if !self.visible() {
            return div().into_any_element();
        }

        let theme = theme(cx);
        let grab = self
            .interactive
            .as_ref()
            .map(|(id, _)| window.use_keyed_state(id.clone(), cx, |_, _| None::<Grab>));
        let dragging = grab.as_ref().is_some_and(|g| g.read(cx).is_some());
        let thumb_color = theme
            .text_tertiary
            .opacity(if dragging { 0.8 } else { 0.4 });

        // The thumb is laid out against the viewport, which the track spans.
        let (thumb_len, thumb_offset) = self.span.thumb(self.span.viewport);
        let thumb = div().absolute().bg(thumb_color).rounded(px(THUMB_RADIUS));

        let (track, thumb) = match self.axis {
            Axis::Vertical => (
                div()
                    .absolute()
                    .top_0()
                    .right(px(TRACK_MARGIN))
                    .w(px(TRACK_SIZE))
                    .h_full(),
                thumb
                    .top(px(thumb_offset))
                    .right(px((TRACK_SIZE - THUMB_SIZE) / 2.0))
                    .w(px(THUMB_SIZE))
                    .h(px(thumb_len)),
            ),
            Axis::Horizontal => (
                div()
                    .absolute()
                    .bottom(px(TRACK_MARGIN))
                    .left_0()
                    .w_full()
                    .h(px(TRACK_SIZE)),
                thumb
                    .left(px(thumb_offset))
                    .bottom(px((TRACK_SIZE - THUMB_SIZE) / 2.0))
                    .w(px(thumb_len))
                    .h(px(THUMB_SIZE)),
            ),
        };

        let (Some((_, handler)), Some(grab)) = (self.interactive, grab) else {
            return track.child(thumb).into_any_element();
        };
        let hover = theme.text_tertiary.opacity(0.6);
        let (axis, span) = (self.axis, self.span);
        let events = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| listen(axis, span, bounds, grab, handler, window),
        )
        .absolute()
        .size_full();
        track
            .child(events)
            .child(thumb.when(!dragging, |t| t.hover(move |s| s.bg(hover))))
            .into_any_element()
    }
}

/// The bar [`Scrollbar::following`] makes.
#[derive(IntoElement)]
pub struct FollowingScrollbar {
    id: ElementId,
    axis: Axis,
    handle: ScrollHandle,
}

impl gpui::RenderOnce for FollowingScrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let grab = window.use_keyed_state(self.id, cx, |_, _| None::<Grab>);
        let color = theme(cx).text_tertiary;
        let (axis, handle) = (self.axis, self.handle);
        let track = div().absolute();
        let track = match axis {
            Axis::Vertical => track
                .top_0()
                .right(px(TRACK_MARGIN))
                .w(px(TRACK_SIZE))
                .h_full(),
            Axis::Horizontal => track
                .left_0()
                .bottom(px(TRACK_MARGIN))
                .w_full()
                .h(px(TRACK_SIZE)),
        };
        let of = move |size: gpui::Size<Pixels>| along(axis, Point::new(size.width, size.height));
        track.child(
            canvas(
                {
                    let handle = handle.clone();
                    move |bounds, window, _| {
                        let viewport = of(handle.bounds().size);
                        let span = Span {
                            viewport,
                            content: viewport + along(axis, handle.max_offset()),
                            offset: -along(axis, handle.offset()),
                        };
                        // Nothing to scroll leaves the pointer to what is underneath.
                        (viewport > 0.0 && span.max_scroll() > 0.0)
                            .then(|| (span, window.insert_hitbox(bounds, HitboxBehavior::Normal)))
                    }
                },
                move |bounds, state, window, cx| {
                    let Some((span, hitbox)) = state else {
                        return;
                    };
                    let (len, at) = span.thumb(of(bounds.size));
                    let inset = px((TRACK_SIZE - THUMB_SIZE) / 2.0);
                    let thumb = match axis {
                        Axis::Vertical => Bounds::new(
                            bounds.origin + gpui::point(inset, px(at)),
                            gpui::size(px(THUMB_SIZE), px(len)),
                        ),
                        Axis::Horizontal => Bounds::new(
                            bounds.origin + gpui::point(px(at), inset),
                            gpui::size(px(len), px(THUMB_SIZE)),
                        ),
                    };
                    let hovered = hitbox.is_hovered(window);
                    let opacity = match (grab.read(cx).is_some(), hovered) {
                        (true, _) => 0.8,
                        (false, true) => 0.6,
                        (false, false) => 0.4,
                    };
                    window.paint_quad(
                        gpui::fill(thumb, color.opacity(opacity)).corner_radii(px(THUMB_RADIUS)),
                    );
                    // The hover shows without the host having to repaint for anything else.
                    window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, _| {
                        if phase == DispatchPhase::Capture && hitbox.is_hovered(window) != hovered {
                            window.refresh();
                        }
                    });
                    let scroll: OnScrollbar = Rc::new(move |event, window, _| {
                        if let ScrollbarEvent::Scrolled(offset) = event {
                            let mut to = handle.offset();
                            match axis {
                                Axis::Vertical => to.y = px(-offset),
                                Axis::Horizontal => to.x = px(-offset),
                            }
                            handle.set_offset(to);
                        }
                        window.refresh();
                    });
                    listen(axis, span, bounds, grab, scroll, window);
                },
            )
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumb_tracks_the_offset_and_maps_back() {
        let span = Span {
            viewport: 100.0,
            content: 400.0,
            offset: 150.0,
        };
        let (len, at) = span.thumb(100.0);
        assert_eq!(len, 25.0);
        assert_eq!(at, 37.5);
        assert_eq!(span.offset_for(at, 100.0), 150.0);
        // Past either end clamps.
        assert_eq!(span.offset_for(-10.0, 100.0), 0.0);
        assert_eq!(span.offset_for(500.0, 100.0), 300.0);
    }
}
