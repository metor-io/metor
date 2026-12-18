//! GPU-backed line plot entity shared by every plot site in the panel.
//!
//! [`LinePlot`] owns the canonical trace list, the inspector-exposed view
//! overrides, the [`PlotRenderState`], and one tracking task per trace
//! keyed by [`gpui::EntityId`]. Parents embed a `LinePlot` entity and
//! leave rendering, bounds tracking, and GPU management to it.
//!
//! Configuration edits invalidate reconciliation; sample and image updates
//! only repaint. Trace and axis observations bridge edits to child entities.

use crate::theme::PanelThemeExt;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    Context, Entity, EntityId, Hsla, IntoElement, Render, SharedString, Window, div, prelude::*,
};
use metor_db::{Component, DB};
use metor_proto::types::{ComponentId, Timestamp};

use super::bounds::PlotView;
use super::gpu::{AxisSource, LineDraw, PlotRenderState};
use super::override_field::Override;
use super::{NodeBoundsCache, TimeFormat, Trace, YAxis, expand_value_bounds};
use crate::data_binding::RAW_SAMPLE_BUDGET;
use crate::views::plot_common::lod::{GapBands, GapCollector, LodTracking, gap_band_overlay};
use crate::views::plot_common::{gpu_frame_over, link_traces, reconcile_trackers};
use crate::views::time_series::time_range::{TimeRangeBehavior, session_range};
use crate::wait_for_component;

/// Background state for one trace, keyed by the trace's [`EntityId`] so
/// reordering `traces` doesn't invalidate resolved data.
struct TraceTracking {
    component: Option<Component>,
    y_bounds: Option<(f64, f64)>,
    /// Moved in and out of the background scan task on each tick; cleared
    /// when the trace's element index changes.
    node_bounds: NodeBoundsCache,
    cached_element_index: Option<usize>,
    /// Over [`RAW_SAMPLE_BUDGET`] visible samples, the trace renders
    /// min/max buckets from an LoD companion instead of raw data.
    lod: LodTracking,
    /// Bounds of the selected LoD component, scanned by the tracker task.
    /// Keyed so a level switch invalidates the cache.
    lod_y_bounds: Option<(f64, f64)>,
    lod_node_bounds: NodeBoundsCache,
    lod_cache_key: Option<ComponentId>,
    /// How to compute the history this component lacks, when it is an
    /// expression's. Its ports also size the window while the component
    /// itself is still empty.
    plan: Option<crate::dynamic::ops::replay::ReplayPlan>,
}

impl TraceTracking {
    fn new() -> Self {
        Self {
            component: None,
            y_bounds: None,
            node_bounds: NodeBoundsCache::default(),
            cached_element_index: None,
            lod: LodTracking::default(),
            lod_y_bounds: None,
            lod_node_bounds: NodeBoundsCache::default(),
            lod_cache_key: None,
            plan: None,
        }
    }
}

/// Previous values of the reflected override knobs. Compared on each
/// reconcile so an inspector edit can clear the interactive view override.
#[derive(Clone, PartialEq)]
struct OverrideSnapshot {
    /// Per-axis `(min, max)` overrides, index-aligned with `LinePlot::axes`.
    axes: smallvec::SmallVec<[(Option<f64>, Option<f64>); 2]>,
    /// Only local range settings reset a user's zoom. Global edits change
    /// the reset bounds, while an explicit sync command clears every zoom.
    x_range: TimeRangeBehavior,
}

impl OverrideSnapshot {
    fn capture(lp: &LinePlot, cx: &gpui::App) -> Self {
        let axes = lp
            .axes
            .iter()
            .map(|axis| {
                let a = axis.read(cx);
                (
                    a.y_min_override.as_custom().copied(),
                    a.y_max_override.as_custom().copied(),
                )
            })
            .collect();
        Self {
            axes,
            x_range: lp.x_range.as_custom().copied().unwrap_or_default(),
        }
    }
}

/// Title inputs are compared only when configuration or registry state changes.
#[derive(PartialEq)]
enum TitleSnapshot {
    Auto {
        traces: Vec<(ComponentId, usize)>,
        vtable_generation: u64,
        metadata_generation: u64,
    },
    Custom(SharedString),
}

impl TitleSnapshot {
    fn capture(lp: &LinePlot, cx: &gpui::App) -> Self {
        if let Override::Custom(title) = &lp.custom_title {
            return Self::Custom(title.clone());
        }
        Self::Auto {
            traces: lp
                .traces
                .iter()
                .map(|trace| {
                    let trace = trace.read(cx);
                    (trace.source.id(), trace.element_index)
                })
                .collect(),
            vtable_generation: lp.session.db().vtable_gen.latest(),
            metadata_generation: lp.session.db().metadata_gen.latest(),
        }
    }
}

