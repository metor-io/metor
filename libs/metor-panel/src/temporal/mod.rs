//! Shared display time, independent of ingestion and the live expression runtime.
pub(crate) mod display;
/// Instants and ranges as people write them.
pub use metor_time as model;
pub(crate) mod picker;
pub(crate) mod samples;
#[cfg(test)]
mod tests;

use crate::Session;
pub use display::TimeDisplay;
use gpui::{App, AppContext, Context, Entity};
use metor_db::{Component, DB};
use metor_proto::types::{ComponentId, Timestamp};
pub use model::{Anchor, DEFAULT_SESSION_LOOKBACK, T0, TimeContext, TimeExpr, TimeRangeSpec};
use serde::{Deserialize, Serialize};
use std::{ops::Range, sync::Arc, time::Duration};
use web_time::Instant;

impl From<crate::views::time_series::TimeRangeBehavior> for TimeRangeSpec {
    fn from(old: crate::views::time_series::TimeRangeBehavior) -> Self {
        use crate::views::time_series::time_range::Offset;
        let endpoint = |o| match o {
            Offset::Earliest(d) => TimeExpr::new(
                Anchor::DataStart,
                d.as_micros().min(i64::MAX as u128) as i64,
            ),
            Offset::Latest(d) => TimeExpr::new(
                Anchor::DataEnd,
                -(d.as_micros().min(i64::MAX as u128) as i64),
            ),
            Offset::Fixed(t) => TimeExpr::fixed(t),
            Offset::Expression(expr) => expr,
        };
        Self {
            start: endpoint(old.start),
            end: endpoint(old.end),
        }
    }
}

impl From<TimeRangeSpec> for crate::views::time_series::TimeRangeBehavior {
    fn from(range: TimeRangeSpec) -> Self {
        use crate::views::time_series::time_range::Offset;
        Self {
            start: Offset::Expression(range.start),
            end: Offset::Expression(range.end),
        }
    }
}

/// The [`TemporalConfig::version`] this build writes. Version 1 layouts
/// predate [`Anchor::Session`], and their full range was almost always the
/// old default rather than a choice, so restoring one moves it to the new
/// default.
const TEMPORAL_VERSION: u32 = 2;

/// Persisted temporal intent; playback always restores paused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemporalConfig {
    pub version: u32,
    pub view: TimeExpr,
    pub range: TimeRangeSpec,
    pub timezone: String,
    pub display: TimeDisplay,
    pub t0: T0,
    pub source_clock: Option<ComponentId>,
    pub wall_clock: bool,
    pub scope_prefix: String,
    pub rate: f64,
    pub step_micros: i64,
}
impl Default for TemporalConfig {
    fn default() -> Self {
        Self {
            version: TEMPORAL_VERSION,
            view: TimeExpr::LIVE,
            range: TimeRangeSpec::SESSION,
            timezone: "UTC".into(),
            display: TimeDisplay::Timestamp,
            t0: T0::default(),
            source_clock: None,
            wall_clock: false,
            scope_prefix: String::new(),
            rate: 1.0,
            step_micros: 1_000_000,
        }
    }
}

/// All consumers resolve against this same clock snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporalSnapshot {
    pub context: TimeContext,
    pub range: Option<Range<Timestamp>>,
    pub live: bool,
    pub playing: bool,
    pub revision: u64,
    pub error: Option<String>,
}

struct Playback {
    base: Timestamp,
    started: Instant,
    bounds: Range<Timestamp>,
}

/// One application clock drives replay and all following views.
pub struct TemporalController {
    db: Arc<DB>,
    pub config: TemporalConfig,
    pub snapshot: TemporalSnapshot,
    published: Option<TemporalSnapshot>,
    playback: Option<Playback>,
    resume_live: bool,
    followed: Arc<Followed>,
    /// Newest sample across the followed components at the last tick.
    data_head: Option<Timestamp>,
    /// When readers were last notified; see the end of [`Self::tick`].
    last_notify: Instant,
    /// When history was last scanned, or `None` to scan at the next tick.
    last_bounds: Option<Instant>,
    bounds_busy: bool,
    /// Counts published snapshots, so a reader can tell whether one moved.
    pub(crate) published_revision: u64,
    _bounds: gpui::Task<()>,
    _tick: gpui::Task<()>,
}

