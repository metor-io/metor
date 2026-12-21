//! Mechanics shared by the GPU-backed plots (`time_series`, `xy_plot`,
//! `list_plot`, `spectrogram`).
//!
//! The line-plot entities keep their own struct shapes — the inspector
//! reflects a different set of fields for each (multi-axis vs. flat scalar
//! overrides) — but their tracker bookkeeping, frame canvas, chrome painters,
//! gestures and LoD selection are the same, so they live here.

use crate::theme::PanelThemeExt;
use std::collections::{HashMap, HashSet};

use gpui::{
    Bounds, Context, Entity, EntityId, Hsla, IntoElement, MouseButton, Pixels, Point, Rems,
    SharedString, Styled, Task, TextAlign, TextRun, WeakEntity, Window, canvas, div, point,
    prelude::*, px,
};

use crate::views::time_series::{
    LABEL_FONT_SIZE, Override, PlotBounds, PlotFrame, PlotRenderState, ReadbackHandle,
};
use metor_gpui::{Theme, ui_px, ui_scale};

pub(crate) mod chrome;
mod legend;
pub(crate) mod lod;
mod numeric;
mod pan_zoom;

pub(crate) use legend::PlotLegend;
pub use numeric::{NumericLinePlot, NumericPlot};
pub(crate) use pan_zoom::PanZoom;

/// Build the common interactive plot legend.
///
/// `notify` is the line-plot entity whose renderer and bounds cache need to
/// be refreshed after a trace visibility change.
pub fn plot_legend<T: 'static, N: 'static>(
    traces: &[Entity<T>],
    notify: Entity<N>,
    left: Rems,
    describe: fn(&T) -> (SharedString, Hsla, bool),
    toggle_visible: fn(&mut T),
    cx: &gpui::App,
) -> impl IntoElement {
    let theme = metor_gpui::theme(cx);
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_1()
        .gap_y_0()
        .pl(left)
        .pb_1()
        // Tint only: the plot frosts the legend's area along with its
        // gutters (see `chrome::paint_axis_backdrop`), so the blurs meet
        // without a seam.
        .bg(theme.plot_chrome_bg());

    for trace_entity in traces {
        let trace = trace_entity.read(cx);
        let (label, trace_color, visible) = describe(trace);
        let opacity = if visible { 1.0 } else { 0.3 };
        let color = Theme::dim(trace_color, opacity);
        let text_color = Theme::dim(theme.text_secondary, opacity);
        let toggle_target = trace_entity.clone();
        let inspect_target = trace_entity.clone();
        let notify = notify.clone();

        row = row.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                    toggle_target.update(cx, |trace, cx| {
                        toggle_visible(trace);
                        cx.notify();
                    });
                    notify.update(cx, |_, cx| cx.notify());
                })
                .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    window.dispatch_action(
                        Box::new(crate::inspector::InspectEntity {
                            entity: inspect_target.clone().into_any(),
                            position: event.position,
                        }),
                        cx,
                    );
                })
                .child(
                    div()
                        .w(ui_px(10.0))
                        .h(ui_px(10.0))
                        .rounded(px(2.0))
                        .bg(color),
                )
                .child(
                    div()
                        .text_size(ui_px(LABEL_FONT_SIZE))
                        .text_color(text_color)
                        .child(label),
                ),
        );
    }

    row
}

/// Paint a value axis's tick labels, each at the vertical centre given
/// beside its value and placed horizontally by `x` from its shaped width.
/// When the labels are offsets from a shared base, the base sits at `top`
/// and a tick label it would overlap is left out.
pub fn paint_y_value_labels(
    ticks: &[(f64, Pixels)],
    top: Pixels,
    x: impl Fn(Pixels) -> Pixels,
    color: Hsla,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let values: Vec<f64> = ticks.iter().map(|(value, _)| *value).collect();
    let labels = crate::views::format::axis_labels(&values);
    let font_size = label_font_size(window);
    let clear_below = labels.base.as_ref().map(|base| {
        let base = shape_label(base.clone(), color, window, cx);
        paint_shaped(&base, point(x(base.width), top), window, cx);
        top + font_size * 1.5
    });
    for ((_, y), text) in ticks.iter().zip(labels.ticks) {
        if clear_below.is_some_and(|clear| *y < clear) {
            continue;
        }
        let label = shape_label(text, color, window, cx);
        paint_shaped(
            &label,
            point(x(label.width), *y - font_size / 2.0),
            window,
            cx,
        );
    }
}

