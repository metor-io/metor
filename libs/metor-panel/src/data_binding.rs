//! Owned data inputs shared by instruments, traces and model bindings.
//!
//! A binding is replaced as a value: its source description and computation
//! owner can never be committed independently. Clones share computation, not
//! editable state. Component ids are a resolved DB address, not saved syntax.

use crate::dynamic::expressions::{self, Expression, SIGIL};
use gpui::App;
use metor_db::DB;
use metor_db::remote::HydratePriority;
use metor_proto::types::ComponentId;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BindingSpec {
    Unbound,
    Component {
        id: ComponentId,
        name: Option<String>,
    },
    Expression(String),
}

#[derive(Clone, facet::Facet)]
#[facet(opaque)]
pub struct Binding {
    spec: BindingSpec,
    id: ComponentId,
    expression: Option<Expression>,
    error: Option<String>,
    attempted_generation: Option<u64>,
}

impl Default for Binding {
    fn default() -> Self {
        Self::from(ComponentId(0))
    }
}

impl From<ComponentId> for Binding {
    fn from(id: ComponentId) -> Self {
        Self {
            spec: if id == ComponentId(0) {
                BindingSpec::Unbound
            } else {
                BindingSpec::Component { id, name: None }
            },
            id,
            expression: None,
            error: None,
            attempted_generation: None,
        }
    }
}

impl Binding {
    pub fn from_expression(expression: Expression, text: String) -> Self {
        Self {
            id: expression.component_id(),
            spec: BindingSpec::Expression(format!("{SIGIL}{}", expressions::body(&text))),
            expression: Some(expression),
            error: None,
            attempted_generation: None,
        }
    }

    pub fn id(&self) -> ComponentId {
        self.id
    }
    /// Why this binding shows nothing new: the expression failed to start,
    /// or it started and has since faulted.
    pub fn error(&self) -> Option<String> {
        self.error
            .clone()
            .or_else(|| self.expression.as_ref()?.fault())
    }
    pub fn is_unbound(&self) -> bool {
        matches!(self.spec, BindingSpec::Unbound)
    }
    pub fn expression_text(&self) -> Option<String> {
        match &self.spec {
            BindingSpec::Expression(text) => Some(text.clone()),
            _ => None,
        }
    }

    /// Legacy string boundary. Preserve even an unavailable/invalid expression.
    pub fn from_text(text: &str, session: &crate::Session, cx: &mut App) -> Self {
        let mut binding = if text.is_empty() {
            Self::default()
        } else if expressions::is_expression(text) {
            Self {
                spec: BindingSpec::Expression(text.to_string()),
                ..Self::default()
            }
        } else {
            Self {
                spec: BindingSpec::Component {
                    id: ComponentId::new(text),
                    name: Some(text.to_string()),
                },
                ..Self::from(ComponentId::new(text))
            }
        };
        binding.resolve(session, cx);
        binding
    }

    /// Acquire a pick while the expression editor still owns its temporary.
    pub fn selected(id: ComponentId, text: &str, session: &crate::Session, cx: &App) -> Self {
        if expressions::is_expression(text) {
            Self {
                spec: BindingSpec::Expression(text.to_string()),
                id,
                expression: expressions::running(id, session, cx),
                error: None,
                attempted_generation: None,
            }
        } else {
            Self {
                spec: BindingSpec::Component {
                    id,
                    name: Some(text.to_string()),
                },
                ..Self::from(id)
            }
        }
    }

    pub fn unresolved(id: ComponentId, expression: Option<String>) -> Self {
        match expression {
            Some(text) => Self {
                spec: BindingSpec::Expression(text),
                ..Self::default()
            },
            None => Self::from(id),
        }
    }

    /// Legacy id plus optional expression boundary, also used by trace pickers.
    pub fn from_legacy(
        id: ComponentId,
        text: Option<&str>,
        session: &crate::Session,
        cx: &mut App,
    ) -> Self {
        if let Some(text) = text {
            if expressions::is_expression(text) {
                return Self::from_text(text, session, cx);
            }
            let mut binding = Self::selected(id, text, session, cx);
            binding.resolve(session, cx);
            return binding;
        }
        let mut binding = Self::from(id);
        binding.resolve(session, cx);
        binding
    }