/// What a session's clock tells the views that follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemporalEvent {
    /// The published snapshot changed. Views that show time repaint on
    /// this; a full window refresh would also re-lay-out every cached pane
    /// that doesn't.
    Revised,
    /// Plots were asked to line their x ranges up with each other.
    SyncPlots,
}

impl gpui::EventEmitter<TemporalEvent> for TemporalController {}

/// Tick spacing when no display reports a refresh rate.
const FALLBACK_FRAME: Duration = Duration::from_micros(16_667);
/// Longest the controller sleeps with no new data: it still rescans history
/// bounds and ages live freshness.
const IDLE_TICK: Duration = Duration::from_millis(250);
/// How long after the data head last moved the controller keeps looking
/// every frame before it goes back to sleeping on commits.
const STREAM_GRACE: Duration = Duration::from_secs(1);

/// How often history is scanned again when nothing says it changed: old data
/// can also go away, or a series can start before the rest in data time.
const RESCAN: Duration = Duration::from_secs(2);

/// The components a clock follows, and their extent at the last scan.
///
/// A scan reads every component, which for a peer with tens of thousands
/// takes milliseconds, so it only repeats when the db has [`Changes`], or
/// every [`RESCAN`].
#[derive(Default)]
struct Followed {
    components: Vec<Component>,
    found_at: Option<(String, Changes)>,
    scanned: Option<Instant>,
    extent: Option<Range<Timestamp>>,
}

/// What a scan's result depends on besides live samples.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Changes {
    components: u64,
    metadata: u64,
    earliest: Timestamp,
    has_samples: bool,
}

impl Changes {
    fn of(db: &DB) -> Self {
        Self {
            components: db.vtable_gen.latest(),
            metadata: db.metadata_gen.latest(),
            earliest: db.earliest_timestamp.latest(),
            has_samples: newest_sample(db).is_some(),
        }
    }
}

fn newest_sample(db: &DB) -> Option<Timestamp> {
    Some(db.last_sample.latest()).filter(|t| t.0 != i64::MIN)
}

impl Followed {
    /// These components, or the ones `db` holds under `scope` by now, with
    /// their extent. Can touch every component, so it runs off the UI thread.
    fn refresh(self: Arc<Self>, db: &DB, scope: &str, now: Instant) -> Arc<Self> {
        // Read before the components, so a change that lands in between is
        // found by the next scan.
        let changes = Changes::of(db);
        let fresh = self
            .scanned
            .is_some_and(|at| now.saturating_duration_since(at) < RESCAN);
        let found = self.found_at.as_ref().filter(|(at, _)| at == scope);
        if fresh && found.is_some_and(|(_, at)| *at == changes) {
            return self;
        }
        let same_components = found.is_some_and(|(_, at)| {
            (at.components, at.metadata) == (changes.components, changes.metadata)
        });
        let components = if same_components {
            self.components.clone()
        } else {
            db.with_state(|state| {
                state
                    .component_metadata_iter()
                    .filter(|(_, m)| m.name.starts_with(scope) && metor_db::is_recorded(m))
                    .filter_map(|(id, _)| state.get_component(*id).cloned())
                    .collect()
            })
        };
        Arc::new(Self {
            extent: extent_of(&components),
            components,
            found_at: Some((scope.to_owned(), changes)),
            scanned: Some(now),
        })
    }

    /// The newest sample of what's followed. The db keeps the one across all
    /// recorded components; a scope has to look at its own.
    fn head(&self, db: &DB, scope: &str) -> Option<Timestamp> {
        if scope.is_empty() {
            return newest_sample(db);
        }
        self.components
            .iter()
            .filter_map(|c| c.time_series.latest())
            .map(|latest| latest.timestamp())
            .max()
    }
}

