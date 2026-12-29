//! Every sample of the bound components as a row, newest first: its stamp,
//! which component it came from, and its value as the strip boxes the rest
//! of the panel shows values in. Several components interleave by stamp
//! into one list.
//!
//! Rows are not copied out of the database. Each component's resident
//! `time_series` nodes are indexed directly and a sample is decoded only
//! when its row is painted, so the whole history scrolls at the cost of the
//! thirty rows on screen. Interleaving several components keeps one small
//! entry per sample naming its component, extended as samples arrive rather
//! than rebuilt. Newest is at the top, which makes arriving samples a
//! prepend; to keep the rows under a reader's eye still, the index is built
//! against an anchor stamp that only follows the live head while the table
//! is scrolled to its top. Scrolled away, the anchor freezes and a chip
//! counts the samples that have landed above it.

use std::sync::{Arc, Mutex};

use gpui::{
    AnyElement, App, Context, Entity, IntoElement, Pixels, SharedString, Task, WeakEntity, Window,
    div, prelude::*, px,
};
use metor_db::time_series::{TimeSeries, TimeSeriesNodeSlice};
use metor_db::{Component, DB};
use metor_proto::types::{ComponentId, Timestamp};
use serde::{Deserialize, Serialize};

use super::format::ValueFormatter;
use super::image_view::{expands, list_expandable_components};
use super::value_strip::{StripStyle, render_static_cells, resolve_metadata, strip_row_width};
use crate::data_binding::Binding;
use crate::inspector::rows::{
    BoolRow, ComponentRowBuilder, ExpressionRow, InspectorRow, OnExpression, RowAction,
    TailRowBuilder, row_base, row_label,
};
use metor_gpui::table::{
    CELL_PAD_X, Column, ColumnSort, HEADER_HEIGHT, ROW_HEIGHT, Table, TableDelegate,
};
use metor_gpui::{theme, ui_px};

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(from = "StoredConfig")]
pub struct SamplesTableConfig {
    /// Component names or the texts of `=` expressions, whose samples
    /// interleave into one list.
    pub components: Vec<String>,
    pub time_format: SampleTimeFormat,
}

/// The saved shape, which still reads layouts from when the table had a
/// first component and a list of further ones.
#[derive(Deserialize, Default)]
#[serde(default)]
struct StoredConfig {
    components: Vec<String>,
    component: String,
    more_components: Vec<String>,
    time_format: SampleTimeFormat,
}

impl From<StoredConfig> for SamplesTableConfig {
    fn from(stored: StoredConfig) -> Self {
        let legacy = std::iter::once(stored.component)
            .filter(|text| !text.is_empty())
            .chain(stored.more_components);
        Self {
            components: legacy.chain(stored.components).collect(),
            time_format: stored.time_format,
        }
    }
}

/// How the time column renders a sample's stamp.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, facet::Facet)]
#[repr(u8)]
pub enum SampleTimeFormat {
    /// `HH:MM:SS.mmm` in the timeline's timezone, the one the time controls
    /// show.
    #[default]
    Local,
    /// `HH:MM:SS.mmm` in UTC.
    Utc,
    /// Full date and time in the timeline's timezone.
    DateTime,
    /// Offset from the timeline's T0, as the time controls show it.
    Elapsed,
    /// The raw stamp, in microseconds since the Unix epoch.
    Micros,
}

impl SampleTimeFormat {
    fn format(self, t: Timestamp, clock: &SampleClock) -> String {
        let zoned = |zone: &jiff::tz::TimeZone, pattern: &str| {
            jiff::Timestamp::from_microsecond(t.0)
                .map(|ts| ts.to_zoned(zone.clone()).strftime(pattern).to_string())
                .unwrap_or_else(|_| t.0.to_string())
        };
        match self {
            Self::Local => zoned(&clock.zone, "%H:%M:%S%.3f"),
            Self::Utc => zoned(&jiff::tz::TimeZone::UTC, "%H:%M:%S%.3f"),
            Self::DateTime => zoned(&clock.zone, "%Y-%m-%d %H:%M:%S%.3f"),
            Self::Elapsed => crate::temporal::display::elapsed_or_unavailable(t, clock.origin),
            Self::Micros => t.0.to_string(),
        }
    }

    /// Width that fits the format's longest stamp without clipping.
    fn width(self) -> f32 {
        match self {
            Self::DateTime => 180.0,
            Self::Micros => 140.0,
            _ => 120.0,
        }
    }
}

/// How far back each page of requested history reaches.
const HISTORY_PAGE_US: i64 = 60_000_000;

/// The timeline's clock settings the time column follows: its zone, named as
/// the time controls name it, and T0 for [`SampleTimeFormat::Elapsed`].
struct SampleClock {
    timezone: String,
    zone: jiff::tz::TimeZone,
    origin: Option<Timestamp>,
}

impl Default for SampleClock {
    fn default() -> Self {
        Self {
            timezone: "local".into(),
            zone: jiff::tz::TimeZone::system(),
            origin: None,
        }
    }
}

