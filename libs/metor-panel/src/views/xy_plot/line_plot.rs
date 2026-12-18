//! GPU-backed XY plot entity. Sibling to [`crate::views::time_series::LinePlot`].
//!
//! Owns the canonical trace list, view-override fields, the
//! [`PlotRenderState`] (reused as-is from the time-series module), and one
//! tracking task per trace. Each trace's tracker waits for both its X and
//! Y components, then loops scanning per-axis bounds so auto-fit reflects
//! the latest data without re-uploading on every tick.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    Context, Entity, EntityId, Hsla, IntoElement, Render, SharedString, Window, prelude::*,
};
use metor_db::{Component, DB};

use crate::views::plot_common::{
    BoundOverrides, NumericLinePlot, bound_overrides, derive_title, gpu_frame, link_traces,
    reconcile_trackers, replace_view_override,
};
use crate::views::time_series::{
    AxisSource, LineDraw, NodeBoundsCache, Override, PlotBounds, PlotRenderState,
    expand_value_bounds,
};
use crate::wait_for_component;

use super::XyTrace;

/// Background state for one XY trace, keyed by the trace's [`EntityId`]
/// so reordering `traces` doesn't invalidate resolved data.
struct XyTraceTracking {
    x_component: Option<Component>,
    y_component: Option<Component>,
    x_history: Option<crate::data_binding::BoundHistory>,
    y_history: Option<crate::data_binding::BoundHistory>,
    x_bounds: Option<(f64, f64)>,
    y_bounds: Option<(f64, f64)>,
    /// Per-axis caches keyed by node identity. Reset when the cached
    /// element index for that axis changes.
    x_node_bounds: NodeBoundsCache,
    y_node_bounds: NodeBoundsCache,
    cached_x_element_index: Option<usize>,
    cached_y_element_index: Option<usize>,
}

impl XyTraceTracking {
    fn new() -> Self {
        Self {
            x_component: None,
            y_component: None,
            x_history: None,
            y_history: None,
            x_bounds: None,
            y_bounds: None,
            x_node_bounds: NodeBoundsCache::default(),
            y_node_bounds: NodeBoundsCache::default(),
            cached_x_element_index: None,
            cached_y_element_index: None,
        }
    }
}

/// Self-contained XY plot entity.
#[derive(facet::Facet)]
pub struct XyLinePlot {
    pub traces: Vec<Entity<XyTrace>>,
    pub x_min_override: Override<f64>,
    pub x_max_override: Override<f64>,
    pub y_min_override: Override<f64>,
    pub y_max_override: Override<f64>,
    pub custom_title: Override<SharedString>,

    #[facet(opaque)]
    session: crate::Session,
    #[facet(opaque)]
    _binding_changes: gpui::Task<()>,
    #[facet(opaque)]
    tracking: HashMap<EntityId, XyTraceTracking>,
    #[facet(opaque)]
    tasks: HashMap<EntityId, gpui::Task<()>>,
    #[facet(opaque)]
    inputs: crate::data_binding::InputChanges,
    #[facet(opaque)]
    view_override: Option<PlotBounds>,
    #[facet(opaque)]
    last_overrides: BoundOverrides,
    #[facet(opaque)]
    title_cache: SharedString,
    #[facet(opaque)]
    gpu_state: PlotRenderState,
}

impl XyLinePlot {
    pub fn new(session: crate::Session, cx: &mut Context<Self>) -> Self {
        let db = session.db().clone();
        cx.observe_self(Self::reconcile).detach();
        Self {
            traces: Vec::new(),
            x_min_override: Override::Auto,
            x_max_override: Override::Auto,
            y_min_override: Override::Auto,
            y_max_override: Override::Auto,
            custom_title: Override::Auto,
            _binding_changes: crate::data_binding::watch_registrations(db.clone(), cx),
            session: session.clone(),
            tracking: HashMap::new(),
            tasks: HashMap::new(),
            inputs: Default::default(),
            view_override: None,
            last_overrides: [None; 4],
            title_cache: "XY Plot".into(),
            gpu_state: PlotRenderState::default(),
        }
    }