/// Self-contained line plot entity.
///
/// Owns the render state, traces, per-trace trackers, and the
/// inspector-reflected view-override fields. Parents `.child(entity.clone())`
/// into their render trees. After directly editing configuration fields, call
/// [`Self::configuration_changed`]; trace and axis entities are observed.
#[derive(facet::Facet)]
pub struct LinePlot {
    pub traces: Vec<Entity<Trace>>,
    /// Y axes, stacked left-to-right outward from the plot. Always holds at
    /// least one (axis 0, the primary). Each trace names its axis by index.
    pub axes: Vec<Entity<YAxis>>,
    /// Event-flag overlays drawn in the plot's top gutter. Each names an
    /// event source by key; a visible overlay is queried and flagged per frame.
    pub event_overlays: Vec<Entity<super::EventOverlay>>,
    /// `Auto` follows the session's [`session_range`]; `Custom` pins this
    /// plot to its own window.
    pub x_range: Override<TimeRangeBehavior>,
    pub x_time_format: TimeFormat,
    pub custom_title: Override<SharedString>,
    /// Draw the control system's alarm limit lines for traces on this plot.
    pub show_alarm_limits: bool,
    /// Tint the plot background while a trace has an active alarm.
    pub show_alarm_color: bool,

    #[facet(opaque)]
    pub(crate) session: crate::Session,
    #[facet(opaque)]
    _configuration_changes: gpui::Task<()>,
    #[facet(opaque)]
    configuration_dirty: bool,
    #[facet(opaque)]
    axis_subscriptions: HashMap<EntityId, gpui::Subscription>,
    #[facet(opaque)]
    tracking: HashMap<EntityId, TraceTracking>,
    #[facet(opaque)]
    tasks: HashMap<EntityId, gpui::Task<()>>,
    #[facet(opaque)]
    inputs: crate::data_binding::InputChanges,
    #[facet(opaque)]
    view_override: Option<PlotView>,
    #[facet(opaque)]
    last_overrides: OverrideSnapshot,
    #[facet(opaque)]
    title_cache: SharedString,
    #[facet(opaque)]
    last_title: Option<TitleSnapshot>,
    #[cfg(test)]
    #[facet(opaque)]
    configuration_passes: usize,
    #[cfg(test)]
    #[facet(opaque)]
    title_rebuilds: usize,
    #[facet(opaque)]
    gpu_state: PlotRenderState,
    /// Where the host lets the data run on past the plot area, under its
    /// axis chrome; measured by the host each frame before this paints.
    #[facet(opaque)]
    frame_area: FrameArea,
}

/// A host's measured bounds, shared with the plot it hosts.
pub(crate) type FrameArea = std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>;

impl LinePlot {
    /// Upper bound on Y axes. Each axis reserves `Y_LABEL_WIDTH` of left
    /// chrome; beyond this the plot area collapses on a typical panel.
    pub const MAX_AXES: usize = 4;

    pub fn new(session: crate::Session, cx: &mut Context<Self>) -> Self {
        let db = session.db().clone();
        cx.observe_self(Self::reconcile).detach();
        cx.subscribe(session.temporal(), |this, _, event, cx| {
            if *event != crate::temporal::TemporalEvent::SyncPlots {
                return;
            }
            this.x_range = Override::Auto;
            this.set_view_override(None, cx);
            this.configuration_changed(cx);
        })
        .detach();
        let primary_axis = cx.new(|_| YAxis::new("Y"));
        Self {
            traces: Vec::new(),
            axes: vec![primary_axis],
            event_overlays: Vec::new(),
            x_range: Override::Auto,
            x_time_format: TimeFormat::default(),
            custom_title: Override::Auto,
            show_alarm_limits: true,
            show_alarm_color: true,
            _configuration_changes: Self::watch_configuration(db.clone(), cx),
            configuration_dirty: true,
            axis_subscriptions: HashMap::new(),
            session: session.clone(),
            tracking: HashMap::new(),
            tasks: HashMap::new(),
            inputs: Default::default(),
            view_override: None,
            last_overrides: OverrideSnapshot {
                axes: smallvec::SmallVec::new(),
                x_range: TimeRangeBehavior::FULL,
            },
            title_cache: "Plot".into(),
            last_title: None,
            #[cfg(test)]
            configuration_passes: 0,
            #[cfg(test)]
            title_rebuilds: 0,
            gpu_state: PlotRenderState::default(),
            frame_area: FrameArea::default(),
        }
    }

    /// Invalidate configuration after an edit, preserving ordinary notifications
    /// for sample arrivals, completed images, and interactive view movement.
    pub fn configuration_changed(&mut self, cx: &mut Context<Self>) {
        self.configuration_dirty = true;
        cx.notify();
    }