/// One component whose samples the table lists. Editable: picking another
/// rebinds on the next frame.
#[derive(facet::Facet)]
pub struct SampleSource {
    pub source: Binding,
    /// Display name, or the saved text until something registers it. What
    /// the inspector's component list calls this entry.
    #[facet(skip)]
    name: SharedString,
    #[facet(opaque)]
    bound: Option<ComponentId>,
    /// The component once its producer registers.
    #[facet(opaque)]
    data: Option<Arc<SourceData>>,
    /// Refreshes the table whenever the component, or an input its `=`
    /// expression replays from, gains samples.
    #[facet(opaque)]
    _tail: Task<()>,
    #[facet(opaque)]
    session: crate::Session,
}

impl SampleSource {
    pub fn new(source: Binding, session: crate::Session) -> Self {
        Self {
            name: source.text(session.db()).into(),
            source,
            bound: None,
            data: None,
            _tail: Task::ready(()),
            session,
        }
    }

    /// Resolve the binding and follow what it names for `table`. Driven
    /// from the table's render, since a source is data rather than a view.
    fn follow(
        &mut self,
        table: WeakEntity<SamplesTable>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<SourceData>> {
        self.source.resolve(&self.session, cx);
        let id = self.source.id();
        if self.bound != Some(id) {
            self.bound = Some(id);
            self.data = None;
            self.name = self.source.text(self.session.db()).into();
            self._tail = if id == ComponentId(0) {
                Task::ready(())
            } else {
                let session = self.session.clone();
                cx.spawn(async move |_, cx| {
                    let component = crate::wait_for_component(session.db(), id).await;
                    let Ok(plan) = table.update(cx, |_, cx| {
                        crate::dynamic::expressions::replay_plan(id, &session, cx)
                    }) else {
                        return;
                    };
                    let watched: Vec<Component> = std::iter::once(component)
                        .chain(plan.into_iter().flat_map(|p| p.inputs))
                        .collect();
                    loop {
                        if table.update(cx, |view, cx| view.refresh(cx)).is_err() {
                            return;
                        }
                        let mut waits: Vec<_> = watched
                            .iter()
                            .map(|c| Box::pin(c.time_series.wait()))
                            .collect();
                        crate::first_ready(&mut waits).await;
                    }
                })
            };
        }
        if self.data.is_none() && id != ComponentId(0) {
            let db = self.session.db();
            let component = db.with_state(|s| s.get_component(id).cloned());
            self.data = component.map(|component| Arc::new(SourceData::new(db, component)));
            if let Some(data) = &self.data {
                self.name = data.name.clone();
            }
        }
        self.data.clone()
    }
}

/// The components the add page has checked, in the order they were checked.
type Picked = Arc<Mutex<Vec<(ComponentId, SharedString)>>>;

/// The add page of the table's component list, laid out like the plot's
/// trace wizard: check any number of components and continue, or type an
/// expression, which commits on its own as one more component. There are no
/// element pages, since a sample row shows every element of its value.
pub(crate) fn add_sources_rows(
    session: crate::Session,
    on_add: Arc<dyn Fn(Vec<Binding>, &mut App)>,
) -> Vec<Box<dyn InspectorRow>> {
    let db = session.db().clone();
    let picked = Picked::default();
    let commit_expression: OnExpression = {
        let session = session.clone();
        let on_add = on_add.clone();
        Arc::new(move |id, text, _window, cx| {
            let binding = Binding::from_legacy(id, Some(&text), &session, cx);
            if binding.error().is_none() {
                on_add(vec![binding], cx);
            }
            RowAction::Dismiss
        })
    };
    let check_row: ComponentRowBuilder = {
        let db = db.clone();
        let picked = picked.clone();
        Arc::new(move |id, item, _cx| {
            expands(&db, id).then(|| source_check_row(&picked, id, item.label.clone().into()))
        })
    };
    let continue_row = AddSourcesRow {
        picked: picked.clone(),
        session: session.clone(),
        on_add,
    };
    let tail: TailRowBuilder = {
        let continue_row = continue_row.clone();
        Arc::new(move || {
            let any = !continue_row.picked.lock().unwrap().is_empty();
            (Box::new(continue_row.clone()) as Box<dyn InspectorRow>, any)
        })
    };
    let mut rows: Vec<Box<dyn InspectorRow>> = vec![
        Box::new(ExpressionRow::new(
            session,
            commit_expression,
            check_row,
            Some(tail),
        )),
        Box::new(continue_row),
    ];
    rows.extend(
        list_expandable_components(&db)
            .into_iter()
            .map(|(id, name)| source_check_row(&picked, id, name.into())),
    );
    rows
}

/// One component's checkbox on the add page. Shared by the unfiltered list
/// and the search results, so a query changes what is offered, never what a
/// row does.
fn source_check_row(picked: &Picked, id: ComponentId, name: SharedString) -> Box<dyn InspectorRow> {
    let read = picked.clone();
    let write = picked.clone();
    let label = name.clone();
    Box::new(BoolRow::dynamic(
        name,
        Arc::new(move |_cx| read.lock().unwrap().iter().any(|(p, _)| *p == id)),
        Arc::new(move |checked, _window, _cx| {
            let mut picked = write.lock().unwrap();
            picked.retain(|(p, _)| *p != id);
            if checked {
                picked.push((id, label.clone()));
            }
        }),
    ))
}

/// The add page's pinned commit, counting what it will add.
#[derive(Clone)]
struct AddSourcesRow {
    picked: Picked,
    session: crate::Session,
    on_add: Arc<dyn Fn(Vec<Binding>, &mut App)>,
}

impl InspectorRow for AddSourcesRow {
    fn label(&self) -> &str {
        "Continue"
    }