    pub fn bind_traces(&mut self, traces: Vec<XyTrace>, cx: &mut Context<Self>) {
        self.traces = traces
            .into_iter()
            .map(|mut t| {
                t.x_source.resolve(self.session.db(), cx);
                t.y_source.resolve(self.session.db(), cx);
                cx.new(|_| t)
            })
            .collect();
        cx.notify();
    }

    /// Forget what `trace` was tracking, so the next reconcile follows the
    /// component it names now — the inspector's rebind, after the tracker
    /// latched its component at start.
    pub fn rebind_trace(&mut self, trace: &Entity<XyTrace>, cx: &mut Context<Self>) {
        let id = trace.entity_id();
        self.tracking.remove(&id);
        self.tasks.remove(&id);
        cx.notify();
    }

    pub fn set_view_override(&mut self, view: Option<PlotBounds>, cx: &mut Context<Self>) {
        if replace_view_override(&mut self.view_override, view) {
            cx.notify();
        }
    }

    pub fn db(&self) -> &Arc<DB> {
        self.session.db()
    }

    fn reconcile(&mut self, cx: &mut Context<Self>) {
        for trace in &self.traces {
            trace.update(cx, |trace, cx| {
                trace.x_source.resolve(self.session.db(), cx);
                trace.y_source.resolve(self.session.db(), cx);
            });
        }

        link_traces(&self.traces, |t| &mut t.line_plot, cx);

        for id in self.inputs.changed(
            &self.traces,
            self.session.db(),
            |trace| {
                vec![
                    (trace.x_source.id(), trace.x_element_index),
                    (trace.y_source.id(), trace.y_element_index),
                ]
            },
            cx,
        ) {
            self.tracking.remove(&id);
            self.tasks.remove(&id);
        }

        let db = self.session.db().clone();
        reconcile_trackers(
            &self.traces,
            &mut self.tracking,
            &mut self.tasks,
            |id, trace| {
                (
                    XyTraceTracking::new(),
                    Self::spawn_tracker(id, trace.clone(), db.clone(), cx),
                )
            },
        );

        let snapshot = self.bound_overrides();
        if snapshot != self.last_overrides {
            self.view_override = None;
            self.last_overrides = snapshot;
        }

        self.title_cache = match &self.custom_title {
            Override::Custom(custom) => custom.clone(),
            Override::Auto => derive_title("XY Plot", &self.traces, |t| &t.label, cx),
        };
    }

    /// The bounds the renderer will use this frame.
    ///
    /// Returns the interactive pan/zoom override when set; otherwise
    /// auto-fits against the visible traces, then applies any
    /// inspector-exposed bound overrides on top. Hidden traces are
    /// skipped so legend toggles re-fit the remaining trace. Returns
    /// `None` when either axis is missing data — partial bounds would
    /// paint chrome with the wrong range until the second axis settles.
    pub fn effective_view(&self, cx: &gpui::App) -> Option<PlotBounds> {
        if let Some(v) = self.view_override {
            return Some(v);
        }
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;
        let mut any_x = false;
        let mut any_y = false;
        for trace in &self.traces {
            if !trace.read(cx).visible {
                continue;
            }
            let Some(tracking) = self.tracking.get(&trace.entity_id()) else {
                continue;
            };
            if let Some((lo, hi)) = tracking.x_bounds {
                x_min = x_min.min(lo);
                x_max = x_max.max(hi);
                any_x = true;
            }
            if let Some((lo, hi)) = tracking.y_bounds {
                y_min = y_min.min(lo);
                y_max = y_max.max(hi);
                any_y = true;
            }
        }
        if !(any_x && any_y) {
            return None;
        }
        let min_x = self.x_min_override.as_custom().copied().unwrap_or(x_min);
        let max_x = self.x_max_override.as_custom().copied().unwrap_or(x_max);
        let min_y = self.y_min_override.as_custom().copied().unwrap_or(y_min);
        let max_y = self.y_max_override.as_custom().copied().unwrap_or(y_max);
        Some(PlotBounds::new(min_x, min_y, max_x, max_y).normalize())
    }