    fn watch_configuration(db: Arc<DB>, cx: &mut Context<Self>) -> gpui::Task<()> {
        let mut vtable_generation = db.vtable_gen.latest();
        let mut metadata_generation = db.metadata_gen.latest();
        cx.spawn(async move |this, cx| {
            loop {
                futures_lite::future::race(
                    db.vtable_gen
                        .wait_for(|generation| generation != vtable_generation),
                    db.metadata_gen
                        .wait_for(|generation| generation != metadata_generation),
                )
                .await;
                vtable_generation = db.vtable_gen.latest();
                metadata_generation = db.metadata_gen.latest();
                if this
                    .update(cx, |lp, cx| lp.configuration_changed(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    /// Replace the trace list from raw values.
    ///
    /// Convenience for callers (sparklines, table rows) that don't need a
    /// persistent `Entity<Trace>` handle for each series.
    pub fn bind_traces(&mut self, traces: Vec<Trace>, cx: &mut Context<Self>) {
        self.traces = traces
            .into_iter()
            .map(|mut t| {
                t.source.resolve(self.session.db(), cx);
                cx.new(|_| t)
            })
            .collect();
        self.configuration_changed(cx);
    }

    /// Forget what `trace` was tracking, so the next reconcile follows the
    /// component it names now. The inspector calls this after rewriting a
    /// trace's source; the tracker latched its component when it started
    /// and would otherwise keep reading the old one.
    pub fn rebind_trace(&mut self, trace: &Entity<Trace>, cx: &mut Context<Self>) {
        let id = trace.entity_id();
        self.tracking.remove(&id);
        self.tasks.remove(&id);
        self.configuration_changed(cx);
    }

    /// Pin the view to `view`, or clear the override with `None`.
    ///
    /// Called by pan/zoom handlers. Uses a bit-pattern compare to dodge
    /// the lack of `PartialEq` on `f64`-containing [`PlotView`].
    pub fn set_view_override(&mut self, view: Option<PlotView>, cx: &mut Context<Self>) {
        let changed =
            self.view_override.as_ref().map(PlotView::bits) != view.as_ref().map(PlotView::bits);
        if changed {
            self.view_override = view;
            cx.notify();
        }
    }

    pub fn db(&self) -> &Arc<DB> {
        self.session.db()
    }

    /// The time window this plot actually uses: its own `Custom` range, or
    /// the session's [`session_range`] when set to `Auto`.
    pub fn resolved_x_range(&self, cx: &gpui::App) -> TimeRangeBehavior {
        match self.x_range.as_custom() {
            Some(behavior) => *behavior,
            None => session_range(&self.session, cx),
        }
    }

    /// Decide raw versus LoD per trace for the current window.
    fn update_lod_state(&mut self, cx: &gpui::App) {
        let Some(view) = self.effective_view(cx) else {
            return;
        };
        let (min_x, max_x) = view.x;
        let range = Timestamp(min_x as i64)..Timestamp(max_x as i64);
        for trace in &self.traces {
            let cfg = trace.read(cx);
            let Some(tracking) = self.tracking.get_mut(&trace.entity_id()) else {
                continue;
            };
            let Some(component) = tracking.component.as_ref() else {
                continue;
            };
            if !cfg.visible {
                continue;
            }
            tracking.lod.select(
                self.session.db(),
                cfg.source.id(),
                component,
                tracking.plan.as_ref(),
                range.clone(),
                RAW_SAMPLE_BUDGET,
                1,
            );
        }
    }

    /// Missing stretches of the visible window across visible traces,
    /// merged so a sparse archive stays a handful of bands.
    fn gap_bands(&self, cx: &gpui::App) -> GapBands {
        let Some(view) = self.effective_view(cx) else {
            return GapBands::new();
        };
        let (min_x, max_x) = view.x;
        let mut gaps = GapCollector::new(min_x, max_x, &self.session);
        for trace in &self.traces {
            let cfg = trace.read(cx);
            if !cfg.visible {
                continue;
            }
            let Some(tracking) = self.tracking.get(&trace.entity_id()) else {
                continue;
            };
            let Some(component) = tracking.component.as_ref() else {
                continue;
            };
            gaps.add(
                component,
                cfg.source.id(),
                &tracking.lod,
                &tracking.plan,
                cx,
            );
        }
        gaps.merged()
    }

    /// Bring tracking state and the title cache in sync with `self.traces`.
    ///
    /// Sample and image notifications take only the dirty-flag check. Edits
    /// reconcile tracker membership and reset zoom when reflected bounds change.
    fn reconcile(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.configuration_dirty) {
            return;
        }
        #[cfg(test)]
        {
            self.configuration_passes += 1;
        }
        for trace in &self.traces {
            trace.update(cx, |trace, cx| {
                trace.source.resolve(self.session.db(), cx);
            });
        }

        // Always keep at least the primary axis so traces have a home and
        // the chrome has something to render, and never exceed the chrome
        // budget (the generic "Add" doesn't gate, so cap here).
        if self.axes.is_empty() {
            let axis = cx.new(|_| YAxis::new("Y"));
            self.axes.push(axis);
        }
        self.axes.truncate(Self::MAX_AXES);
        self.axis_subscriptions
            .retain(|id, _| self.axes.iter().any(|axis| axis.entity_id() == *id));
        for axis in &self.axes {
            self.axis_subscriptions
                .entry(axis.entity_id())
                .or_insert_with(|| cx.observe(axis, |lp, _, cx| lp.configuration_changed(cx)));
        }
        // Point each trace back at this plot (so the axis picker can list
        // sibling axes) and clamp stale axis indices. Mutating the trace
        // entity without notifying avoids feeding our trace observation back
        // into configuration reconciliation.
        link_traces(&self.traces, |t| &mut t.line_plot, cx);
        let axis_count = self.axes.len();
        for trace in &self.traces {
            trace.update(cx, |t, _| {
                if t.axis_index >= axis_count {
                    t.axis_index = 0;
                }
            });
        }

        for id in self.inputs.changed_with(
            &self.traces,
            self.session.db(),
            |trace| vec![(trace.source.id(), trace.element_index)],
            Self::configuration_changed,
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
                    TraceTracking::new(),
                    Self::spawn_tracker(id, trace.clone(), db.clone(), cx),
                )
            },
        );

        let snapshot = OverrideSnapshot::capture(self, cx);
        if snapshot != self.last_overrides {
            self.view_override = None;
            self.last_overrides = snapshot;
        }

        let title = TitleSnapshot::capture(self, cx);
        if self.last_title.as_ref() != Some(&title) {
            self.title_cache = match &self.custom_title {
                Override::Custom(custom) => custom.clone(),
                Override::Auto => derive_title(&self.traces, self.session.db(), cx),
            };
            self.last_title = Some(title);
            #[cfg(test)]
            {
                self.title_rebuilds += 1;
            }
        }
    }

    /// The view the renderer will use this frame.
    ///
    /// Returns the interactive pan/zoom override when set; otherwise
    /// auto-fits the shared X range against every visible trace and each
    /// axis's Y range against just the traces assigned to it, then applies
    /// per-axis inspector overrides on top.
    pub(crate) fn frame_area(&self) -> FrameArea {
        self.frame_area.clone()
    }

    pub fn effective_view(&self, cx: &gpui::App) -> Option<PlotView> {
        if let Some(v) = &self.view_override {
            return Some(v.clone());
        }
        let axis_count = self.axes.len().max(1);
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        let mut any_time = false;
        let mut y_min = vec![f64::INFINITY; axis_count];
        let mut y_max = vec![f64::NEG_INFINITY; axis_count];
        let mut any_y = vec![false; axis_count];
        for trace in &self.traces {
            let cfg = trace.read(cx);
            if !cfg.visible {
                continue;
            }
            let Some(tracking) = self.tracking.get(&trace.entity_id()) else {
                continue;
            };
            let Some(comp) = &tracking.component else {
                continue;
            };
            let mut extend = |comp: &Component| {
                if let Some(s) = comp.time_series.start_timestamp() {
                    start = start.min(s.0 as f64);
                    any_time = true;
                }
                if let Some(l) = comp.time_series.latest() {
                    end = end.max(l.timestamp().0 as f64);
                    any_time = true;
                }
                // Remote-only history has no resident nodes; the manifest is
                // what lets a full-range view span the whole archive.
                let manifest = comp.time_series.manifest();
                if let Some(span) = manifest.spans.first() {
                    start = start.min(span.cover_start.0 as f64);
                    any_time = true;
                }
                if let Some(span) = manifest.spans.last() {
                    end = end.max(span.cover_end.0 as f64);
                    any_time = true;
                }
            };
            extend(comp);
            // An expression's component holds only what has been computed;
            // what *could* be is bounded by its inputs, and that is the
            // window a backfill fills.
            if let Some(plan) = &tracking.plan {
                for port in &plan.ports {
                    extend(port);
                }
            }
            let ai = cfg.axis_index.min(axis_count - 1);
            if let Some((lo, hi)) = tracking.y_bounds {
                y_min[ai] = y_min[ai].min(lo);
                y_max[ai] = y_max[ai].max(hi);
                any_y[ai] = true;
            }
            // Resident raw bounds only cover hydrated data; the LoD
            // component is the Y authority for summarized history.
            if tracking.lod.selected().is_some()
                && let Some((lo, hi)) = tracking.lod_y_bounds
            {
                y_min[ai] = y_min[ai].min(lo);
                y_max[ai] = y_max[ai].max(hi);
                any_y[ai] = true;
            }
        }
        if !any_time || start >= end {
            return None;
        }
        let range = crate::temporal::resolve_range(
            &self.x_range,
            Timestamp(start as i64)..Timestamp(end as i64),
            &self.session,
            cx,
        )?;
        let (min_x, mut max_x) = (range.start.0 as f64, range.end.0 as f64);
        if min_x >= max_x {
            max_x = min_x + 1.0;
        }
        let mut axes: smallvec::SmallVec<[(f64, f64); 2]> = smallvec::SmallVec::new();
        for (i, axis) in self.axes.iter().enumerate() {
            let a = axis.read(cx);
            let (auto_min, auto_max) = if any_y[i] {
                (y_min[i], y_max[i])
            } else {
                (0.0, 1.0)
            };
            let lo_override = a.y_min_override.as_custom().copied();
            let hi_override = a.y_max_override.as_custom().copied();
            let lo = lo_override.unwrap_or(auto_min);
            let hi = hi_override.unwrap_or(auto_max);
            // Auto-fit ends get edge padding so a trace riding its extreme
            // isn't hidden under the axis rule; explicit overrides are the
            // user's exact numbers and pass through unpadded.
            axes.push(super::bounds::pad_auto_range(
                lo,
                hi,
                lo_override.is_none(),
                hi_override.is_none(),
            ));
        }
        Some(PlotView {
            x: (min_x, max_x),
            axes,
        })
    }

    /// Resolved chrome color per axis, index-aligned with `axes`.
    ///
    /// `Some` for an explicit `Custom` color; `None` for `Auto`, where the
    /// caller falls back to the neutral theme color. Axes are neutral by
    /// default — color is opt-in.
    pub fn axis_colors(&self, cx: &gpui::App) -> smallvec::SmallVec<[Option<Hsla>; 2]> {
        self.axes
            .iter()
            .map(|axis| match &axis.read(cx).color {
                Override::Custom(c) => Some(*c),
                Override::Auto => None,
            })
            .collect()
    }

    /// The instant relative x labels count from; see
    /// [`crate::temporal::plot_origin`].
    pub fn time_origin(&self, cx: &gpui::App) -> Option<f64> {
        crate::temporal::plot_origin(&self.session, cx, || self.data_start())
    }

    /// Earliest loaded sample across resolved traces.
    fn data_start(&self) -> Option<f64> {
        let mut start = f64::INFINITY;
        let mut any = false;
        for trace in &self.traces {
            let Some(tracking) = self.tracking.get(&trace.entity_id()) else {
                continue;
            };
            let Some(comp) = &tracking.component else {
                continue;
            };
            if let Some(s) = comp.time_series.start_timestamp() {
                start = start.min(s.0 as f64);
                any = true;
            }
        }
        any.then_some(start)
    }

    pub fn traces(&self) -> &[Entity<Trace>] {
        &self.traces
    }

    /// The resolved [`Component`] backing `trace`, if its tracker has caught
    /// up to the DB. Returned by clone because trackers keep their own
    /// `Component` and the borrow can't escape `self`.
    pub fn component_for_trace(&self, trace: &Entity<Trace>, _cx: &gpui::App) -> Option<Component> {
        self.tracking
            .get(&trace.entity_id())?
            .component
            .as_ref()
            .cloned()
    }

    /// Value plotted by `trace` at the sample whose timestamp is closest to
    /// `ts` across every live node.
    ///
    /// Used by measurement-cursor rendering (dot marker per trace) and by
    /// the Δy / Mean readouts that need a value at the cursor endpoints.
    pub fn trace_value_at(&self, trace_id: EntityId, ts: Timestamp, cx: &gpui::App) -> Option<f64> {
        self.trace_sample_at(trace_id, ts, cx).map(|(_, v)| v)
    }

    /// The sample of `trace` whose timestamp is closest to `ts` across every
    /// live node: its actual timestamp plus the plotted value. Returns `None`
    /// when the trace's component hasn't resolved yet, when its element index
    /// falls outside the schema, or when the component has no samples at all.
    ///
    /// The hover readout and its on-plot sample markers both consume this,
    /// so the highlighted point is always the sample the readout reports.
    pub fn trace_sample_at(
        &self,
        trace_id: EntityId,
        ts: Timestamp,
        cx: &gpui::App,
    ) -> Option<(Timestamp, f64)> {
        let trace = self.traces.iter().find(|t| t.entity_id() == trace_id)?;
        let cfg = trace.read(cx);
        let component = self.tracking.get(&trace_id)?.component.as_ref()?;
        let elem_size = component.schema.size();
        if elem_size == 0 {
            return None;
        }
        let total_elements: usize = component.schema.dim.iter().product::<usize>().max(1);
        if cfg.element_index >= total_elements {
            return None;
        }
        // Nodes iterate newest-first, but a historical cursor endpoint can
        // land in any of them — keep the global best, not the first hit.
        let mut best: Option<(i64, _, usize)> = None;
        for node in component.time_series.list().iter() {
            let Some((idx, dist)) = super::cursor::nearest_in_node(node.timestamps(), ts) else {
                continue;
            };
            if best.as_ref().map(|(d, _, _)| dist < *d).unwrap_or(true) {
                best = Some((dist, node, idx));
            }
        }
        let (_, node, sample_idx) = best?;
        let sample_ts = *node.timestamps().get(sample_idx)?;
        let data = node.data.data();
        let base = sample_idx * elem_size;
        let buf = data.get(base..base + elem_size)?;
        let value =
            crate::dynamic::tensor::read_f64_at(buf, component.schema.prim_type, cfg.element_index);
        Some((sample_ts, value))
    }

    pub fn trace(&self, idx: usize) -> Option<&Entity<Trace>> {
        self.traces.get(idx)
    }

    pub fn trace_count(&self) -> usize {
        self.traces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.traces.is_empty()
    }

    /// Title shown in the host panel. Cached by [`Self::reconcile`].
    pub fn title(&self) -> SharedString {
        self.title_cache.clone()
    }

    fn spawn_tracker(
        id: EntityId,
        trace: Entity<Trace>,
        db: Arc<DB>,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            let trace_id = match this.update(cx, |_, cx| trace.read(cx).source.id()) {
                Ok(id) => id,
                Err(_) => return,
            };
            let component = wait_for_component(&db, trace_id).await;
            let installed = this.update(cx, |lp, cx| {
                let plan = crate::dynamic::expressions::replay_plan(trace_id, &db, cx);
                if let Some(tracking) = lp.tracking.get_mut(&id) {
                    tracking.component = Some(component.clone());
                    tracking.plan = plan;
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
                    let comp = tracking.component.clone()?;
                    let element_index = trace.read(cx).element_index;
                    if tracking.cached_element_index != Some(element_index) {
                        tracking.node_bounds.clear();
                        tracking.y_bounds = None;
                        tracking.lod_node_bounds.clear();
                        tracking.lod_y_bounds = None;
                        tracking.cached_element_index = Some(element_index);
                    }
                    // The selected LoD component's bounds are scanned
                    // alongside the raw ones; switching levels invalidates
                    // its cache.
                    let lod = tracking.lod.selected().cloned();
                    let lod_key = lod.as_ref().map(|l| l.component_id);
                    if tracking.lod_cache_key != lod_key {
                        tracking.lod_node_bounds.clear();
                        tracking.lod_y_bounds = None;
                        tracking.lod_cache_key = lod_key;
                    }
                    let cache = std::mem::take(&mut tracking.node_bounds);
                    let lod_cache = std::mem::take(&mut tracking.lod_node_bounds);
                    Some((comp, element_index, cache, lod, lod_cache))
                });
                let Ok(Some((comp, element_index, mut cache, lod, mut lod_cache))) = inputs else {
                    break;
                };

                let lod_for_wait = lod.clone();
                let (bounds, cache, lod_bounds, lod_cache) = cx
                    .background_executor()
                    .spawn(async move {
                        let bounds = expand_value_bounds(&comp, &[element_index], &mut cache);
                        // LoD schemas are [2, ..shape]: the element's min
                        // and its max live `n_elements` apart.
                        let lod_bounds = lod.as_ref().and_then(|lod| {
                            let n = lod.schema.dim.iter().skip(1).product::<usize>().max(1);
                            expand_value_bounds(
                                lod,
                                &[element_index, n + element_index],
                                &mut lod_cache,
                            )
                        });
                        (bounds, cache, lod_bounds, lod_cache)
                    })
                    .await;

                let installed = this.update(cx, |lp, cx| {
                    let Some(tracking) = lp.tracking.get_mut(&id) else {
                        return false;
                    };
                    // Drop the result if the trace's element index was
                    // changed concurrently; the next iteration rescans.
                    if tracking.cached_element_index == Some(element_index) {
                        tracking.node_bounds = cache;
                        tracking.y_bounds = bounds;
                        if tracking.lod_cache_key == lod_for_wait.as_ref().map(|l| l.component_id) {
                            tracking.lod_node_bounds = lod_cache;
                            tracking.lod_y_bounds = lod_bounds;
                        }
                    }
                    cx.notify();
                    true
                });
                if !matches!(installed, Ok(true)) {
                    break;
                }
                // Hydrated LoD nodes wake the same as live raw data, so a
                // static plot of pure history still repaints as its
                // buckets land.
                match &lod_for_wait {
                    Some(lod) => {
                        futures_lite::future::race(
                            component.time_series.wait(),
                            lod.time_series.wait(),
                        )
                        .await
                    }
                    None => component.time_series.wait().await,
                }
            }
        })
    }
}

/// Alpha applied to a trace's color when it renders as a min/max envelope
/// (LoD buckets) instead of raw samples, so operators can tell the two apart
/// at a glance.
const ENVELOPE_ALPHA: f32 = 0.55;

impl Render for LinePlot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = metor_gpui::theme(cx);
        self.update_lod_state(cx);
        let degraded = self.gpu_state.degraded();
        let gap_bands = self.gap_bands(cx);
        let plot_canvas = gpu_frame_over(
            cx.entity().downgrade(),
            line_plot_gpu_state,
            Some(self.frame_area.clone()),
            move |lp, bounds, area, scale_factor, cx| {
                let view = lp.effective_view(cx)?.spanning(area, bounds);
                let mut draws: Vec<LineDraw<'_>> = Vec::new();
                for trace in &lp.traces {
                    let config = trace.read(cx);
                    if !config.visible {
                        continue;
                    }
                    let Some(tracking) = lp.tracking.get(&trace.entity_id()) else {
                        continue;
                    };
                    let Some(component) = tracking.component.as_ref() else {
                        continue;
                    };
                    let axis = view.axis_bounds(config.axis_index);
                    // Summarized history draws as dimmed min/max buckets;
                    // raw samples cover only the live tail past the last
                    // bucket.
                    let raw_clip = if let Some(lod) = tracking.lod.selected() {
                        let mut color = config.color;
                        color.a *= ENVELOPE_ALPHA;
                        draws.push(LineDraw {
                            x: AxisSource::Timestamps,
                            y: AxisSource::MinMax {
                                component: lod,
                                element_index: config.element_index,
                            },
                            y_min: axis.min_y,
                            y_max: axis.max_y,
                            style: super::PlotStyle::Line,
                            color,
                            stroke_width: config.stroke_width,
                            x_clip: None,
                            time_clip: None,
                        });
                        let tail = lod
                            .time_series
                            .latest()
                            .map(|l| l.timestamp().0 as f64)
                            .unwrap_or(f64::NEG_INFINITY);
                        Some((tail, f64::INFINITY))
                    } else {
                        None
                    };
                    draws.push(LineDraw {
                        x: AxisSource::Timestamps,
                        y: AxisSource::Element {
                            component,
                            element_index: config.element_index,
                        },
                        y_min: axis.min_y,
                        y_max: axis.max_y,
                        style: config.style,
                        color: config.color,
                        stroke_width: config.stroke_width,
                        x_clip: raw_clip,
                        time_clip: None,
                    });
                }
                // X data + a 0..1 Y placeholder; each trace's Y is
                // normalized per axis in the materializer.
                let gpu_view = view.x_bounds();
                lp.gpu_state.render_placed(
                    cx,
                    bounds,
                    scale_factor,
                    gpu_view,
                    view.clone(),
                    &draws,
                    None,
                )
            },
        );
        div()
            .size_full()
            .relative()
            .child(plot_canvas)
            .children(gap_band_overlay(gap_bands, theme.plot_gap_band()))
            .when(degraded, |el| {
                // The last frame clamped its uploads: more samples are in
                // view than the GPU buffers hold, so the trace is shown
                // decimated beyond the usual per-pixel budget.
                el.child(
                    div()
                        .absolute()
                        .top_1()
                        .right_1()
                        .px_1()
                        .text_xs()
                        .text_color(theme.text_tertiary)
                        .child("decimated"),
                )
            })
    }
}