    fn consumes_search(&self) -> bool {
        true
    }

    fn render_row(
        &self,
        row_ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let text = match self.picked.lock().unwrap().len() {
            0 => SharedString::new_static("Continue"),
            1 => SharedString::new_static("Continue (1 component)"),
            n => SharedString::from(format!("Continue ({n} components)")),
        };
        row_base(row_ix, selected, cx)
            .child(row_label(text, theme(cx).text_primary))
            .into_any_element()
    }

    fn activate(&mut self, _window: &mut Window, cx: &mut App) -> RowAction {
        let picked = std::mem::take(&mut *self.picked.lock().unwrap());
        if picked.is_empty() {
            return RowAction::Handled;
        }
        let bindings = picked
            .into_iter()
            .map(|(id, name)| Binding::from_legacy(id, Some(&name), &self.session, cx))
            .collect();
        (self.on_add)(bindings, cx);
        RowAction::Dismiss
    }
}

/// The samples pane.
#[derive(facet::Facet)]
pub struct SamplesTable {
    pub components: Vec<Entity<SampleSource>>,
    pub time_format: SampleTimeFormat,
    /// The registered components' names, which name the pane.
    #[facet(skip)]
    title: SharedString,
    /// What each listed component is bound to, in list order. A change
    /// starts the table over.
    #[facet(opaque)]
    bound: Vec<ComponentId>,
    /// The components that have registered, in list order.
    #[facet(opaque)]
    sources: Vec<Arc<SourceData>>,
    /// The stamp row 0 is anchored to. `None` follows the live head.
    #[facet(opaque)]
    head: Option<Timestamp>,
    #[facet(opaque)]
    selected_time: Option<Timestamp>,
    /// The anchor and each source's newest stamp and manifest generation
    /// the index was built against.
    #[facet(opaque)]
    built: Option<(Timestamp, Vec<(ComponentId, Option<Timestamp>, u64)>)>,
    /// Oldest stamp of the history page requested so far. Near the bottom
    /// of the table, once that page has landed, it moves a page past the
    /// oldest sample held.
    #[facet(opaque)]
    history_start: Option<Timestamp>,
    /// Samples newer than the anchor, shown while the reader is scrolled
    /// away from the top.
    #[facet(skip)]
    newer: usize,
    #[facet(opaque)]
    table: Entity<Table<SamplesDelegate>>,
    #[facet(opaque)]
    session: crate::Session,
    #[facet(opaque)]
    _binding_changes: Task<()>,
}

impl SamplesTable {
    pub fn from_config(
        cfg: &SamplesTableConfig,
        session: crate::Session,
        cx: &mut Context<Self>,
    ) -> Self {
        let db = session.db().clone();
        let table = cx.new(|_| Table::new(SamplesDelegate::new()));
        let components = cfg
            .components
            .iter()
            .map(|text| {
                let source = Binding::from_text(text, &session, cx);
                let session = session.clone();
                cx.new(|_| SampleSource::new(source, session))
            })
            .collect();
        let mut view = Self {
            components,
            time_format: cfg.time_format,
            title: SharedString::default(),
            bound: Vec::new(),
            sources: Vec::new(),
            head: None,
            selected_time: None,
            built: None,
            history_start: None,
            newer: 0,
            table,
            _binding_changes: crate::data_binding::watch_registrations(db.clone(), cx),
            session,
        };
        view.sync_sources(cx);
        view
    }

    pub fn to_config(&self, cx: &gpui::App) -> SamplesTableConfig {
        SamplesTableConfig {
            components: self
                .components
                .iter()
                .map(|source| source.read(cx).source.text(self.session.db()))
                .collect(),
            time_format: self.time_format,
        }
    }

    pub fn title(&self) -> &SharedString {
        &self.title
    }