    pub fn traces(&self) -> &[Entity<XyTrace>] {
        &self.traces
    }

    pub fn trace_count(&self) -> usize {
        self.traces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.traces.is_empty()
    }

    pub fn title(&self) -> SharedString {
        self.title_cache.clone()
    }

    fn spawn_tracker(
        id: EntityId,
        trace: Entity<XyTrace>,
        db: Arc<DB>,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            let (x_id, y_id) = match this.update(cx, |_, cx| {
                let t = trace.read(cx);
                (t.x_source.id(), t.y_source.id())
            }) {
                Ok(ids) => ids,
                Err(_) => return,
            };

            // Sequential awaits are fine here: components are typically
            // already present in the DB by the time a trace is created
            // (the wizard picks from a populated list), so neither wait
            // actually blocks past the first poll.
            let x_component = wait_for_component(&db, x_id).await;
            let y_component = wait_for_component(&db, y_id).await;

            let installed = this.update(cx, |lp, cx| {
                if let Some(tracking) = lp.tracking.get_mut(&id) {
                    tracking.x_component = Some(x_component.clone());
                    tracking.y_component = Some(y_component.clone());
                    let trace = trace.read(cx);
                    tracking.x_history = crate::data_binding::BoundHistory::for_binding(
                        &trace.x_source,
                        &lp.session,
                        cx,
                    );
                    tracking.y_history = crate::data_binding::BoundHistory::for_binding(
                        &trace.y_source,
                        &lp.session,
                        cx,
                    );
                    cx.notify();
                    true
                } else {
                    false
                }
            });
            if !matches!(installed, Ok(true)) {
                return;
            }

            loop {
                let inputs = this.update(cx, |lp, cx| {
                    let tracking = lp.tracking.get_mut(&id)?;
                    let x_comp = tracking.x_component.clone()?;
                    let y_comp = tracking.y_component.clone()?;
                    let t = trace.read(cx);
                    let x_idx = t.x_element_index;
                    let y_idx = t.y_element_index;
                    if tracking.cached_x_element_index != Some(x_idx) {
                        tracking.x_node_bounds.clear();
                        tracking.x_bounds = None;
                        tracking.cached_x_element_index = Some(x_idx);
                    }
                    if tracking.cached_y_element_index != Some(y_idx) {
                        tracking.y_node_bounds.clear();
                        tracking.y_bounds = None;
                        tracking.cached_y_element_index = Some(y_idx);
                    }
                    let x_cache = std::mem::take(&mut tracking.x_node_bounds);
                    let y_cache = std::mem::take(&mut tracking.y_node_bounds);
                    Some((x_comp, y_comp, x_idx, y_idx, x_cache, y_cache))
                });
                let Ok(Some((x_comp, y_comp, x_idx, y_idx, mut x_cache, mut y_cache))) = inputs
                else {
                    break;
                };

                let (x_bounds, x_cache, y_bounds, y_cache) = cx
                    .background_executor()
                    .spawn(async move {
                        let xb = expand_value_bounds(&x_comp, &[x_idx], &mut x_cache);
                        let yb = expand_value_bounds(&y_comp, &[y_idx], &mut y_cache);
                        (xb, x_cache, yb, y_cache)
                    })
                    .await;

                let installed = this.update(cx, |lp, cx| {
                    let Some(tracking) = lp.tracking.get_mut(&id) else {
                        return false;
                    };
                    if tracking.cached_x_element_index == Some(x_idx) {
                        tracking.x_node_bounds = x_cache;
                        tracking.x_bounds = x_bounds;
                    }
                    if tracking.cached_y_element_index == Some(y_idx) {
                        tracking.y_node_bounds = y_cache;
                        tracking.y_bounds = y_bounds;
                    }
                    cx.notify();
                    true
                });
                if !matches!(installed, Ok(true)) {
                    break;
                }
                // Either axis can hydrate first or receive data independently.
                let x_wait = std::pin::pin!(x_component.time_series.wait());
                let y_wait = std::pin::pin!(y_component.time_series.wait());
                crate::first_ready(&mut [x_wait, y_wait]).await;
            }
        })
    }
}