/// Paint a value axis's tick labels centred under the horizontal positions
/// given beside their values, along `y`. When the labels are offsets from a
/// shared base, the base ends at `right` and a tick label it would overlap
/// is left out.
pub fn paint_x_value_labels(
    ticks: &[(f64, Pixels)],
    y: Pixels,
    right: Pixels,
    color: Hsla,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let values: Vec<f64> = ticks.iter().map(|(value, _)| *value).collect();
    let labels = crate::views::format::axis_labels(&values);
    let gap = label_font_size(window) / 2.0;
    let clear_right = labels.base.as_ref().map(|base| {
        let base = shape_label(base.clone(), color, window, cx);
        let left = right - base.width;
        paint_shaped(&base, point(left, y), window, cx);
        left - gap
    });
    for ((_, x), text) in ticks.iter().zip(labels.ticks) {
        let label = shape_label(text, color, window, cx);
        let left = *x - label.width / 2.0;
        if clear_right.is_some_and(|clear| left + label.width > clear) {
            continue;
        }
        paint_shaped(&label, point(left, y), window, cx);
    }
}

/// Shape and paint a label, allowing its final position to depend on the
/// shaped width. Time-series uses this for its non-numeric X labels.
pub fn paint_text_label(
    text: impl Into<SharedString>,
    color: Hsla,
    origin: impl FnOnce(Pixels, Pixels) -> Point<Pixels>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let font_size = label_font_size(window);
    let shaped = shape_label(text.into(), color, window, cx);
    paint_shaped(&shaped, origin(shaped.width, font_size), window, cx);
}

/// The inherited text style in the UI font. Plot chrome is painted from
/// closures that can run outside the element tree, where the window's text
/// style is gpui's default, whose `.SystemUIFont` exists only on desktop.
pub(crate) fn ui_font(window: &Window, cx: &gpui::App) -> gpui::Font {
    let mut font = window.text_style().font();
    font.family = metor_gpui::font_family(cx);
    font
}

fn label_font_size(window: &Window) -> Pixels {
    px(LABEL_FONT_SIZE * ui_scale(window))
}

fn shape_label(
    text: SharedString,
    color: Hsla,
    window: &mut Window,
    cx: &gpui::App,
) -> gpui::ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: ui_font(window, cx),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let font_size = label_font_size(window);
    window
        .text_system()
        .shape_line(text, font_size, &[run], None)
}

fn paint_shaped(
    shaped: &gpui::ShapedLine,
    origin: Point<Pixels>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let font_size = label_font_size(window);
    let _ = shaped.paint(origin, font_size, TextAlign::Left, None, window, cx);
}

/// Sync the tracker and task maps to the current `traces`: drop entries whose
/// trace disappeared, then `make` a tracker for each newly-added trace.
///
/// Keyed by [`EntityId`] so reordering `traces` leaves live tasks untouched.
pub fn reconcile_trackers<Tr: 'static, K>(
    traces: &[Entity<Tr>],
    tracking: &mut HashMap<EntityId, K>,
    tasks: &mut HashMap<EntityId, Task<()>>,
    mut make: impl FnMut(EntityId, &Entity<Tr>) -> (K, Task<()>),
) {
    let current: HashSet<EntityId> = traces.iter().map(|e| e.entity_id()).collect();
    tracking.retain(|id, _| current.contains(id));
    tasks.retain(|id, _| current.contains(id));
    for trace in traces {
        let id = trace.entity_id();
        if let std::collections::hash_map::Entry::Vacant(slot) = tracking.entry(id) {
            let (state, task) = make(id, trace);
            slot.insert(state);
            tasks.insert(id, task);
        }
    }
}

/// Point each trace's back-reference at `cx`'s entity, so the trace's
/// inspector page can reach its plot (to rebind, or list sibling axes).
///
/// Mutating without notifying cannot re-enter reconcile: the plots do not
/// observe their traces.
pub(crate) fn link_traces<T: 'static, P: 'static>(
    traces: &[Entity<T>],
    link: fn(&mut T) -> &mut Option<WeakEntity<P>>,
    cx: &mut Context<P>,
) {
    let self_weak = cx.entity().downgrade();
    let self_id = cx.entity().entity_id();
    for trace in traces {
        trace.update(cx, |t, _| {
            let slot = link(t);
            let linked = slot
                .as_ref()
                .and_then(|w| w.upgrade())
                .map(|e| e.entity_id());
            if linked != Some(self_id) {
                *slot = Some(self_weak.clone());
            }
        });
    }
}