    /// Reconnect after producer registration. All consumers use this same rule.
    pub fn resolve(&mut self, session: &crate::Session, cx: &mut App) {
        if self.expression.is_some() || self.is_unbound() {
            return;
        }
        let db = session.db();
        let generation = db.vtable_gen.latest();
        if self.attempted_generation == Some(generation) {
            return;
        }
        self.attempted_generation = Some(generation);
        if let BindingSpec::Component { id, name } = &mut self.spec {
            if let Some(text) = expressions::binding_text(db, *id) {
                self.spec = BindingSpec::Expression(text);
            } else {
                if name.is_none() {
                    *name =
                        db.with_state(|s| s.get_component_metadata(*id).map(|m| m.name.clone()));
                }
                return;
            }
        }
        if let BindingSpec::Expression(text) = &self.spec {
            match expressions::bind(text, session, cx) {
                Ok(bound) => {
                    self.id = bound.id;
                    self.expression = bound.expression;
                    self.error = None;
                }
                Err(error) => {
                    self.id = ComponentId(0);
                    self.error = Some(error.to_string());
                }
            }
        }
    }

    /// The canonical editor/legacy string representation, never a display label.
    pub fn text(&self, db: &DB) -> String {
        match &self.spec {
            BindingSpec::Unbound => String::new(),
            BindingSpec::Expression(text) => text.clone(),
            BindingSpec::Component { id, name } => expressions::binding_text(db, *id)
                .or_else(|| name.clone())
                .or_else(|| {
                    db.with_state(|s| s.get_component_metadata(*id).map(|m| m.name.clone()))
                })
                .unwrap_or_default(),
        }
    }
}

/// Shared observation and invalidation for inputs owned by non-rendered children.
/// A plot/model parent does not need a special inspector callback to rebind.
#[derive(Default)]
pub(crate) struct InputChanges {
    entries: std::collections::HashMap<
        gpui::EntityId,
        (
            Vec<(ComponentId, usize)>,
            gpui::Subscription,
            Vec<gpui::Task<()>>,
        ),
    >,
}

impl InputChanges {
    pub fn changed<T: 'static, E: 'static>(
        &mut self,
        inputs: &[gpui::Entity<T>],
        session: &crate::Session,
        key: impl Fn(&T) -> Vec<(ComponentId, usize)>,
        cx: &mut gpui::Context<E>,
    ) -> Vec<gpui::EntityId> {
        self.changed_with(inputs, session, key, |_, cx| cx.notify(), cx)
    }

    /// Observe configuration edits separately from the history watchers' repaints.
    pub fn changed_with<T: 'static, E: 'static>(
        &mut self,
        inputs: &[gpui::Entity<T>],
        session: &crate::Session,
        key: impl Fn(&T) -> Vec<(ComponentId, usize)>,
        on_edit: fn(&mut E, &mut gpui::Context<E>),
        cx: &mut gpui::Context<E>,
    ) -> Vec<gpui::EntityId> {
        self.entries
            .retain(|id, _| inputs.iter().any(|input| input.entity_id() == *id));
        let mut changed = Vec::new();
        for input in inputs {
            let id = input.entity_id();
            let want = key(input.read(cx));
            if let Some((previous, _, watchers)) = self.entries.get_mut(&id) {
                if *previous != want {
                    *watchers = want
                        .iter()
                        .filter(|(id, _)| *id != ComponentId(0))
                        .map(|(id, _)| watch_history(session.clone(), *id, cx))
                        .collect();
                    *previous = want;
                    changed.push(id);
                }
            } else {
                let subscription = cx.observe(input, move |this, _, cx| on_edit(this, cx));
                let watchers = want
                    .iter()
                    .filter(|(id, _)| *id != ComponentId(0))
                    .map(|(id, _)| watch_history(session.clone(), *id, cx))
                    .collect();
                self.entries.insert(id, (want, subscription, watchers));
            }
        }
        changed
    }
}