/// From the first sample any of `components` has to the last, both included.
fn extent_of(components: &[Component]) -> Option<Range<Timestamp>> {
    components
        .iter()
        .filter_map(crate::data_binding::component_extent)
        .map(|r| r.start..Timestamp(r.end.0.saturating_sub(1)))
        .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
}

/// One frame of the fastest attached display, so time advances at the
/// highest rate any window can show.
fn frame_interval(cx: &App) -> Duration {
    cx.displays()
        .iter()
        .filter_map(|d| d.refresh_interval())
        .min()
        .unwrap_or(FALLBACK_FRAME)
}
impl TemporalController {
    /// Start the clock for `db`'s session.
    pub(crate) fn new(db: Arc<DB>, cx: &mut App) -> Entity<Self> {
        let controller = cx.new(|cx: &mut Context<Self>| {
            let tick = cx.spawn(async move |this, cx| {
                let mut last_tick = Instant::now();
                let mut last_head = None;
                let mut last_activity = Instant::now();
                loop {
                    // Never tick faster than the fastest display can show.
                    let frame = cx.update(|cx| frame_interval(cx));
                    let since = last_tick.elapsed();
                    if since < frame {
                        cx.background_executor().timer(frame - since).await;
                    }
                    let Ok((continuous, db)) = this.update(cx, |this, _| {
                        (this.advances_without_data(), this.db.clone())
                    }) else {
                        break;
                    };
                    // While data streams, look every frame: a committed sample
                    // can land a moment after the db first hears of it. Once it
                    // has been quiet a while, sleep until one arrives.
                    if !continuous && last_activity.elapsed() >= STREAM_GRACE {
                        let sample = async {
                            let _ = db.last_sample.wait_queue.wait().await;
                        };
                        futures_lite::future::race(sample, async {
                            cx.background_executor().timer(IDLE_TICK).await;
                        })
                        .await;
                    }
                    last_tick = Instant::now();
                    let Ok(head) = this.update(cx, |this, cx| {
                        this.tick(Instant::now(), cx);
                        this.data_head
                    }) else {
                        break;
                    };
                    if head != last_head {
                        last_head = head;
                        last_activity = Instant::now();
                    }
                }
            });
            let now = Timestamp::now();
            Self {
                db,
                config: TemporalConfig::default(),
                snapshot: TemporalSnapshot {
                    context: TimeContext {
                        live: Some(now),
                        view: Some(now),
                        ..TimeContext::default()
                    },
                    range: None,
                    live: true,
                    playing: false,
                    revision: 0,
                    error: None,
                },
                playback: None,
                published: None,
                resume_live: false,
                followed: Default::default(),
                data_head: None,
                last_notify: Instant::now(),
                last_bounds: None,
                bounds_busy: false,
                published_revision: 0,
                _bounds: gpui::Task::ready(()),
                _tick: tick,
            }
        });
        controller.update(cx, |this, cx| this.tick(Instant::now(), cx));
        controller
    }

    /// Playback and a wall-clock live view move every frame on their own;
    /// everything else only moves when data arrives.
    fn advances_without_data(&self) -> bool {
        self.playback.is_some() || (self.config.wall_clock && self.snapshot.live)
    }