/// The canvas that shows a plot entity's GPU frame.
///
/// Prepaint runs `submit` to start a render for the current bounds (it
/// returns the readback when one was issued; a request whose inputs match
/// the last frame is skipped, so prepaint only renders when something
/// changed), releases the image the last
/// frame replaced back to the atlas, and paints the newest completed frame.
/// That frame was drawn at an earlier view — readback is asynchronous — so
/// it is placed under the current one ([`PlotRenderState::placement`]) and
/// clipped to the canvas: a pan moves the lines with the pointer, and the
/// frame drawn at the new view fills in the edge it uncovers.
/// `gpu_state` reaches the entity's [`PlotRenderState`].
pub(crate) fn gpu_frame<T: 'static>(
    entity: WeakEntity<T>,
    gpu_state: fn(&mut T) -> &mut PlotRenderState,
    submit: impl FnOnce(&mut T, Bounds<Pixels>, f32, &mut Context<T>) -> Option<ReadbackHandle>
    + 'static,
) -> impl IntoElement {
    gpu_frame_over(
        entity,
        gpu_state,
        None,
        move |plot, bounds, _, scale, cx| submit(plot, bounds, scale, cx),
    )
}

/// [`gpu_frame`], drawn across `area` (once its host has measured it this
/// frame) rather than the canvas alone, so the data runs on under the
/// chrome around the plot. `submit` gets the frame's bounds, then the
/// canvas's, where the view's ranges lie.
pub(crate) fn gpu_frame_over<T: 'static>(
    entity: WeakEntity<T>,
    gpu_state: fn(&mut T) -> &mut PlotRenderState,
    area: Option<std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>>,
    submit: impl FnOnce(
        &mut T,
        Bounds<Pixels>,
        Bounds<Pixels>,
        f32,
        &mut Context<T>,
    ) -> Option<ReadbackHandle>
    + 'static,
) -> impl IntoElement {
    canvas(
        move |own, window, cx| {
            let bounds = area
                .and_then(|area| area.get())
                .filter(|area| area.contains(&own.center()))
                .unwrap_or(own);
            let scale_factor = window.scale_factor();
            let (frame, released, retry) = entity
                .update(cx, |plot, cx| {
                    if let Some(handle) = submit(plot, bounds, own, scale_factor, cx) {
                        handle.spawn_and_set(cx, gpu_state);
                    }
                    let state = gpu_state(plot);
                    let frame = state
                        .current_frame()
                        .map(|img| (img, state.placement(bounds, scale_factor)));
                    (frame, state.take_pending_release(), state.wants_retry())
                })
                .unwrap_or((None, None, false));
            if let Some(img) = released {
                crate::atlas::release_image(window, cx, img);
            }
            if retry {
                let entity = entity.clone();
                window.on_next_frame(move |_, cx| {
                    let _ = entity.update(cx, |_, cx| cx.notify());
                });
            }
            (bounds, frame)
        },
        |_, (bounds, frame): (Bounds<Pixels>, Option<(PlotFrame, Bounds<Pixels>)>), window, cx| {
            // Paint runs after every prepaint in the window, so the first
            // plot to paint sends the whole frame's plots in one submit.
            PlotRenderState::flush(cx);
            if let Some((frame, rect)) = frame {
                frame.paint(window, bounds, rect);
            }
        },
    )
    .size_full()
}

/// Install `view` as an interactive override, reporting whether it changed.
///
/// Compares bit patterns: [`PlotBounds`] holds `f64`s and has no `PartialEq`.
pub(crate) fn replace_view_override(
    slot: &mut Option<PlotBounds>,
    view: Option<PlotBounds>,
) -> bool {
    if slot.map(|b| b.bits()) == view.map(|b| b.bits()) {
        return false;
    }
    *slot = view;
    true
}

/// The custom values of a plot's reflected `[x_min, x_max, y_min, y_max]`
/// overrides. Compared on each reconcile so an inspector edit can clear the
/// interactive view override.
pub(crate) type BoundOverrides = [Option<f64>; 4];

pub(crate) fn bound_overrides(overrides: [&Override<f64>; 4]) -> BoundOverrides {
    overrides.map(|o| o.as_custom().copied())
}

/// Title for a plot with no custom one: the only trace's label when it has
/// one, `kind` when it doesn't, and `kind` with a count for several traces.
pub(crate) fn derive_title<T: 'static>(
    kind: &'static str,
    traces: &[Entity<T>],
    label: fn(&T) -> &SharedString,
    cx: &gpui::App,
) -> SharedString {
    match traces {
        [] => kind.into(),
        [only] => {
            let label = label(only.read(cx));
            if label.is_empty() {
                kind.into()
            } else {
                label.clone()
            }
        }
        _ => SharedString::from(format!("{kind} ({} traces)", traces.len())),
    }
}