    /// Follow the components' bindings, starting over when the inspector
    /// has changed what the list names, and hand the delegate the
    /// timeline's clock.
    fn sync_sources(&mut self, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let mut bound = Vec::with_capacity(self.components.len());
        self.sources = self
            .components
            .clone()
            .into_iter()
            .filter_map(|source| {
                source.update(cx, |source, cx| {
                    let data = source.follow(weak.clone(), cx);
                    bound.push(source.source.id());
                    data
                })
            })
            .collect();
        if bound != self.bound {
            self.bound = bound;
            self.head = None;
            self.selected_time = None;
            self.built = None;
            self.history_start = None;
            self.newer = 0;
            self.table.update(cx, |table, cx| {
                table.delegate_mut().mux = Mux::default();
                cx.notify();
            });
        }
        self.title = match self.sources.as_slice() {
            [] => SharedString::new_static("Samples"),
            [only] => only.name.clone(),
            sources => {
                let names: Vec<&str> = sources.iter().map(|s| s.name.as_ref()).collect();
                names.join(", ").into()
            }
        };
        let time_format = self.time_format;
        let config = crate::temporal::config(&self.session, cx);
        let origin = crate::temporal::display::origin(
            &config,
            &crate::temporal::snapshot(&self.session, cx).context,
        );
        self.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            let clock = &mut delegate.clock;
            if delegate.time_format != time_format
                || clock.origin != origin
                || clock.timezone != config.timezone
            {
                delegate.time_format = time_format;
                clock.origin = origin;
                if clock.timezone != config.timezone {
                    clock.zone = crate::temporal::display::zone(&config.timezone);
                    clock.timezone = config.timezone.clone();
                }
                cx.notify();
            }
        });
    }

    /// Bring the index up to date with the series and the anchor.
    ///
    /// Runs on every wake and every render, and rebuilds only when the
    /// anchor or a source's newest stamp or manifest moved. The anchor
    /// follows the head while the table is at its top, so scrolling back up
    /// by hand is enough to return to live.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.sources.is_empty() {
            return;
        }
        let sources = self.sources.clone();
        let histories: Vec<_> = self
            .components
            .iter()
            .filter_map(|source| {
                crate::data_binding::BoundHistory::for_binding(
                    &source.read(cx).source,
                    &self.session,
                    cx,
                )
            })
            .collect();
        let Some(latest) = sources
            .iter()
            .filter_map(|s| s.component.time_series.latest().map(|l| l.timestamp()))
            .max()
            .or_else(|| {
                histories
                    .iter()
                    .filter_map(|h| h.extent())
                    .map(|r| Timestamp(r.end.0.saturating_sub(1)))
                    .max()
            })
        else {
            return;
        };
        let selected = (!crate::temporal::is_live(&self.session, cx))
            .then(|| crate::temporal::view_time(&self.session, cx))
            .flatten();
        if self.head.is_none() || self.table.read(cx).at_top() {
            if selected != self.selected_time {
                self.selected_time = selected;
                self.history_start = None;
            }
            self.head = crate::temporal::view_time(&self.session, cx).or(Some(latest));
        }
        let head = self.head.expect("anchored above");
        if !histories.is_empty() {
            // Request a bounded page, even before an expression has emitted
            // its first sample (for example, a windowed spectrum).
            let start = self
                .history_start
                .get_or_insert(Timestamp(head.0.saturating_sub(HISTORY_PAGE_US)));
            if self.table.read(cx).near_bottom()
                && histories.iter().all(|h| h.landed(*start..head))
                && histories
                    .iter()
                    .any(|h| h.extent().is_some_and(|extent| extent.start < *start))
            {
                // Past the oldest sample held, so a page of history already
                // resident is skipped rather than walked a page per frame.
                let held = histories
                    .iter()
                    .filter_map(|h| h.component.time_series.start_timestamp())
                    .min();
                let from = held.map_or(*start, |held| held.min(*start));
                *start = Timestamp(from.0.saturating_sub(HISTORY_PAGE_US));
            }
            let range = *start..Timestamp(head.0.saturating_add(1));
            // The table pages backwards, so `range` only grows a page at a
            // time as the user scrolls; each page is computed whatever it
            // costs rather than left blank.
            for history in &histories {
                history.request(range.clone(), u64::MAX, cx);
            }
        }
        let state: Vec<_> = sources
            .iter()
            .map(|s| {
                let series = &s.component.time_series;
                (
                    s.component.component_id,
                    series.latest().map(|l| l.timestamp()),
                    series.manifest().generation,
                )
            })
            .collect();
        let built = (head, state);
        if self.built.as_ref() == Some(&built) {
            return;
        }
        self.built = Some(built);
        self.table.update(cx, |table, cx| {
            let mux = &mut table.delegate_mut().mux;
            mux.update(sources, head);
            self.newer = mux.newer();
            cx.notify();
        });
        cx.notify();
    }

    fn jump_to_live(&mut self, cx: &mut Context<Self>) {
        self.head = None;
        self.table.update(cx, |table, _| table.scroll_to_top());
        self.refresh(cx);
    }
}

impl Render for SamplesTable {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_sources(cx);
        self.refresh(cx);
        let theme = theme(cx);

        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_primary)
            .text_color(theme.text_primary)
            .text_size(ui_px(12.0));

        if self.bound.iter().all(|id| *id == ComponentId(0)) {
            return root.child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_color(theme.text_tertiary)
                    .child("No components"),
            );
        }

        root = root.child(self.table.clone());
        if self.newer > 0 {
            root = root.child(
                div()
                    .id("samples-newer")
                    .absolute()
                    .top(ui_px(HEADER_HEIGHT + 6.0))
                    .right(ui_px(10.0))
                    .px(ui_px(8.0))
                    .py(ui_px(2.0))
                    .rounded_full()
                    .bg(theme.pill_bg)
                    .border_1()
                    .border_color(theme.pill_border)
                    .shadow_sm()
                    .text_size(ui_px(10.0))
                    .text_color(theme.text_secondary)
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme.text_primary))
                    .child(SharedString::from(format!("↑ {} newer", self.newer)))
                    .on_click(cx.listener(|this, _, _, cx| this.jump_to_live(cx))),
            );
        }
        root
    }
}