    fn tick(&mut self, now: Instant, cx: &mut Context<Self>) {
        if !self.bounds_busy
            && self
                .last_bounds
                .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_millis(250))
        {
            self.last_bounds = Some(now);
            self.bounds_busy = true;
            let db = self.db.clone();
            let prefix = self.config.scope_prefix.clone();
            let followed = self.followed.clone();
            self._bounds = cx.spawn(async move |this, cx| {
                let scope = prefix.clone();
                let followed = cx
                    .background_executor()
                    .spawn(async move { followed.refresh(&db, &scope, now) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.bounds_busy = false;
                    if this.config.scope_prefix == prefix {
                        this.capture_session(followed.extent.as_ref());
                        this.snapshot.context.extent = followed.extent.clone();
                        this.followed = followed;
                    } else {
                        this.last_bounds = None;
                    }
                    this.tick(Instant::now(), cx);
                });
            });
        }
        let data_head = self.followed.head(&self.db, &self.config.scope_prefix);
        self.data_head = data_head;
        // Historical discovery is throttled; the data-end anchor follows the
        // resident head on every tick, including when a scan returns older bounds.
        if let (Some(extent), Some(head)) = (&mut self.snapshot.context.extent, data_head) {
            extent.end = extent.end.max(head);
        }
        self.snapshot.context.live = match self.config.source_clock {
            Some(id) => self.db.with_state(|s| {
                crate::data_binding::component_extent(s.get_component(id)?)
                    .map(|extent| Timestamp(extent.end.0.saturating_sub(1)))
            }),
            None if self.config.wall_clock => Some(Timestamp::now()),
            None => data_head
                .max(self.snapshot.context.extent.as_ref().map(|e| e.end))
                .or_else(|| Some(Timestamp::now())),
        };
        let view = if let Some(playback) = &self.playback {
            let elapsed =
                now.duration_since(playback.started).as_secs_f64() * 1e6 * self.config.rate;
            let t = Timestamp(
                playback
                    .base
                    .0
                    .saturating_add(elapsed.min(i64::MAX as f64) as i64)
                    .min(playback.bounds.end.0),
            );
            if t >= playback.bounds.end {
                self.config.view = TimeExpr::fixed(t);
                self.playback = None;
            }
            Ok(t)
        } else {
            self.config.view.resolve(&self.snapshot.context)
        };
        self.snapshot.context.view = view.as_ref().ok().copied();
        let range = self.config.range.resolve(&self.snapshot.context);
        self.snapshot.range = range.as_ref().ok().cloned();
        self.snapshot.error = view.err().or_else(|| range.err());
        self.snapshot.live = self.config.view == TimeExpr::LIVE && self.playback.is_none();
        self.snapshot.playing = self.playback.is_some();
        if self.published.as_ref() != Some(&self.snapshot) {
            self.published = Some(self.snapshot.clone());
            self.published_revision = self.published_revision.wrapping_add(1);
            cx.emit(TemporalEvent::Revised);
            self.last_notify = now;
            cx.notify();
        } else if now.saturating_duration_since(self.last_notify) >= IDLE_TICK {
            // Readers still age live freshness when the source clock has
            // stopped. Every notify re-renders whatever read the controller,
            // so an unchanged snapshot only does it this often.
            self.last_notify = now;
            cx.notify();
        }
    }

    pub fn apply(&mut self, action: TimeAction, cx: &mut Context<Self>) -> Result<(), String> {
        match action {
            TimeAction::Seek(expr) => {
                if expr.anchor == Anchor::View {
                    return Err("View time cannot reference itself".into());
                }
                expr.resolve(&self.snapshot.context)?;
                self.config.view = expr;
                self.playback = None;
                self.resume_live = false;
            }
            TimeAction::Range(range) => {
                let mut bounds = range.resolve(&self.snapshot.context)?;
                if let Some(extent) = &self.snapshot.context.extent {
                    bounds.start = bounds.start.max(extent.start);
                    bounds.end = bounds.end.min(Timestamp(extent.end.0.saturating_add(1)));
                }
                if self.playback.is_some() {
                    let base = self.snapshot.context.view.ok_or("No selected time")?;
                    self.config.view = TimeExpr::fixed(base);
                    self.playback = if bounds.contains(&base) {
                        Some(Playback {
                            base,
                            started: Instant::now(),
                            bounds,
                        })
                    } else {
                        None
                    };
                }
                self.config.range = range;
            }
            TimeAction::Pause => {
                self.resume_live = self.snapshot.live;
                self.config.view =
                    TimeExpr::fixed(self.snapshot.context.view.ok_or("No selected time")?);
                self.playback = None;
            }
            TimeAction::Live => {
                self.config.view = TimeExpr::LIVE;
                self.playback = None;
                self.resume_live = false;
            }
            TimeAction::Play { from_start } => {
                if !from_start && self.resume_live {
                    self.config.view = TimeExpr::LIVE;
                    self.playback = None;
                    self.resume_live = false;
                } else {
                    let mut bounds = self.snapshot.range.clone().ok_or("No playback interval")?;
                    if let Some(extent) = &self.snapshot.context.extent {
                        bounds.start = bounds.start.max(extent.start);
                        bounds.end = bounds.end.min(Timestamp(extent.end.0.saturating_add(1)));
                    }
                    if bounds.start >= bounds.end {
                        return Err("No recorded data in this range".into());
                    }
                    let base = if from_start {
                        bounds.start
                    } else {
                        self.snapshot.context.view.ok_or("No selected time")?
                    };
                    if base < bounds.start || base >= bounds.end {
                        return Err("Choose Play from range start".into());
                    }
                    self.resume_live = false;
                    self.config.view = TimeExpr::fixed(base);
                    self.playback = Some(Playback {
                        base,
                        started: Instant::now(),
                        bounds,
                    });
                }
            }
            TimeAction::Step(direction) => {
                self.resume_live = false;
                let step = self
                    .config
                    .step_micros
                    .checked_mul(direction as i64)
                    .ok_or("Step overflow")?;
                let t = self
                    .snapshot
                    .context
                    .view
                    .ok_or("No selected time")?
                    .0
                    .checked_add(step)
                    .ok_or("Timestamp overflow")?;
                self.config.view = TimeExpr::fixed(Timestamp(t));
                self.playback = None;
            }
            TimeAction::Pin => {
                self.config.range =
                    TimeRangeSpec::fixed(self.snapshot.range.clone().ok_or("No range to pin")?);
            }
            TimeAction::Rate(rate) => {
                if !rate.is_finite() || rate <= 0.0 || rate > 100.0 {
                    return Err("Rate must be greater than 0 and at most 100".into());
                }
                if let Some(p) = &mut self.playback {
                    p.base = self.snapshot.context.view.ok_or("No selected time")?;
                    p.started = Instant::now();
                }
                self.config.rate = rate;
            }
            TimeAction::StepSize(step) => {
                if step <= 0 {
                    return Err("Step must be positive".into());
                }
                self.config.step_micros = step;
            }
            TimeAction::Timezone(zone) => {
                model::ParseContext::new(&zone, Timestamp::now(), Timestamp::now())?;
                self.config.timezone = zone;
            }
            TimeAction::Display(display) => self.config.display = display,
            TimeAction::T0(t0) => self.config.t0 = t0,
            TimeAction::Scope(prefix) => {
                self.config.scope_prefix = prefix;
                self.snapshot.context.extent = None;
                self.snapshot.context.session = None;
                self.pause_if_playing();
                self.last_bounds = None;
            }
            TimeAction::SyncPlots => cx.emit(TemporalEvent::SyncPlots),
            TimeAction::WallClock => {
                self.config.wall_clock = true;
                self.config.source_clock = None;
                self.pause_if_playing();
            }
            TimeAction::Clock(source) => {
                self.config.wall_clock = false;
                self.config.source_clock = source;
                self.pause_if_playing();
            }
        }
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        self.tick(Instant::now(), cx);
        Ok(())
    }
    /// Latches where this session's data began from the first non-empty
    /// extent. A mirror can see the peer's sealed history before its first
    /// live sample, and a seal can be long ago, so the db's head (which the
    /// peer's handshake raises to its own) bounds it from below.
    fn capture_session(&mut self, extent: Option<&Range<Timestamp>>) {
        if self.snapshot.context.session.is_some() {
            return;
        }
        let Some(extent) = extent else {
            return;
        };
        let head = self.db.last_updated.latest();
        self.snapshot.context.session = Some(extent.end.max(head));
    }

    /// How far before the data end the default range reaches at least.
    pub fn set_session_lookback(&mut self, lookback: Duration, cx: &mut Context<Self>) {
        self.snapshot.context.lookback = lookback.as_micros().min(i64::MAX as u128) as i64;
        self.tick(Instant::now(), cx);
    }

    fn pause_if_playing(&mut self) {
        if self.playback.take().is_some()
            && let Some(t) = self.snapshot.context.view
        {
            self.config.view = TimeExpr::fixed(t);
        }
    }
    pub(crate) fn clock_source(&self, query: &str) -> Result<Option<ComponentId>, String> {
        if query == "session" {
            return Ok(None);
        }
        if let Some(id) = query.strip_prefix("id:") {
            let id = ComponentId(id.parse().map_err(|_| "Invalid component id")?);
            return self
                .db
                .with_state(|s| s.get_component(id).map(|_| Some(id)))
                .ok_or_else(|| "Clock source is not registered".into());
        }
        self.db
            .with_state(|s| {
                s.component_metadata_iter()
                    .find(|(_, m)| m.name == query)
                    .map(|(id, _)| Some(*id))
            })
            .ok_or_else(|| "Choose session, wall, or a registered clock source".into())
    }
    pub(crate) fn source_names(&self, query: &str) -> Vec<(ComponentId, String)> {
        self.db.with_state(|s| {
            s.component_metadata_iter()
                .filter(|(_, m)| {
                    m.name.starts_with(query) && !m.metadata.contains_key("expression")
                })
                .take(30)
                .map(|(id, m)| (*id, m.name.clone()))
                .collect()
        })
    }
    pub fn saved(&self) -> TemporalConfig {
        let mut config = self.config.clone();
        if self.playback.is_some()
            && let Some(t) = self.snapshot.context.view
        {
            config.view = TimeExpr::fixed(t);
        }
        config
    }
    pub fn restore(&mut self, config: TemporalConfig, cx: &mut Context<Self>) {
        self.playback = None;
        self.resume_live = false;
        self.config = config;
        if self.config.version == 1 {
            self.config.version = TEMPORAL_VERSION;
            if self.config.range == TimeRangeSpec::FULL {
                self.config.range = TimeRangeSpec::SESSION;
            }
        }
        if self.config.version != TEMPORAL_VERSION || self.config.view.anchor == Anchor::View {
            self.config = TemporalConfig::default();
        }
        if !self.config.rate.is_finite() || self.config.rate <= 0.0 || self.config.rate > 100.0 {
            self.config.rate = 1.0;
        }
        if self.config.step_micros <= 0 {
            self.config.step_micros = 1_000_000;
        }
        if jiff::tz::TimeZone::get(&self.config.timezone).is_err()
            && !self.config.timezone.eq_ignore_ascii_case("local")
        {
            self.config.timezone = "UTC".into();
        }
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        self.last_bounds = None;
        self.tick(Instant::now(), cx);
    }
}