impl Render for XyLinePlot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let range = crate::temporal::snapshot(&self.session, cx).range;
        if let Some(range) = &range {
            for trace in &self.traces {
                if !trace.read(cx).visible {
                    continue;
                }
                if let Some(tracking) = self.tracking.get(&trace.entity_id()) {
                    for history in [&tracking.x_history, &tracking.y_history]
                        .into_iter()
                        .flatten()
                    {
                        history.request(range.clone(), crate::data_binding::RAW_SAMPLE_BUDGET, cx);
                    }
                }
            }
        }
        gpu_frame(
            cx.entity().downgrade(),
            xy_plot_gpu_state,
            move |lp, bounds, scale_factor, cx| {
                let view = lp.effective_view(cx)?;
                let draws: Vec<LineDraw<'_>> = lp
                    .traces
                    .iter()
                    .filter_map(|trace| {
                        let config = trace.read(cx);
                        if !config.visible {
                            return None;
                        }
                        let tracking = lp.tracking.get(&trace.entity_id())?;
                        let x_component = tracking.x_component.as_ref()?;
                        let y_component = tracking.y_component.as_ref()?;
                        Some(LineDraw {
                            x: AxisSource::Element {
                                component: x_component,
                                element_index: config.x_element_index,
                            },
                            y: AxisSource::Element {
                                component: y_component,
                                element_index: config.y_element_index,
                            },
                            y_min: view.min_y,
                            y_max: view.max_y,
                            style: config.style,
                            color: config.color,
                            stroke_width: config.stroke_width,
                            x_clip: None,
                            time_clip: range.as_ref().map(|r| (r.start.0, r.end.0)),
                        })
                    })
                    .collect();
                lp.gpu_state.render(cx, bounds, scale_factor, view, &draws)
            },
        )
    }
}

fn xy_plot_gpu_state(lp: &mut XyLinePlot) -> &mut PlotRenderState {
    &mut lp.gpu_state
}

impl XyLinePlot {
    fn bound_overrides(&self) -> BoundOverrides {
        bound_overrides([
            &self.x_min_override,
            &self.x_max_override,
            &self.y_min_override,
            &self.y_max_override,
        ])
    }
}

impl NumericLinePlot for XyLinePlot {
    type Trace = XyTrace;

    fn with_traces(session: crate::Session, traces: Vec<XyTrace>, cx: &mut Context<Self>) -> Self {
        let mut lp = Self::new(session, cx);
        lp.bind_traces(traces, cx);
        lp
    }

    fn effective_view(&self, cx: &gpui::App) -> Option<PlotBounds> {
        self.effective_view(cx)
    }

    fn set_view_override(&mut self, view: Option<PlotBounds>, cx: &mut Context<Self>) {
        self.set_view_override(view, cx)
    }

    fn clear_bound_overrides(&mut self) {
        self.x_min_override = Override::Auto;
        self.x_max_override = Override::Auto;
        self.y_min_override = Override::Auto;
        self.y_max_override = Override::Auto;
    }

    fn traces(&self) -> &[Entity<XyTrace>] {
        &self.traces
    }

    fn title(&self) -> SharedString {
        self.title()
    }

    fn legend_entry(trace: &XyTrace) -> (SharedString, Hsla, bool) {
        (trace.label.clone(), trace.color, trace.visible)
    }

    fn toggle_visible(trace: &mut XyTrace) {
        trace.visible = !trace.visible;
    }
}