/// Random access into a component's resident history, newest first.
///
/// One entry per node, with the count of samples at or before the anchor
/// stamp that the node contributes and a running total ahead of it. A row
/// finds its node by the totals and its sample by counting back from the
/// node's anchored end, since nodes store oldest first.
struct SampleIndex {
    nodes: Vec<IndexedNode>,
    /// Rows ahead of each node.
    starts: Vec<usize>,
    rows: usize,
    /// Samples newer than the anchor, across every node.
    newer: usize,
}

struct IndexedNode {
    slice: TimeSeriesNodeSlice,
    /// Samples at or before the anchor.
    used: usize,
}

impl SampleIndex {
    fn build(series: &TimeSeries, head: Timestamp) -> Self {
        let mut index = Self {
            nodes: Vec::new(),
            starts: Vec::new(),
            rows: 0,
            newer: 0,
        };
        for slice in series.iter_node_slices() {
            let stamps = slice.full_timestamps();
            let used = stamps.partition_point(|t| t.0 <= head.0);
            index.newer += stamps.len() - used;
            if used == 0 {
                continue;
            }
            index.starts.push(index.rows);
            index.rows += used;
            index.nodes.push(IndexedNode { slice, used });
        }
        index
    }

    /// The stamp and value bytes of row `row`, newest first.
    fn sample(&self, row: usize, element_size: usize) -> Option<(Timestamp, &[u8])> {
        if row >= self.rows {
            return None;
        }
        let at = self.starts.partition_point(|&start| start <= row) - 1;
        let node = &self.nodes[at];
        let local = row - self.starts[at];
        let ix = node.used - 1 - local;
        let stamp = *node.slice.full_timestamps().get(ix)?;
        let start = ix * element_size;
        let bytes = node.slice.full_data().get(start..start + element_size)?;
        Some((stamp, bytes))
    }
}

/// What decoding one component's samples needs.
struct SourceData {
    name: SharedString,
    component: Component,
    formatter: ValueFormatter,
    element_names: Vec<SharedString>,
}

impl SourceData {
    fn new(db: &DB, component: Component) -> Self {
        let meta = resolve_metadata(db, component.component_id);
        Self {
            name: meta.component_name,
            component,
            formatter: meta.formatter,
            element_names: meta.element_names,
        }
    }
}

/// One source's index, as of the last build.
struct Stream {
    data: Arc<SourceData>,
    index: SampleIndex,
    generation: u64,
}

impl Stream {
    /// The stamp and value bytes of this source's `rank`th sample, oldest
    /// first.
    fn by_rank(&self, rank: usize) -> Option<(Timestamp, &[u8])> {
        let row = self.index.rows.checked_sub(rank + 1)?;
        self.index.sample(row, self.data.component.schema.size())
    }
}

/// Several sources' samples interleaved by stamp.
///
/// `order` names each sample by its source and its rank within that source,
/// oldest first, so a row is a lookup into its source's own index. A single
/// source needs no order at all. Between manifest changes sources only grow
/// at their newest end, so an update merges just the new samples into the
/// order's tail; anything else rebuilds it.
#[derive(Default)]
struct Mux {
    streams: Vec<Stream>,
    order: Vec<(u16, u32)>,
}

impl Mux {
    fn rows(&self) -> usize {
        match self.streams.as_slice() {
            [single] => single.index.rows,
            _ => self.order.len(),
        }
    }

    fn newer(&self) -> usize {
        self.streams.iter().map(|s| s.index.newer).sum()
    }

    fn update(&mut self, sources: Vec<Arc<SourceData>>, head: Timestamp) {
        let streams: Vec<Stream> = sources
            .into_iter()
            .map(|data| {
                let series = &data.component.time_series;
                Stream {
                    index: SampleIndex::build(series, head),
                    generation: series.manifest().generation,
                    data,
                }
            })
            .collect();
        let extends = self.streams.len() == streams.len()
            && self.streams.iter().zip(&streams).all(|(old, new)| {
                Arc::ptr_eq(&old.data, &new.data)
                    && old.generation == new.generation
                    && old.index.rows <= new.index.rows
            });
        let seen: Vec<usize> = if extends {
            self.streams.iter().map(|s| s.index.rows).collect()
        } else {
            self.order.clear();
            vec![0; streams.len()]
        };
        self.streams = streams;
        if self.streams.len() < 2 {
            self.order.clear();
            return;
        }
        let stamp = |streams: &[Stream], (source, rank): (u16, u32)| {
            streams[source as usize]
                .by_rank(rank as usize)
                .map_or(i64::MIN, |(t, _)| t.0)
        };
        let mut fresh: Vec<(i64, u16, u32)> = self
            .streams
            .iter()
            .zip(seen)
            .enumerate()
            .flat_map(|(source, (stream, seen))| {
                (seen..stream.index.rows).map(move |rank| (source as u16, rank as u32))
            })
            .map(|entry| (stamp(&self.streams, entry), entry.0, entry.1))
            .collect();
        let Some(&first) = fresh.iter().min() else {
            return;
        };
        // A lagging source can land samples older than the order's newest,
        // so the tail from there is merged again.
        let from = self
            .order
            .partition_point(|&e| (stamp(&self.streams, e), e.0, e.1) < first);
        fresh.extend(
            self.order
                .drain(from..)
                .map(|e| (stamp(&self.streams, e), e.0, e.1)),
        );
        fresh.sort_unstable();
        self.order
            .extend(fresh.into_iter().map(|(_, source, rank)| (source, rank)));
    }