/// Commands shared by inspector, palette, toolbar and plot interactions.
#[derive(Clone, Debug)]
pub enum TimeAction {
    Seek(TimeExpr),
    Range(TimeRangeSpec),
    Pause,
    Live,
    Play { from_start: bool },
    Step(i8),
    Pin,
    Rate(f64),
    StepSize(i64),
    Timezone(String),
    Display(TimeDisplay),
    T0(T0),
    Scope(String),
    Clock(Option<ComponentId>),
    WallClock,
    SyncPlots,
}
pub fn dispatch(session: &Session, action: TimeAction, cx: &mut App) -> Result<(), String> {
    session.temporal().update(cx, |c, cx| c.apply(action, cx))
}
/// Open the editor for `session`'s visible time range beside `position`, in the inspector
/// the window's app installed.
pub fn open_range_editor(
    session: &Session,
    position: gpui::Point<gpui::Pixels>,
    window: &mut gpui::Window,
    cx: &mut App,
) {
    if let Some(open) = crate::inspector::open_inspector(cx) {
        let request = crate::inspector::InspectorRequest {
            rows: picker::editor(picker::Target::Range, session, cx),
            mode: crate::inspector::InspectorMode::Anchored(position),
        };
        open(request, window, cx);
    }
}
pub fn snapshot(session: &Session, cx: &App) -> TemporalSnapshot {
    session.temporal().read(cx).snapshot.clone()
}
pub fn view_time(session: &Session, cx: &App) -> Option<Timestamp> {
    session.temporal().read(cx).snapshot.context.view
}
pub fn is_live(session: &Session, cx: &App) -> bool {
    session.temporal().read(cx).snapshot.live
}
/// The instant a plot's relative time labels count from: the time controls'
/// T0, or `fallback` (the plot's earliest loaded sample) when there is none.
pub(crate) fn plot_origin(
    session: &Session,
    cx: &App,
    fallback: impl FnOnce() -> Option<f64>,
) -> Option<f64> {
    let c = session.temporal().read(cx);
    let origin = display::origin(&c.config, &c.snapshot.context);
    origin.map(|t| t.0 as f64).or_else(fallback)
}
pub fn config(session: &Session, cx: &App) -> TemporalConfig {
    session.temporal().read(cx).config.clone()
}