/// Per-trace sample budget for raw rendering: a quarter of the GPU value
/// capacity, leaving room for several traces per plot. Windows estimated
/// above it render from a min/max LoD component, whose buckets each render
/// two points and so count double against the same budget. Maps and XY
/// plots, which have no budget of their own, also cap the input samples one
/// window's expression replay may read with it.
pub const RAW_SAMPLE_BUDGET: u64 = 1_000_000;

/// History orchestration shared by plots, maps and sample tables. Rendering
/// and LoD selection stay with the consumer; replay ownership stays here.
pub struct BoundHistory {
    pub component: metor_db::Component,
    pub plan: Option<crate::dynamic::ops::replay::ReplayPlan>,
    /// Whose hydrators fetch the history and whose backfiller computes it.
    pub session: crate::Session,
}

impl BoundHistory {
    pub fn for_binding(binding: &Binding, session: &crate::Session, cx: &App) -> Option<Self> {
        let db = session.db();
        Some(Self {
            component: db.with_state(|s| s.get_component(binding.id()).cloned())?,
            plan: expressions::replay_plan(binding.id(), session, cx),
            session: session.clone(),
        })
    }

    pub fn extent(&self) -> Option<std::ops::Range<metor_proto::types::Timestamp>> {
        let mut ranges = std::iter::once(&self.component)
            .chain(self.plan.iter().flat_map(|p| p.inputs.iter()))
            .filter_map(component_extent);
        let mut extent = ranges.next()?;
        for range in ranges {
            extent.start = extent.start.min(range.start);
            extent.end = extent.end.max(range.end);
        }
        Some(extent)
    }

    /// Whether nothing in `range` of the output is still to fetch: every
    /// remote span there has landed.
    pub fn landed(&self, range: std::ops::Range<metor_proto::types::Timestamp>) -> bool {
        let mut gaps = metor_db::manifest::GapVec::new();
        self.component.time_series.coverage(range, &mut gaps);
        gaps.is_empty()
    }

    /// Make `range` resident: hydrate the output, and compute what an
    /// expression never produced there when that costs at most
    /// `replay_budget` input samples (see [`Self::replay_cost`]). Past the
    /// budget the inputs stay where they are — a month-wide window must not
    /// pull a month of raw inputs — and the gaps stay gaps.
    pub fn request(
        &self,
        range: std::ops::Range<metor_proto::types::Timestamp>,
        replay_budget: u64,
        cx: &App,
    ) {
        hydrate(
            self.session.hydrators(),
            &self.component,
            range.clone(),
            HydratePriority::Visible,
            cx,
        );
        if self.replay_cost(range.clone()) <= replay_budget {
            self.request_replay(range, cx);
        }
    }

    /// Input samples computing `range` would read; zero for a plain
    /// component. The output's own estimate can't stand in for this: an
    /// expression nobody has computed yet holds nothing, so it always looks
    /// cheap.
    pub fn replay_cost(&self, range: std::ops::Range<metor_proto::types::Timestamp>) -> u64 {
        self.plan
            .as_ref()
            .map_or(0, |plan| plan.estimate_samples(range))
    }

    /// Hydrate the inputs over `range` and queue a backfill of what the
    /// output is missing there. Returns the missing output ranges, also
    /// used to paint plot gap bands. Unbudgeted: callers weigh
    /// [`Self::replay_cost`] first.
    pub fn request_replay(
        &self,
        range: std::ops::Range<metor_proto::types::Timestamp>,
        cx: &App,
    ) -> metor_db::manifest::RangeVec {
        let mut uncovered = metor_db::manifest::RangeVec::new();
        let Some(plan) = &self.plan else {
            return uncovered;
        };
        for input in &plan.inputs {
            hydrate(
                self.session.hydrators(),
                input,
                range.clone(),
                HydratePriority::Visible,
                cx,
            );
            // Held inputs seed from their last value before the requested range.
            if let Some(span) = input
                .time_series
                .manifest()
                .spans
                .iter()
                .rev()
                .find(|span| span.cover_start < range.start)
            {
                hydrate(
                    self.session.hydrators(),
                    input,
                    span.cover_start..range.start,
                    HydratePriority::Visible,
                    cx,
                );
            }
        }
        crate::backfill::wanted(&self.component, plan, range, &mut uncovered);
        if let Some(backfiller) = self.session.backfill() {
            for range in &uncovered {
                backfiller.request(self.component.component_id, range.clone(), plan.clone());
            }
        }
        uncovered
    }