    /// Row `row`, newest first: its source, stamp and value bytes.
    fn sample(&self, row: usize) -> Option<(&SourceData, Timestamp, &[u8])> {
        let (stream, rank) = match self.streams.as_slice() {
            [single] => (single, single.index.rows.checked_sub(row + 1)?),
            _ => {
                let at = self.order.len().checked_sub(row + 1)?;
                let (source, rank) = self.order[at];
                (&self.streams[source as usize], rank as usize)
            }
        };
        let (stamp, bytes) = stream.by_rank(rank)?;
        Some((&stream.data, stamp, bytes))
    }
}

const COL_TIME: usize = 0;

/// Table delegate: the interleaved index plus how to show a stamp. Empty
/// until a component registers.
pub struct SamplesDelegate {
    mux: Mux,
    time_format: SampleTimeFormat,
    clock: SampleClock,
    style: StripStyle,
}

impl SamplesDelegate {
    fn new() -> Self {
        Self {
            mux: Mux::default(),
            time_format: SampleTimeFormat::default(),
            clock: SampleClock::default(),
            style: StripStyle::boxes().with_intrinsic_width(),
        }
    }

    /// The Component column, shown when rows need saying which component
    /// they came from.
    fn component_col(&self) -> Option<usize> {
        (self.mux.streams.len() > 1).then_some(COL_TIME + 1)
    }
}

impl TableDelegate for SamplesDelegate {
    fn columns(&self) -> Vec<Column> {
        let mut columns = vec![Column::new("Time", self.time_format.width())];
        if self.component_col().is_some() {
            columns.push(Column::new("Component", 160.0));
        }
        columns.push(Column::new("Value", 320.0).flex().resizable(false));
        columns
    }

    fn rows_count(&self) -> usize {
        self.mux.rows()
    }

    fn row_height(&self) -> Pixels {
        px(ROW_HEIGHT)
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let Some((source, stamp, bytes)) = self.mux.sample(row_ix) else {
            return div().into_any_element();
        };
        let text_cell = |text: SharedString, color| {
            div()
                .flex()
                .items_center()
                .h_full()
                .px(ui_px(CELL_PAD_X))
                .whitespace_nowrap()
                .overflow_hidden()
                .text_color(color)
                .child(text)
                .into_any_element()
        };
        if col_ix == COL_TIME {
            return text_cell(
                self.time_format.format(stamp, &self.clock).into(),
                theme.text_tertiary,
            );
        }
        if self.component_col() == Some(col_ix) {
            return text_cell(source.name.clone(), theme.text_secondary);
        }
        let Ok((_size, view)) = source.component.schema.parse_value(bytes) else {
            return div().into_any_element();
        };
        let cells = source.formatter.format_cells(&view, &source.element_names);
        // One line per row, scrolling sideways when the strip is wider than
        // the column; axis-restricted so the wheel still scrolls the table.
        let mut line = render_static_cells(row_ix, &cells, &self.style, &theme);
        if cells.len() > 1 {
            line = line.min_w(ui_px(strip_row_width(cells.len())));
        }
        line.style().flex_shrink = Some(0.0);
        let mut scroll = div()
            .id(("samples-strip", row_ix))
            .flex()
            .items_center()
            .h_full()
            .px(ui_px(4.0))
            .overflow_x_scroll()
            .child(line);
        scroll.style().restrict_scroll_to_axis = Some(true);
        scroll.into_any_element()
    }

    fn sort_column(&mut self, _: usize, _: ColumnSort, _: &mut Context<Table<Self>>) {}
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metor_db::ComponentSchema;
    use metor_proto::types::PrimType;

    use super::*;

    /// A scalar F64 component holding the stamps `1..=n`, each sample's
    /// value equal to its stamp.
    async fn series_of(n: i64) -> (tempfile::TempDir, Component) {
        let temp = tempfile::tempdir().unwrap();
        let db = DB::create(temp.path().join("db")).unwrap();
        let id = ComponentId::new("samples.test");
        db.with_state_mut(|state| {
            state.insert_component(id, ComponentSchema::new(PrimType::F64, &[][..]), &db.path)
        })
        .unwrap();
        let component = db
            .with_state(|state| state.get_component(id).cloned())
            .unwrap();
        for i in 1..=n {
            component
                .push_buf(Timestamp(i), &(i as f64).to_le_bytes())
                .unwrap();
        }
        for _ in 0..200 {
            if component.time_series.latest().map(|l| l.timestamp()) == Some(Timestamp(n)) {
                break;
            }
            stellarator::sleep(Duration::from_millis(5)).await;
        }
        (temp, component)
    }

    fn value(bytes: &[u8]) -> f64 {
        f64::from_le_bytes(bytes.try_into().unwrap())
    }