pub(crate) fn paint_playhead(
    area: gpui::Bounds<gpui::Pixels>,
    x: (f64, f64),
    session: &Session,
    window: &mut gpui::Window,
    cx: &App,
) {
    if is_live(session, cx) {
        return;
    }
    let Some(t) = view_time(session, cx) else {
        return;
    };
    let fraction = (t.0 as f64 - x.0) / (x.1 - x.0);
    if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
        return;
    }
    window.paint_quad(gpui::fill(
        gpui::Bounds {
            origin: gpui::point(
                area.origin.x + area.size.width * fraction as f32,
                area.origin.y,
            ),
            size: gpui::size(gpui::px(1.0), area.size.height),
        },
        metor_gpui::theme(cx).control_active,
    ));
}

pub(crate) fn save_layout(session: &Session, cx: &App) -> metor_proto_wkt::TemporalLayout {
    let c = session.temporal().read(cx).saved();
    metor_proto_wkt::TemporalLayout {
        version: c.version,
        view_time: c.view.to_string(),
        range_start: c.range.start.to_string(),
        range_end: c.range.end.to_string(),
        timezone: c.timezone,
        elapsed_display: c.display == TimeDisplay::Elapsed,
        t0: match c.t0 {
            T0::Fixed(t) => Some(t),
            _ => None,
        },
        t0_anchor: (!matches!(c.t0, T0::Fixed(_))).then(|| c.t0.to_string()),
        source_clock: c.source_clock.map(|id| id.0),
        wall_clock: c.wall_clock,
        scope_prefix: c.scope_prefix,
        rate: c.rate,
        step_micros: c.step_micros,
    }
}