    /// The stretches of `range` an expression could compute but hasn't,
    /// without asking for any of them: what a window too wide to replay
    /// shows instead. Bounded by the inputs' extent and the backfill
    /// ceiling; unlike [`crate::backfill::wanted`] it doesn't trim to where
    /// the driving input has resident samples, since over budget the inputs
    /// are deliberately left unfetched.
    pub fn uncomputed(
        &self,
        range: std::ops::Range<metor_proto::types::Timestamp>,
    ) -> metor_db::manifest::RangeVec {
        let mut uncovered = metor_db::manifest::RangeVec::new();
        let Some(plan) = &self.plan else {
            return uncovered;
        };
        let Some(ceiling) = crate::backfill::ceiling(&self.component, plan) else {
            return uncovered;
        };
        let Some(inputs_start) = plan
            .inputs
            .iter()
            .filter_map(component_extent)
            .map(|extent| extent.start)
            .min()
        else {
            return uncovered;
        };
        let start = range.start.max(inputs_start);
        let end = range.end.min(ceiling);
        if start < end {
            self.component
                .time_series
                .uncovered(start..end, &mut uncovered);
        }
        uncovered
    }
}

/// Ask the connected peers for `range`'s remote-only stretches, and mark the
/// range read: what a view keeps asking for stays out of
/// [`eviction`](crate::eviction).
pub(crate) fn hydrate(
    hydrators: &crate::hydration::Hydrators,
    component: &metor_db::Component,
    range: std::ops::Range<metor_proto::types::Timestamp>,
    priority: HydratePriority,
    cx: &App,
) {
    component
        .time_series
        .touch(range.clone(), web_time::Instant::now());
    if let Some(hydrator) = hydrators.connected() {
        let mut gaps = metor_db::manifest::GapVec::new();
        component.time_series.coverage(range, &mut gaps);
        for gap in gaps {
            if gap.state == metor_db::manifest::SpanState::RemoteOnly {
                hydrator.request(component.component_id, gap.range, priority, cx);
            }
        }
    }
}

pub fn component_extent(
    component: &metor_db::Component,
) -> Option<std::ops::Range<metor_proto::types::Timestamp>> {
    use metor_proto::types::Timestamp;
    let series = &component.time_series;
    let manifest = series.manifest();
    let start = series
        .start_timestamp()
        .into_iter()
        .chain(manifest.spans.first().map(|s| s.cover_start))
        .min()?;
    let end = series
        .latest()
        .map(|s| Timestamp(s.timestamp().0.saturating_add(1)))
        .into_iter()
        .chain(
            manifest
                .spans
                .last()
                .map(|s| Timestamp(s.cover_end.0.saturating_add(1))),
        )
        .max()?;
    (start < end).then_some(start..end)
}

/// Repaint when old history is installed, including when the live head stays
/// unchanged. Input hydration also wakes the view to retry its replay request.
pub(crate) fn watch_history<E: 'static>(
    session: crate::Session,
    id: ComponentId,
    cx: &mut gpui::Context<E>,
) -> gpui::Task<()> {
    cx.spawn(async move |this, cx| {
        let component = crate::wait_for_component(session.db(), id).await;
        let plan = this
            .update(cx, |_, cx| expressions::replay_plan(id, &session, cx))
            .ok()
            .flatten();
        let components: Vec<_> = std::iter::once(component)
            .chain(plan.into_iter().flat_map(|p| p.inputs))
            .collect();
        loop {
            let mut waits: Vec<_> = components
                .iter()
                .map(|c| Box::pin(c.time_series.wait()))
                .collect();
            crate::first_ready(&mut waits).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
}

/// Inputs restored before their producer registers must get another resolve
/// attempt even when no value stream has started yet.
pub(crate) fn watch_registrations<E: 'static>(
    db: Arc<DB>,
    cx: &mut gpui::Context<E>,
) -> gpui::Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            let seen = db.vtable_gen.latest();
            crate::vtable_changed(&db, seen).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
}