    #[stellarator::test]
    async fn rows_run_newest_first() {
        let (_temp, component) = series_of(5).await;
        let index = SampleIndex::build(&component.time_series, Timestamp(5));
        assert_eq!(index.rows, 5);
        assert_eq!(index.newer, 0);
        for row in 0..5 {
            let (stamp, bytes) = index.sample(row, 8).unwrap();
            assert_eq!(stamp, Timestamp(5 - row as i64));
            assert_eq!(value(bytes), (5 - row) as f64);
        }
        assert!(index.sample(5, 8).is_none());
    }

    #[stellarator::test]
    async fn the_anchor_hides_newer_samples_and_counts_them() {
        let (_temp, component) = series_of(5).await;
        let index = SampleIndex::build(&component.time_series, Timestamp(3));
        assert_eq!(index.rows, 3);
        assert_eq!(index.newer, 2);
        assert_eq!(index.sample(0, 8).unwrap().0, Timestamp(3));
        assert_eq!(index.sample(2, 8).unwrap().0, Timestamp(1));
    }

    #[stellarator::test]
    async fn an_anchor_before_the_first_sample_is_empty() {
        let (_temp, component) = series_of(3).await;
        let index = SampleIndex::build(&component.time_series, Timestamp(0));
        assert_eq!(index.rows, 0);
        assert_eq!(index.newer, 3);
        assert!(index.sample(0, 8).is_none());
    }

    /// Push `stamps` onto a fresh F64 component named `name` in `db`, each
    /// value equal to its stamp, and wait until they are resident.
    async fn push_stamps(db: &DB, name: &str, stamps: &[i64]) -> Arc<SourceData> {
        let id = ComponentId::new(name);
        let component = match db.with_state(|state| state.get_component(id).cloned()) {
            Some(component) => component,
            None => {
                db.with_state_mut(|state| {
                    state.insert_component(
                        id,
                        ComponentSchema::new(PrimType::F64, &[][..]),
                        &db.path,
                    )
                })
                .unwrap();
                db.with_state(|state| state.get_component(id).cloned())
                    .unwrap()
            }
        };
        for &t in stamps {
            component
                .push_buf(Timestamp(t), &(t as f64).to_le_bytes())
                .unwrap();
        }
        let last = stamps.last().copied().map(Timestamp);
        for _ in 0..200 {
            if component.time_series.latest().map(|l| l.timestamp()) == last {
                break;
            }
            stellarator::sleep(Duration::from_millis(5)).await;
        }
        Arc::new(SourceData::new(db, component))
    }

    fn rows_of(mux: &Mux) -> Vec<(SharedString, i64)> {
        (0..mux.rows())
            .map(|row| {
                let (source, stamp, bytes) = mux.sample(row).unwrap();
                assert_eq!(value(bytes), stamp.0 as f64);
                (source.name.clone(), stamp.0)
            })
            .collect()
    }

    #[stellarator::test]
    async fn sources_interleave_newest_first_and_extend_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let db = DB::create(temp.path().join("db")).unwrap();
        let a = push_stamps(&db, "mux.a", &[1, 4, 6]).await;
        let b = push_stamps(&db, "mux.b", &[2, 3, 7]).await;
        let mut mux = Mux::default();
        mux.update(vec![a.clone(), b.clone()], Timestamp(6));
        let (an, bn) = (a.name.clone(), b.name.clone());
        assert_eq!(
            rows_of(&mux),
            [
                (an.clone(), 6),
                (an.clone(), 4),
                (bn.clone(), 3),
                (bn.clone(), 2),
                (an.clone(), 1)
            ]
        );
        assert_eq!(mux.newer(), 1);

        // `a` runs ahead, then `b` catches up with a sample older than it.
        push_stamps(&db, "mux.a", &[9]).await;
        mux.update(vec![a.clone(), b.clone()], Timestamp(9));
        assert_eq!(mux.sample(0).unwrap().1, Timestamp(9));
        push_stamps(&db, "mux.b", &[8]).await;
        mux.update(vec![a.clone(), b.clone()], Timestamp(9));
        assert_eq!(
            rows_of(&mux)[..4],
            [
                (an.clone(), 9),
                (bn.clone(), 8),
                (bn.clone(), 7),
                (an.clone(), 6)
            ]
        );
        assert_eq!(mux.rows(), 8);