pub(crate) fn restore_layout(
    session: &Session,
    saved: &metor_proto_wkt::TemporalLayout,
    cx: &mut App,
) {
    let parse = || -> Result<TemporalConfig, String> {
        if !(1..=TEMPORAL_VERSION).contains(&saved.version) {
            return Err("Unsupported temporal version".into());
        }
        let context =
            model::ParseContext::new(&saved.timezone, Timestamp::now(), Timestamp::now())?;
        Ok(TemporalConfig {
            version: saved.version,
            view: model::parse_instant(&saved.view_time, &context, false)?,
            range: TimeRangeSpec {
                start: model::parse_instant(&saved.range_start, &context, true)?,
                end: model::parse_instant(&saved.range_end, &context, true)?,
            },
            timezone: saved.timezone.clone(),
            display: if saved.elapsed_display {
                TimeDisplay::Elapsed
            } else {
                TimeDisplay::Timestamp
            },
            t0: match (&saved.t0_anchor, saved.t0) {
                (Some(name), _) => T0::named(name).ok_or("Unknown T0")?,
                (None, Some(t)) => T0::Fixed(t),
                (None, None) => T0::default(),
            },
            source_clock: saved.source_clock.map(ComponentId),
            wall_clock: saved.wall_clock,
            scope_prefix: saved.scope_prefix.clone(),
            rate: saved.rate,
            step_micros: saved.step_micros,
        })
    };
    if let Ok(config) = parse() {
        session.temporal().update(cx, |c, cx| c.restore(config, cx));
    }
}