fn line_plot_gpu_state(lp: &mut LinePlot) -> &mut PlotRenderState {
    &mut lp.gpu_state
}

/// The LoD companions published for `source`, finest first. Resolved by
/// the `lod_source_id` metadata key rather than name construction so a
/// renamed source keeps its levels.
pub(crate) fn resolve_lod_levels(db: &DB, source: ComponentId) -> Vec<Component> {
    let source_key = source.0.to_string();
    db.with_state(|state| {
        let mut levels: Vec<(u64, Component)> = state
            .component_metadata_iter()
            .filter_map(|(id, meta)| {
                if meta.metadata.get(metor_db::lod::LOD_SOURCE_ID_KEY)? != &source_key {
                    return None;
                }
                let ratio: u64 = meta
                    .metadata
                    .get(metor_db::lod::LOD_RATIO_KEY)?
                    .parse()
                    .ok()?;
                Some((ratio, state.get_component(*id)?.clone()))
            })
            .collect();
        levels.sort_unstable_by_key(|(ratio, _)| *ratio);
        levels.into_iter().map(|(_, component)| component).collect()
    })
}

/// Derive a plot title from the trace list.
///
/// A component contributes just its name when every element is plotted;
/// partial coverage gets an `[x,y]`-style subset. Multiple components are
/// joined with `", "`.
fn derive_title(traces: &[Entity<Trace>], db: &Arc<DB>, cx: &gpui::App) -> SharedString {
    if traces.is_empty() {
        return "Plot".into();
    }

    let mut groups: HashMap<ComponentId, Vec<usize>> = HashMap::new();
    let mut order: Vec<ComponentId> = Vec::new();
    for trace in traces {
        let t = trace.read(cx);
        let id = t.source.id();
        groups
            .entry(id)
            .or_insert_with(|| {
                order.push(id);
                Vec::new()
            })
            .push(t.element_index);
    }

    let parts: Vec<String> = order
        .iter()
        .map(|comp_id| {
            let indexes = &groups[comp_id];
            let all_elements =
                crate::inspector::trace_picker::element_names_for_component(db, *comp_id);
            let comp_name = db
                .with_state(|s| s.get_component_metadata(*comp_id).map(|m| m.name.clone()))
                .unwrap_or_default();

            if indexes.len() == all_elements.len() {
                comp_name
            } else {
                let names: Vec<&str> = indexes
                    .iter()
                    .filter_map(|&i| all_elements.get(i).map(|s| s.as_str()))
                    .collect();
                format!("{}[{}]", comp_name, names.join(","))
            }
        })
        .collect();

    SharedString::from(parts.join(", "))
}