        mux.update(vec![b.clone()], Timestamp(9));
        assert_eq!(mux.rows(), 4);
        assert_eq!(mux.sample(0).unwrap().1, Timestamp(8));
    }

    #[gpui::test]
    fn browsing_preserves_anchor_and_page_until_returning_to_top(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(temp.path().join("db")).unwrap());
        let session = cx.update(|cx| crate::Session::new(db.clone(), cx));
        let id = ComponentId::new("samples.test");
        db.with_state_mut(|state| {
            state.insert_component(id, ComponentSchema::new(PrimType::F64, &[][..]), &db.path)
        })
        .unwrap();
        let component = db
            .with_state(|state| state.get_component(id).cloned())
            .unwrap();
        let values = [
            10f64.to_le_bytes(),
            20f64.to_le_bytes(),
            100f64.to_le_bytes(),
        ];
        component
            .time_series
            .install_samples(
                8,
                [10, 20, 100]
                    .into_iter()
                    .zip(&values)
                    .map(|(t, bytes)| (Timestamp(t), bytes.as_slice())),
                metor_db::manifest::SpanSource::RemoteFetch,
            )
            .unwrap();
        let view = cx.update(|cx| {
            crate::temporal::dispatch(
                &session,
                crate::temporal::TimeAction::Seek(crate::temporal::TimeExpr::fixed(Timestamp(20))),
                cx,
            )
            .unwrap();
            cx.new(|cx| {
                SamplesTable::from_config(
                    &SamplesTableConfig {
                        components: vec!["samples.test".into()],
                        ..Default::default()
                    },
                    session.clone(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.head, Some(Timestamp(20)));
                // An unscrollable table counts as at its bottom, but paging
                // stops once the page reaches past the oldest sample.
                view.refresh(cx);
                assert_eq!(view.history_start, Some(Timestamp(20 - HISTORY_PAGE_US)));
                view.history_start = Some(Timestamp(-120_000_000));
                view.table.update(cx, |table, _| {
                    table.set_scroll_offset(gpui::point(px(0.), px(-100.)))
                });
                assert!(!view.table.read(cx).at_top());
            })
        });
        for selected in [30, 80, 10] {
            cx.update(|cx| {
                crate::temporal::dispatch(
                    &session,
                    crate::temporal::TimeAction::Seek(crate::temporal::TimeExpr::fixed(Timestamp(
                        selected,
                    ))),
                    cx,
                )
                .unwrap();
                view.update(cx, |view, cx| {
                    view.refresh(cx);
                    assert_eq!(view.head, Some(Timestamp(20)));
                    assert_eq!(view.selected_time, Some(Timestamp(20)));
                    assert_eq!(view.history_start, Some(Timestamp(-120_000_000)));
                    assert_eq!(
                        view.table.read(cx).delegate().mux.sample(0).unwrap().1,
                        Timestamp(20)
                    );
                });
            });
        }
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.table.update(cx, |table, _| {
                    table.set_scroll_offset(gpui::point(px(0.), px(0.)))
                });
                view.refresh(cx);
                assert_eq!(view.head, Some(Timestamp(10)));
                assert_eq!(view.selected_time, Some(Timestamp(10)));
                assert_eq!(view.history_start, Some(Timestamp(10 - 60_000_000)));
                assert_eq!(
                    view.table.read(cx).delegate().mux.sample(0).unwrap().1,
                    Timestamp(10)
                );
            })
        });
    }

    #[gpui::test]
    fn the_add_page_adds_checked_components_in_order(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(temp.path().join("db")).unwrap());
        for name in ["a.x", "b.y", "c.z"] {
            let id = ComponentId::new(name);
            db.with_state_mut(|state| {
                state.insert_component(id, ComponentSchema::new(PrimType::F64, &[][..]), &db.path)
            })
            .unwrap();
            let metadata = metor_proto_wkt::ComponentMetadata {
                component_id: id,
                name: name.to_string(),
                metadata: Default::default(),
            };
            db.with_state_mut(|state| state.set_component_metadata(metadata, &db.path))
                .unwrap();
        }
        let added: Arc<Mutex<Vec<String>>> = Arc::default();
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            let mut rows = add_sources_rows(
                crate::Session::new(db.clone(), cx),
                Arc::new({
                    let added = added.clone();
                    let db = db.clone();
                    move |bindings, _cx| {
                        let mut added = added.lock().unwrap();
                        added.extend(bindings.iter().map(|b| b.text(&db)));
                    }
                }),
            );
            let mut activate = |label: &str| {
                rows.iter_mut()
                    .find(|row| row.label() == label)
                    .unwrap()
                    .activate(window, cx)
            };
            assert!(matches!(activate("Continue"), RowAction::Handled));
            activate("c.z");
            activate("a.x");
            activate("b.y");
            activate("b.y");
            assert!(matches!(activate("Continue"), RowAction::Dismiss));
        });
        assert_eq!(*added.lock().unwrap(), ["c.z", "a.x"]);
    }

    #[test]
    fn config_round_trips() {
        let cfg = SamplesTableConfig {
            components: vec!["=a.b * 2".into(), "c.d".into()],
            time_format: SampleTimeFormat::Elapsed,
        };
        let back: SamplesTableConfig =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back.components, cfg.components);
        assert_eq!(back.time_format, cfg.time_format);
        let partial: SamplesTableConfig = serde_json::from_str("{}").unwrap();
        assert!(partial.components.is_empty());
    }

    #[test]
    fn a_first_component_and_further_ones_load_as_one_list() {
        let old: SamplesTableConfig = serde_json::from_str(
            r#"{"component": "a.b", "more_components": ["c.d"], "time_format": "Utc"}"#,
        )
        .unwrap();
        assert_eq!(old.components, ["a.b", "c.d"]);
        assert_eq!(old.time_format, SampleTimeFormat::Utc);
        let unbound: SamplesTableConfig =
            serde_json::from_str(r#"{"component": "", "more_components": []}"#).unwrap();
        assert!(unbound.components.is_empty());
    }
}