pub(crate) fn legacy_range(session: &Session, cx: &App) -> String {
    use crate::views::time_series::time_range::{Offset, TimeRangeBehavior};
    let range = config(session, cx).range;
    let old = |expr: TimeExpr| match (expr.anchor, expr.offset) {
        (Anchor::DataStart, n) if n >= 0 => Some(Offset::Earliest(Duration::from_micros(n as u64))),
        (Anchor::DataEnd, n) if n <= 0 => {
            Some(Offset::Latest(Duration::from_micros(n.unsigned_abs())))
        }
        (Anchor::Timestamp(t), n) => t.checked_add(n).map(|t| Offset::Fixed(Timestamp(t))),
        _ => None,
    };
    if let (Some(start), Some(end)) = (old(range.start), old(range.end)) {
        TimeRangeBehavior { start, end }.to_string()
    } else if let Some(r) = snapshot(session, cx).range {
        TimeRangeBehavior {
            start: Offset::Fixed(r.start),
            end: Offset::Fixed(r.end),
        }
        .to_string()
    } else {
        TimeRangeBehavior::FULL.to_string()
    }
}

pub(crate) fn resolve_range(
    override_: &crate::views::time_series::Override<crate::views::time_series::TimeRangeBehavior>,
    extent: Range<Timestamp>,
    session: &Session,
    cx: &App,
) -> Option<Range<Timestamp>> {
    let s = snapshot(session, cx);
    match override_ {
        crate::views::time_series::Override::Auto => s.range,
        crate::views::time_series::Override::Custom(range) => {
            let mut context = s.context;
            context.extent = Some(extent);
            TimeRangeSpec::from(*range).resolve(&context).ok()
        }
    }
}

#[cfg(test)]
mod live_head_tests {
    use super::*;

    #[gpui::test]
    fn hydrating_old_data_preserves_live_and_live_relative_ranges(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(temp.path().join("db")).unwrap());
        let id = ComponentId::new("archived.value");
        db.with_state_mut(|state| {
            state.insert_component(
                id,
                metor_db::ComponentSchema::new(metor_proto::types::PrimType::F64, &[][..]),
                &db.path,
            )
        })
        .unwrap();
        let component = db
            .with_state(|state| state.get_component(id).cloned())
            .unwrap();
        cx.update(|cx| {
            let session = crate::Session::new(db, cx);
            let controller = session.temporal().clone();
            controller.update(cx, |controller, cx| {
                // Model bounds discovered from the archive before any data is resident.
                controller.bounds_busy = true;
                controller.followed = Arc::new(Followed {
                    components: vec![component.clone()],
                    ..Followed::default()
                });
                controller.snapshot.context.extent = Some(Timestamp(10)..Timestamp(100));
                controller.config.range = TimeRangeSpec {
                    start: TimeExpr {
                        anchor: Anchor::Live,
                        offset: -20,
                    },
                    end: TimeExpr::LIVE,
                };
                controller.tick(Instant::now(), cx);
                assert_eq!(controller.snapshot.context.live, Some(Timestamp(100)));
                component
                    .time_series
                    .install_samples(
                        8,
                        [(Timestamp(10), 42f64.to_le_bytes().as_slice())],
                        metor_db::manifest::SpanSource::RemoteFetch,
                    )
                    .unwrap();
                controller.tick(Instant::now(), cx);
                assert_eq!(controller.snapshot.context.live, Some(Timestamp(100)));
                assert_eq!(controller.snapshot.context.view, Some(Timestamp(100)));
                assert_eq!(
                    controller.snapshot.range,
                    Some(Timestamp(80)..Timestamp(100))
                );
            });
        });
    }
}