#[cfg(test)]
#[path = "configuration_tests.rs"]
mod configuration_tests;

#[cfg(test)]
mod rebind_tests {
    use super::*;
    use metor_db::ComponentSchema;
    use metor_proto::types::PrimType;

    /// Relative axis labels count from the time controls' T0, not the
    /// plot's own first sample, so `T0` in a range is the axis's `T+0`.
    #[gpui::test]
    fn relative_labels_count_from_global_t0(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(temp.path().join("db")).unwrap());
        cx.update(|cx| {
            let session = crate::Session::new(db.clone(), cx);
            let controller = session.temporal().clone();
            let plot = cx.new(|cx| LinePlot::new(session.clone(), cx));
            controller.update(cx, |c, _| {
                c.snapshot.context.extent = Some(Timestamp(10)..Timestamp(100));
            });
            assert_eq!(plot.read(cx).time_origin(cx), Some(10.0));
            controller.update(cx, |c, _| c.config.t0 = crate::temporal::T0::Fixed(40));
            assert_eq!(plot.read(cx).time_origin(cx), Some(40.0));
        });
    }

    #[gpui::test]
    fn temporal_zoom_is_local_until_explicit_sync(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(temp.path().join("db")).unwrap());
        let session = cx.update(|cx| crate::Session::new(db.clone(), cx));
        let (a, b) = cx.update(|cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            let a = cx.new(|cx| LinePlot::new(session.clone(), cx));
            let b = cx.new(|cx| LinePlot::new(session.clone(), cx));
            for plot in [&a, &b] {
                plot.update(cx, |p, cx| p.reconcile(cx));
            }
            (a, b)
        });
        cx.update(|cx| {
            a.update(cx, |p, cx| {
                p.set_view_override(
                    Some(PlotView {
                        x: (20.0, 30.0),
                        axes: smallvec::smallvec![(2.0, 3.0)],
                    }),
                    cx,
                )
            });
            b.update(cx, |p, cx| {
                p.set_view_override(
                    Some(PlotView {
                        x: (50.0, 80.0),
                        axes: smallvec::smallvec![(0.0, 1.0)],
                    }),
                    cx,
                )
            });
            crate::temporal::dispatch(
                &session,
                crate::temporal::TimeAction::Range(crate::temporal::TimeRangeSpec::fixed(
                    Timestamp(100)..Timestamp(200),
                )),
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(a.read(cx).effective_view(cx).unwrap().x, (20.0, 30.0));
            assert_eq!(b.read(cx).effective_view(cx).unwrap().x, (50.0, 80.0));
            crate::temporal::dispatch(&session, crate::temporal::TimeAction::SyncPlots, cx)
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(a.read(cx).view_override.is_none());
            assert!(b.read(cx).view_override.is_none());
        });
    }

    /// Rewriting a trace's source is only half of a rebind: the plot's
    /// tracker latched the old component when it started, so the plot has
    /// to be told to follow the new one.
    #[gpui::test]
    fn a_rebound_trace_is_tracked_on_its_new_component(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(temp.path().join("db")).unwrap());
        for name in ["adcs.rate", "wheels.rpm"] {
            db.with_state_mut(|s| {
                s.insert_component(
                    ComponentId::new(name),
                    ComponentSchema::new(PrimType::F64, &[][..]),
                    &db.path,
                )
            })
            .unwrap();
        }
        let plot = cx.update(|cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            cx.new(|cx| {
                let mut lp = LinePlot::new(crate::Session::new(db.clone(), cx), cx);
                let trace = Trace::new(
                    ComponentId::new("adcs.rate"),
                    0,
                    metor_gpui::DARK.line_colors[0],
                );
                lp.bind_traces(vec![trace], cx);
                lp
            })
        });
        cx.run_until_parked();
        let trace = cx.update(|cx| plot.read(cx).traces()[0].clone());
        let tracked = cx.update(|cx| {
            plot.read(cx)
                .component_for_trace(&trace, cx)
                .map(|c| c.component_id)
        });
        assert_eq!(tracked, Some(ComponentId::new("adcs.rate")));

        cx.update(|cx| {
            trace.update(cx, |t, cx| {
                t.source = crate::data_binding::Binding::from(ComponentId::new("wheels.rpm"));
                cx.notify();
            });
        });
        cx.run_until_parked();
        let tracked = cx.update(|cx| {
            plot.read(cx)
                .component_for_trace(&trace, cx)
                .map(|c| c.component_id)
        });
        assert_eq!(tracked, Some(ComponentId::new("wheels.rpm")));
    }
}
