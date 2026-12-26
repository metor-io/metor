//! A planning Gantt: rows of dated bars on a day-granular axis, edited by dragging (plan 09 in
//! Circular, D117).
//!
//! [`Plan`] draws what a [`PlanDelegate`] holds: rows in display order, each a bar, a summary
//! bracket, an undated row or a section header, and links between rows. It never changes them.
//! Drags come back as [`PlanEvent`]s, and the owner decides what to write and what the delegate
//! holds next. While a drag is under way the owner can show where rows would go with
//! [`Plan::set_ghosts`]: a ghosted row draws its bar there, dimmed, in place of where it is, and
//! its links follow. Ghosts stay until cleared, so a preview can outlive the gesture.
//!
//! Hit testing is arithmetic: rows are one height and days one width, so the widget keeps its
//! own scroll offsets rather than a scroll container's.

mod geometry;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::Range;
use std::time::Duration;

use gpui::{
    AnyElement, App, BorderStyle, Bounds, Context, CursorStyle, EventEmitter, FocusHandle,
    Focusable, Hsla, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, Pixels, Point, Render, ScrollEvent, SharedString, Window, canvas,
    div, fill, point, prelude::*, px, quad, size,
};
use jiff::civil::Date;
use web_time::Instant;

pub use geometry::{
    BAR_HEIGHT, End, INDENT, LABEL_WIDTH, LinkKind, ROW_HEIGHT, RULER_HEIGHT, Scale, Unit, date_of,
    day,
};

use crate::drag::EdgeScroll;
use crate::row::{ACCENT_FILL, PILL_RADIUS, measure};
use crate::{CONTROL_RADIUS, Glide, Slide, Theme, theme, ui_px, ui_scale};
use geometry::{Anchor, LINK_RADIUS};

/// How far the pointer moves before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;
/// How near a link the pointer must be to hover or right-click it, at UI scale 1.
const LINK_HIT: f32 = 4.0;
/// How far the label column's edge can be grabbed from, either side, at UI scale 1.
const EDGE_GRAB: f32 = 3.0;
/// Wheel travel, in pixels, that steps the scale once while ⌘ or Ctrl is held.
const ZOOM_STEP: f32 = 40.0;
/// How strongly a row under the pointer shows the selection's color.
const ROW_HOVER: f32 = 0.5;

/// One row of a plan, in display order.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanRow<R> {
    pub id: R,
    /// The nesting level, which indents the label.
    pub depth: u8,
    pub span: Span,
    /// The bar's fill, such as a status color.
    pub color: Hsla,
    /// Drawn at reduced opacity, such as a closed issue.
    pub faint: bool,
    /// Shown but not dragged, such as a row missing one of its dates.
    pub fixed: bool,
}

/// What a row shows on the plot.
#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    /// A bar over inclusive days.
    Bar { start: Date, end: Date },
    /// A bracket over inclusive days, such as a parent's extent. Not dragged.
    Summary { start: Date, end: Date },
    /// No dates: a bar can be drawn across the row.
    Undated,
    /// A header row naming what follows, such as "Unscheduled".
    Section(SharedString),
}

impl Span {
    /// The first and last day numbers, for spans that have them.
    fn days(&self) -> Option<(i32, i32)> {
        match self {
            Self::Bar { start, end } | Self::Summary { start, end } => {
                Some((day(*start), day(*end)))
            }
            Self::Undated | Self::Section(_) => None,
        }
    }
}

/// A link from a predecessor row to a successor row.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanLink<R> {
    /// The owner's id for the link, which right-clicks report.
    pub id: u64,
    pub from: R,
    pub to: R,
    pub kind: LinkKind,
    pub lag_days: i32,
    pub state: LinkState,
}

/// How a link is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Met,
    /// The successor's dates break the link: drawn in the error color.
    Violated,
    /// The link leads somewhere the plan doesn't schedule: drawn dashed.
    Stub,
}

/// Where the owner's preview puts a row: drawn as a dashed outline over the row.
#[derive(Clone, Debug, PartialEq)]
pub struct Ghost<R> {
    pub row: R,
    pub start: Date,
    pub end: Date,
}

/// Where dragged rows land.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowTarget<R> {
    Before(R),
    After(R),
    /// As the row's last child.
    Into(R),
}

/// What a right-click was on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuTarget<R> {
    Row(R),
    Link(u64),
}

/// What a [`Plan`] tells its owner.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanEvent<R> {
    /// A move, resize or drawn bar reached new days, and when it starts.
    Moving {
        row: R,
        start: Date,
        end: Date,
    },
    /// A moved or resized bar was released on new days, or nudged.
    Moved {
        row: R,
        start: Date,
        end: Date,
    },
    /// A bar was drawn across an undated row.
    Drawn {
        row: R,
        start: Date,
        end: Date,
    },
    /// A bar or link gesture ended without a change, or Escape ended it.
    Canceled,
    /// A link drag moved onto a bar's end, or off one.
    Linking {
        from: R,
        from_end: End,
        to: Option<(R, End)>,
    },
    /// A link drag was released on a bar's end.
    Linked {
        from: R,
        from_end: End,
        to: R,
        to_end: End,
    },
    /// Labels were dropped among other rows, and the delegate allowed it.
    Reordered {
        rows: Vec<R>,
        target: RowTarget<R>,
    },
    Click {
        row: R,
        modifiers: Modifiers,
    },
    DoubleClick {
        row: R,
    },
    ContextMenu {
        target: MenuTarget<R>,
        position: Point<Pixels>,
    },
}

/// What a [`Plan`] draws, and the owner's answers to what it asks.
pub trait PlanDelegate: 'static + Sized {
    /// A row's identity, such as an issue id.
    type Row: Clone + Eq + Hash + 'static;

    /// The rows in display order, collapsed ones left out.
    fn rows(&self) -> &[PlanRow<Self::Row>];

    /// The links between rows. Links to rows not shown aren't drawn.
    fn links(&self) -> &[PlanLink<Self::Row>] {
        &[]
    }

    /// Draws a row's label, which the plan indents by its depth. Section rows aren't asked.
    fn render_label(
        &mut self,
        row: &PlanRow<Self::Row>,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Plan<Self>>,
    ) -> AnyElement;

    /// The rows a label drag that starts on `row` carries, such as the marked rows when `row`
    /// is one of them.
    fn drag_rows(&self, row: &Self::Row) -> Vec<Self::Row> {
        vec![row.clone()]
    }

    /// Whether `rows` may be dropped at `target`. A refused target shows nothing and drops
    /// nothing.
    fn can_reorder(&self, _rows: &[Self::Row], _target: &RowTarget<Self::Row>) -> bool {
        true
    }

    /// Called at the start of each render, before anything else is read.
    fn before_render(&mut self, _cx: &mut Context<Plan<Self>>) {}
}

/// What a press landed on.
#[derive(Clone, Debug, PartialEq)]
enum Press<R> {
    Bar(R, Part),
    Handle(R, End),
    Undated(R),
    Label(R),
    LabelEdge,
    /// The plot or ruler, on a row or not.
    Plot(Option<R>),
}

/// Which part of a bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Body,
    Start,
    Finish,
}

/// How a bar gesture changes its days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarMode {
    /// By the days the pointer moved from `grab`.
    Move {
        grab: i32,
    },
    Start,
    Finish,
    /// From the day pressed to the day under the pointer.
    Draw {
        anchor: i32,
    },
}

/// A drag under way, or a press that may become one.
#[derive(Clone, Debug)]
enum Gesture<R> {
    Pending {
        press: Press<R>,
        at: Point<Pixels>,
        clicks: usize,
        modifiers: Modifiers,
    },
    Bar {
        row: R,
        mode: BarMode,
        from: Option<(i32, i32)>,
        days: (i32, i32),
    },
    Link {
        from: R,
        end: End,
        to: Option<(R, End)>,
    },
    /// Rows lifted by their labels: the others part to open a gap where they would land, as a
    /// board's cards make room.
    Reorder {
        rows: Vec<R>,
        target: Option<(RowTarget<R>, bool)>,
        /// The gap's place among the rows not dragged.
        slot: usize,
        /// The slot the rows were lifted from, where a drop changes nothing.
        home: usize,
        /// The row a drop into would nest them under, by index.
        into: Option<usize>,
        /// How far below the first dragged row's top the press was, in pixels.
        grab: f32,
        /// Whether the rows have lifted: once the delegate takes a place for them.
        lifted: bool,
    },
    Label {
        width: f32,
        at: Pixels,
    },
    Pan {
        last: Point<Pixels>,
    },
}

/// The part of the plan in view.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    /// The day number at the plot's left edge, fractional.
    left: f32,
    /// How far the rows are scrolled down, in pixels.
    top: f32,
    /// A day's width at UI scale 1.
    day_width: f32,
}

/// The view easing to where a jump took it.
#[derive(Clone, Copy, Debug)]
struct Travel {
    from: View,
    to: View,
    started: Instant,
}

impl Travel {
    /// The view at `t` of the way, from 0 to 1. The day width changes by ratio, and the left
    /// edge with it, so the day the zoom holds in place stays put throughout.
    fn at(&self, t: f32) -> View {
        let (a, b) = (self.from, self.to);
        let day_width = a.day_width * (b.day_width / a.day_width).powf(t);
        let across = if a.day_width == b.day_width {
            t
        } else {
            (day_width.recip() - a.day_width.recip()) / (b.day_width.recip() - a.day_width.recip())
        };
        View {
            left: a.left + (b.left - a.left) * across,
            top: a.top + (b.top - a.top) * t,
            day_width,
        }
    }
}

/// What the pointer is over, when nothing is dragged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Hover {
    /// The row lit under the pointer, over its label or the plot.
    lit: Option<usize>,
    /// The row under the pointer in the plot.
    row: Option<usize>,
    handle: Option<End>,
    part: Option<Part>,
    /// The day under the pointer on an undated row.
    undated: Option<i32>,
    link: Option<u64>,
}

/// Where a reorder aims: the gap's slot, the row a drop into would nest under, and what a
/// drop would report.
struct Aim<R> {
    slot: usize,
    into: Option<usize>,
    target: Option<RowTarget<R>>,
}

/// A planning Gantt over a [`PlanDelegate`].
pub struct Plan<D: PlanDelegate> {
    delegate: D,
    scale: Scale,
    today: Date,
    /// The day number at the plot's left edge, fractional.
    left: f32,
    /// How far the rows are scrolled down, in pixels.
    top: f32,
    /// A day's width at UI scale 1: the scale's, or on its way there.
    day_width: f32,
    travel: Option<Travel>,
    /// The label column's width at UI scale 1.
    label_width: f32,
    selected: Option<D::Row>,
    ghosts: Vec<Ghost<D::Row>>,
    note: Option<SharedString>,
    gesture: Option<Gesture<D::Row>>,
    hover: Hover,
    pointer: Point<Pixels>,
    /// The plot's bounds at the last paint, in window coordinates.
    plot: Option<Bounds<Pixels>>,
    /// The window's size, which the plot's is taken from until it has been painted.
    window: gpui::Size<Pixels>,
    /// [`ui_scale`] at the last render.
    ui: f32,
    /// Whether the first layout has placed the view around today.
    placed: bool,
    zoom: f32,
    /// When the edge scroll last stepped.
    edge: Option<Instant>,
    /// Rows sliding to new places after a fold, set by the owner with [`Plan::slide_from`].
    slide: Slide<D::Row>,
    /// Bars easing to new days as their dates change.
    glide: Glide<D::Row>,
    /// Rows parting around lifted ones, and the lifted ones following the pointer, in rows.
    lift: Glide<D::Row>,
    focus: FocusHandle,
}

impl<D: PlanDelegate> EventEmitter<PlanEvent<D::Row>> for Plan<D> {}

impl<D: PlanDelegate> Focusable for Plan<D> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<D: PlanDelegate> Plan<D> {
    /// A plan over `delegate`, at the Month scale, placed around today.
    pub fn new(delegate: D, cx: &mut Context<Self>) -> Self {
        let today = jiff::Zoned::now().date();
        Self {
            delegate,
            scale: Scale::default(),
            today,
            left: day(today) as f32,
            top: 0.0,
            day_width: Scale::default().day_width(),
            travel: None,
            label_width: LABEL_WIDTH,
            selected: None,
            ghosts: Vec::new(),
            note: None,
            gesture: None,
            hover: Hover::default(),
            pointer: Point::default(),
            plot: None,
            window: size(px(1080.0), px(640.0)),
            ui: 1.0,
            placed: false,
            zoom: 0.0,
            edge: None,
            slide: Slide::default(),
            glide: Glide::default(),
            lift: Glide::default(),
            focus: cx.focus_handle(),
        }
    }

    pub fn delegate(&self) -> &D {
        &self.delegate
    }

    /// The delegate, to change what it holds. Call `cx.notify()` after.
    pub fn delegate_mut(&mut self) -> &mut D {
        &mut self.delegate
    }

    /// Whether rows are still sliding or bars gliding to their places.
    pub fn in_motion(&self) -> bool {
        self.slide.running() || self.glide.running()
    }

    /// Slides the rows from their order in `before`, their ids before the delegate changed, to
    /// where they are now, as a fold or unfold opens or closes rows. Call it after changing the
    /// delegate.
    pub fn slide_from(&mut self, before: &[D::Row]) {
        let after: Vec<D::Row> = self.delegate.rows().iter().map(|r| r.id.clone()).collect();
        self.slide.start(before, &after);
    }

    pub fn scale(&self) -> Scale {
        self.scale
    }

    /// Changes the scale, keeping the day at the plot's middle in place.
    pub fn set_scale(&mut self, scale: Scale, cx: &mut Context<Self>) {
        let middle = self.plot_width() / 2.0;
        self.travel(cx, |plan| plan.rescale(scale, middle));
    }

    /// The label column's width, at UI scale 1. The user drags it, and the plan notifies as
    /// they do, so an owner that keeps it reads it once [`dragging`](Self::dragging) is over.
    pub fn label_width(&self) -> f32 {
        self.label_width
    }

    /// Sets the label column's width at UI scale 1, held to what a drag could reach.
    pub fn set_label_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.label_width = width.clamp(geometry::LABEL_MIN, geometry::LABEL_MAX);
        cx.notify();
    }

    fn view(&self) -> View {
        View {
            left: self.left,
            top: self.top,
            day_width: self.day_width,
        }
    }

    fn set_view(&mut self, view: View) {
        self.left = view.left;
        self.top = view.top;
        self.day_width = view.day_width;
    }

    /// Puts the view where it is headed at once, before something else moves it.
    fn arrive(&mut self) {
        if let Some(travel) = self.travel.take() {
            self.set_view(travel.to);
        }
    }

    /// Eases the view to where `jump` moves it, or goes there at once before the plan has been
    /// painted and under reduced motion.
    fn travel(&mut self, cx: &mut Context<Self>, jump: impl FnOnce(&mut Self)) {
        let from = self.view();
        self.arrive();
        jump(self);
        if self.placed && self.plot.is_some() {
            self.clamp();
        }
        let to = self.view();
        if from != to && self.placed && self.plot.is_some() && crate::motion::enabled(cx) {
            self.travel = Some(Travel {
                from,
                to,
                started: Instant::now(),
            });
            self.set_view(from);
        }
        cx.notify();
    }

    /// Moves a view that is travelling to its place for this frame.
    fn step_travel(&mut self, window: &Window) {
        let Some(travel) = self.travel else {
            return;
        };
        let t = travel.started.elapsed().as_secs_f32() / crate::motion::SECTION_SLIDE.as_secs_f32();
        if t >= 1.0 {
            self.arrive();
        } else {
            self.set_view(travel.at(crate::motion::ease_out(t)));
            window.request_animation_frame();
        }
    }

    /// Changes the scale, keeping the day at plot x `anchor` in place.
    fn rescale(&mut self, scale: Scale, anchor: f32) {
        let at = self.left + anchor / self.day_width();
        self.scale = scale;
        self.day_width = scale.day_width();
        self.left = at - anchor / self.day_width();
    }

    /// Sets the date the today line marks.
    pub fn set_today(&mut self, today: Date, cx: &mut Context<Self>) {
        self.today = today;
        cx.notify();
    }

    /// Shows `ghosts` until [`clear_ghosts`](Self::clear_ghosts), with `note` in the plot's
    /// corner, such as a count of rows that move but aren't shown.
    pub fn set_ghosts(
        &mut self,
        ghosts: Vec<Ghost<D::Row>>,
        note: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.ghosts = ghosts;
        self.note = note;
        cx.notify();
    }

    pub fn clear_ghosts(&mut self, cx: &mut Context<Self>) {
        self.set_ghosts(Vec::new(), None, cx);
    }

    pub fn ghosts(&self) -> &[Ghost<D::Row>] {
        &self.ghosts
    }

    pub fn select(&mut self, row: Option<D::Row>, cx: &mut Context<Self>) {
        self.selected = row;
        cx.notify();
    }

    pub fn selected(&self) -> Option<&D::Row> {
        self.selected.as_ref()
    }

    /// Whether a drag is under way, past the threshold.
    pub fn dragging(&self) -> bool {
        self.gesture
            .as_ref()
            .is_some_and(|g| !matches!(g, Gesture::Pending { .. }))
    }

    /// Scrolls `row`, and its bar if it has one, into view.
    pub fn reveal(&mut self, row: &D::Row, cx: &mut Context<Self>) {
        let rows = self.delegate.rows();
        let Some(ix) = rows.iter().position(|r| r.id == *row) else {
            return;
        };
        let days = rows[ix].span.days();
        self.travel(cx, |plan| {
            let h = plan.row_height();
            let (y0, y1) = (ix as f32 * h, (ix + 1) as f32 * h);
            let view = plan.plot_height();
            if y0 < plan.top {
                plan.top = y0;
            } else if y1 > plan.top + view {
                plan.top = y1 - view;
            }
            if let Some((start, end)) = days {
                let view_days = plan.plot_width() / plan.day_width();
                let (start, end) = (start as f32, end as f32 + 1.0);
                if start < plan.left || end > plan.left + view_days {
                    plan.left = start - view_days / 4.0;
                }
            }
        });
    }

    /// Scrolls so `date` sits a quarter of the way across the plot.
    pub fn scroll_to(&mut self, date: Date, cx: &mut Context<Self>) {
        self.travel(cx, |plan| {
            plan.left = day(date) as f32 - plan.plot_width() / plan.day_width() / 4.0;
        });
    }

    /// Scrolls to today.
    pub fn show_today(&mut self, cx: &mut Context<Self>) {
        self.scroll_to(self.today, cx);
    }

    /// Moves `row`'s bar by `start` and `end` days, as a drag would: `Moving`, then `Moved`.
    /// The end never passes the start.
    pub fn nudge(&mut self, row: &D::Row, start: i32, end: i32, cx: &mut Context<Self>) {
        let Some(found) = self.delegate.rows().iter().find(|r| r.id == *row) else {
            return;
        };
        let (Span::Bar { .. }, Some((s, e)), false) = (&found.span, found.span.days(), found.fixed)
        else {
            return;
        };
        let (s, e) = (s + start, (e + end).max(s + start));
        let (start, end) = (date_of(s), date_of(e));
        cx.emit(PlanEvent::Moving {
            row: row.clone(),
            start,
            end,
        });
        cx.emit(PlanEvent::Moved {
            row: row.clone(),
            start,
            end,
        });
    }

    /// Ends a gesture under way, as Escape does.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        let Some(gesture) = self.gesture.take() else {
            return;
        };
        if matches!(gesture, Gesture::Bar { .. } | Gesture::Link { .. }) {
            cx.emit(PlanEvent::Canceled);
        }
        self.edge = None;
        cx.notify();
    }

    fn row_height(&self) -> f32 {
        ROW_HEIGHT * self.ui
    }

    fn day_width(&self) -> f32 {
        self.day_width * self.ui
    }

    fn plot_width(&self) -> f32 {
        self.plot.map_or_else(
            || (f32::from(self.window.width) - self.label_width * self.ui).max(0.0),
            |b| f32::from(b.size.width),
        )
    }

    fn plot_height(&self) -> f32 {
        self.plot.map_or_else(
            || (f32::from(self.window.height) - RULER_HEIGHT * self.ui).max(0.0),
            |b| f32::from(b.size.height),
        )
    }

    /// The plot x of the left edge of day `d`.
    fn x_of(&self, d: i32) -> f32 {
        (d as f32 - self.left) * self.day_width()
    }

    /// The plot x of the left edge of the fractional day `d`.
    fn x_at(&self, d: f32) -> f32 {
        (d - self.left) * self.day_width()
    }

    /// The plot x of `row`'s bar ends as drawn: at its days, or easing there after they
    /// changed.
    fn edges(&self, row: &PlanRow<D::Row>) -> Option<(f32, f32)> {
        let (s, e) = self.days_of(row)?;
        let (s, e) = self.glide.value(&row.id, (s as f32, e as f32));
        Some((self.x_at(s), self.x_at(e + 1.0)))
    }

    /// The fractional day at plot x `x`.
    fn day_at(&self, x: f32) -> f32 {
        self.left + x / self.day_width()
    }

    /// `pointer` relative to the plot's origin.
    fn local(&self, pointer: Point<Pixels>) -> (f32, f32) {
        let origin = self.plot.map_or(Point::default(), |b| b.origin);
        (
            f32::from(pointer.x - origin.x),
            f32::from(pointer.y - origin.y),
        )
    }

    /// A row's days as drawn: the gesture's while it drags that row, else its span's.
    fn days_of(&self, row: &PlanRow<D::Row>) -> Option<(i32, i32)> {
        match &self.gesture {
            Some(Gesture::Bar { row: r, days, .. }) if *r == row.id => Some(*days),
            _ => self.ghost_of(&row.id).or_else(|| row.span.days()),
        }
    }

    /// Where a ghost puts `row`, if one does.
    fn ghost_of(&self, row: &D::Row) -> Option<(i32, i32)> {
        self.ghosts
            .iter()
            .find(|g| g.row == *row)
            .map(|g| (day(g.start), day(g.end)))
    }

    /// Whether `row` is shown where it would go rather than where it is: dragged, or ghosted.
    fn proposed(&self, row: &D::Row) -> bool {
        matches!(&self.gesture, Some(Gesture::Bar { row: r, .. }) if r == row)
            || self.ghost_of(row).is_some()
    }

    /// Keeps the view inside the plan's extent and its rows.
    fn clamp(&mut self) {
        let rows = self.delegate.rows();
        let extent = geometry::extent(rows.iter().filter_map(|r| r.span.days()), day(self.today));
        let view_days = self.plot_width() / self.day_width();
        let max_left = (extent.end as f32 - view_days).max(extent.start as f32);
        self.left = self.left.clamp(extent.start as f32, max_left);
        let max_top = (rows.len() as f32 * self.row_height() - self.plot_height()).max(0.0);
        self.top = self.top.clamp(0.0, max_top);
    }

    /// What a press at `pointer` lands on.
    fn press_at(&self, pointer: Point<Pixels>) -> Press<D::Row> {
        let (x, y) = self.local(pointer);
        if x.abs() <= EDGE_GRAB * self.ui && y >= 0.0 {
            return Press::LabelEdge;
        }
        if y < 0.0 {
            return Press::Plot(None);
        }
        let rows = self.delegate.rows();
        let h = self.row_height();
        let Some(ix) = geometry::row_at(y + self.top, h, rows.len()) else {
            return Press::Plot(None);
        };
        let row = &rows[ix];
        if x < 0.0 {
            return match row.span {
                Span::Section(_) => Press::Plot(None),
                _ => Press::Label(row.id.clone()),
            };
        }
        let id = row.id.clone();
        match (&row.span, row.fixed) {
            (Span::Bar { .. }, false) => {
                let (s, e) = row.span.days().unwrap_or_default();
                let centre = ix as f32 * h - self.top + h / 2.0;
                match self.bar_part(x, y, s, e, centre) {
                    Some(Ok(part)) => Press::Bar(id, part),
                    Some(Err(end)) => Press::Handle(id, end),
                    None => Press::Plot(Some(id)),
                }
            }
            (Span::Undated, false) => Press::Undated(id),
            (Span::Section(_), _) => Press::Plot(None),
            _ => Press::Plot(Some(id)),
        }
    }

    /// Which part of the bar over days `s..=e`, centred at plot y `centre`, plot point `(x, y)`
    /// is on: `Ok` for the bar, `Err` for a link handle past an end.
    fn bar_part(&self, x: f32, y: f32, s: i32, e: i32, centre: f32) -> Option<Result<Part, End>> {
        let (x0, x1) = (self.x_of(s), self.x_of(e + 1));
        let half = BAR_HEIGHT * self.ui / 2.0;
        if (y - centre).abs() > half {
            return None;
        }
        let gap = geometry::HANDLE_GAP * self.ui;
        let handle = geometry::HANDLE * self.ui;
        if x < x0 && x >= x0 - gap - handle {
            return Some(Err(End::Start));
        }
        if x > x1 && x <= x1 + gap + handle {
            return Some(Err(End::Finish));
        }
        if x < x0 || x > x1 {
            return None;
        }
        let zone = (geometry::RESIZE_ZONE * self.ui).min((x1 - x0) / 3.0);
        Some(Ok(if x - x0 <= zone {
            Part::Start
        } else if x1 - x <= zone {
            Part::Finish
        } else {
            Part::Body
        }))
    }

    /// The visible links' routes in plot coordinates, with their ids and states.
    fn routes(&self) -> Vec<(u64, Vec<(f32, f32)>, LinkState)> {
        let rows = self.delegate.rows();
        let h = self.row_height();
        let visible = self.widen(geometry::visible_rows(
            self.top,
            self.plot_height(),
            h,
            rows.len(),
        ));
        let index: HashMap<&D::Row, usize> =
            rows.iter().enumerate().map(|(ix, r)| (&r.id, ix)).collect();
        let anchor = |ix: usize| -> Option<Anchor> {
            let (left, right) = self.edges(&rows[ix])?;
            Some(Anchor {
                left,
                right,
                y: self.row_top(ix, rows) + h / 2.0,
            })
        };
        self.delegate
            .links()
            .iter()
            .filter_map(|link| {
                let (a, b) = (*index.get(&link.from)?, *index.get(&link.to)?);
                if a.max(b) < visible.start || a.min(b) >= visible.end {
                    return None;
                }
                let points = geometry::route(
                    link.kind,
                    anchor(a)?,
                    anchor(b)?,
                    h,
                    geometry::BAR_HEIGHT * self.ui,
                    geometry::LINK_STUB * self.ui,
                );
                Some((link.id, points, link.state))
            })
            .collect()
    }

    /// The link nearest plot point `(x, y)`, within reach.
    fn link_at(&self, x: f32, y: f32) -> Option<u64> {
        let reach = LINK_HIT * self.ui;
        self.routes()
            .into_iter()
            .filter_map(|(id, points, _)| {
                let d = points
                    .windows(2)
                    .map(|w| geometry::distance((x, y), w[0], w[1]))
                    .fold(f32::MAX, f32::min);
                (d <= reach).then_some((id, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    /// The bar end under plot point `(x, y)` a link could join, other than on row `from`.
    fn link_target(&self, x: f32, y: f32, from: &D::Row) -> Option<(D::Row, End)> {
        let rows = self.delegate.rows();
        let ix = geometry::row_at(y + self.top, self.row_height(), rows.len())?;
        let row = &rows[ix];
        if row.id == *from || !matches!(row.span, Span::Bar { .. }) {
            return None;
        }
        let (s, e) = self.days_of(row)?;
        let (x0, x1) = (self.x_of(s), self.x_of(e + 1));
        let end = if (x - x0).abs() <= (x - x1).abs() {
            End::Start
        } else {
            End::Finish
        };
        Some((row.id.clone(), end))
    }

    fn on_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.arrive();
        self.gesture = Some(Gesture::Pending {
            press: self.press_at(event.position),
            at: event.position,
            clicks: event.click_count,
            modifiers: event.modifiers,
        });
        self.pointer = event.position;
        cx.notify();
    }

    fn on_right_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let (x, y) = self.local(event.position);
        let target = if x >= 0.0
            && let Some(link) = self.link_at(x, y)
        {
            Some(MenuTarget::Link(link))
        } else {
            let rows = self.delegate.rows();
            geometry::row_at(y + self.top, self.row_height(), rows.len())
                .filter(|ix| !matches!(rows[*ix].span, Span::Section(_)))
                .map(|ix| MenuTarget::Row(rows[ix].id.clone()))
        };
        let Some(target) = target else {
            return;
        };
        if let MenuTarget::Row(row) = &target {
            self.selected = Some(row.clone());
        }
        cx.emit(PlanEvent::ContextMenu {
            target,
            position: event.position,
        });
        cx.notify();
    }

    /// Hover tracking, while nothing is pressed.
    fn on_hover(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.gesture.is_some() {
            return;
        }
        self.pointer = event.position;
        let (x, y) = self.local(event.position);
        let rows = self.delegate.rows();
        let h = self.row_height();
        let mut hover = Hover::default();
        if x >= 0.0 && y >= 0.0 {
            hover.row = geometry::row_at(y + self.top, h, rows.len());
            if let Some(ix) = hover.row {
                let row = &rows[ix];
                let centre = ix as f32 * h - self.top + h / 2.0;
                match (&row.span, row.span.days()) {
                    (Span::Bar { .. }, Some((s, e))) if !row.fixed => {
                        match self.bar_part(x, y, s, e, centre) {
                            Some(Ok(part)) => hover.part = Some(part),
                            Some(Err(end)) => hover.handle = Some(end),
                            None => {}
                        }
                    }
                    (Span::Undated, _) if !row.fixed => {
                        hover.undated = Some(self.day_at(x).floor() as i32);
                    }
                    _ => {}
                }
            }
            if hover.part.is_none() && hover.handle.is_none() {
                hover.link = self.link_at(x, y);
            }
        }
        if y >= 0.0 {
            hover.lit = geometry::row_at(y + self.top, h, rows.len())
                .filter(|&ix| !matches!(rows[ix].span, Span::Section(_)));
        }
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if !event.modifiers.secondary(cx) {
            self.arrive();
        }
        if event.modifiers.secondary(cx) {
            self.zoom += dy;
            if self.zoom.abs() >= ZOOM_STEP {
                let (x, _) = self.local(event.position);
                let scale = self.scale.step(self.zoom < 0.0);
                self.travel(cx, |plan| plan.rescale(scale, x.max(0.0)));
                self.zoom = 0.0;
            }
            return;
        } else if event.modifiers.shift || dx.abs() > dy.abs() {
            let dx = if dx.abs() > dy.abs() { dx } else { dy };
            self.left -= dx / self.day_width();
        } else {
            self.top -= dy;
        }
        self.clamp();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && self.gesture.is_some() {
            self.cancel(cx);
            cx.stop_propagation();
        }
    }

    /// Follows the pointer during a press or drag.
    fn drag_to(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        self.pointer = pointer;
        if let Some(Gesture::Pending { press, at, .. }) = &self.gesture {
            let moved = pointer - *at;
            let distance = f32::from(moved.x).hypot(f32::from(moved.y));
            if distance < DRAG_THRESHOLD {
                return;
            }
            let (ax, _) = self.local(*at);
            let press_day = self.day_at(ax).floor() as i32;
            let rows = self.delegate.rows();
            let days = |id: &D::Row| {
                rows.iter()
                    .find(|r| r.id == *id)
                    .and_then(|r| r.span.days())
            };
            self.gesture = Some(match press.clone() {
                Press::Bar(row, part) => {
                    let from = days(&row);
                    let mode = match part {
                        Part::Body => BarMode::Move { grab: press_day },
                        Part::Start => BarMode::Start,
                        Part::Finish => BarMode::Finish,
                    };
                    Gesture::Bar {
                        days: from.unwrap_or((press_day, press_day)),
                        row,
                        mode,
                        from,
                    }
                }
                Press::Undated(row) => Gesture::Bar {
                    row,
                    mode: BarMode::Draw { anchor: press_day },
                    from: None,
                    days: (press_day, press_day),
                },
                Press::Handle(row, end) => Gesture::Link {
                    from: row,
                    end,
                    to: None,
                },
                Press::Label(row) => {
                    let dragged = self.delegate.drag_rows(&row);
                    let first = rows
                        .iter()
                        .position(|r| dragged.contains(&r.id))
                        .unwrap_or(0);
                    let home = self
                        .others(&dragged)
                        .iter()
                        .take_while(|&&i| i < first)
                        .count();
                    let (_, ay) = self.local(*at);
                    Gesture::Reorder {
                        rows: dragged,
                        target: None,
                        slot: home,
                        home,
                        into: None,
                        grab: ay + self.top - first as f32 * self.row_height(),
                        lifted: false,
                    }
                }
                Press::LabelEdge => Gesture::Label {
                    width: self.label_width,
                    at: at.x,
                },
                Press::Plot(_) => Gesture::Pan { last: *at },
            });
            if let Some(Gesture::Bar { row, days, .. }) = &self.gesture {
                cx.emit(PlanEvent::Moving {
                    row: row.clone(),
                    start: date_of(days.0),
                    end: date_of(days.1),
                });
            }
        }
        let (x, y) = self.local(pointer);
        let pointer_day = self.day_at(x);
        let link_target = match &self.gesture {
            Some(Gesture::Link { from, .. }) => self.link_target(x, y, from),
            _ => None,
        };
        let aim = match &self.gesture {
            Some(Gesture::Reorder { rows, slot, .. }) => Some(self.aim(rows, *slot, y + self.top)),
            _ => None,
        };
        let ui = self.ui;
        let day_width = self.day_width();
        let mut emit = None;
        match &mut self.gesture {
            Some(Gesture::Bar {
                row,
                mode,
                from,
                days,
            }) => {
                let under = pointer_day.floor() as i32;
                let edge = pointer_day.round() as i32;
                let next = match (*mode, *from) {
                    (BarMode::Move { grab }, Some((s, e))) => (s + under - grab, e + under - grab),
                    (BarMode::Start, Some((_, e))) => (edge.min(e), e),
                    (BarMode::Finish, Some((s, _))) => (s, (edge - 1).max(s)),
                    (BarMode::Draw { anchor }, _) => (anchor.min(under), anchor.max(under)),
                    _ => *days,
                };
                if next != *days {
                    *days = next;
                    emit = Some(PlanEvent::Moving {
                        row: row.clone(),
                        start: date_of(next.0),
                        end: date_of(next.1),
                    });
                }
            }
            Some(Gesture::Link { from, end, to }) => {
                if link_target != *to {
                    *to = link_target.clone();
                    emit = Some(PlanEvent::Linking {
                        from: from.clone(),
                        from_end: *end,
                        to: link_target,
                    });
                }
            }
            Some(Gesture::Reorder {
                target,
                slot,
                into,
                lifted,
                ..
            }) => {
                if let Some(aim) = aim {
                    *slot = aim.slot;
                    *into = aim.into;
                    *lifted |= aim.target.is_some();
                    *target = aim.target.map(|t| (t, true));
                }
            }
            Some(Gesture::Label { width, at }) => {
                let dx = f32::from(pointer.x - *at) / ui;
                self.label_width = (*width + dx).clamp(geometry::LABEL_MIN, geometry::LABEL_MAX);
            }
            Some(Gesture::Pan { last }) => {
                let d = pointer - *last;
                *last = pointer;
                self.left -= f32::from(d.x) / day_width;
                self.top -= f32::from(d.y);
                self.clamp();
            }
            Some(Gesture::Pending { .. }) | None => {}
        }
        if let Some(event) = emit {
            cx.emit(event);
        }
        cx.notify();
    }

    /// Ends the press or drag at `pointer`.
    fn release(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_to(pointer, cx);
        let Some(gesture) = self.gesture.take() else {
            return;
        };
        self.edge = None;
        match gesture {
            Gesture::Pending {
                press,
                clicks,
                modifiers,
                ..
            } => {
                let row = match press {
                    Press::Bar(row, _)
                    | Press::Handle(row, _)
                    | Press::Undated(row)
                    | Press::Label(row)
                    | Press::Plot(Some(row)) => row,
                    Press::LabelEdge | Press::Plot(None) => return cx.notify(),
                };
                self.selected = Some(row.clone());
                cx.emit(PlanEvent::Click {
                    row: row.clone(),
                    modifiers,
                });
                if clicks == 2 {
                    cx.emit(PlanEvent::DoubleClick { row });
                }
            }
            Gesture::Bar {
                row,
                mode,
                from,
                days,
            } => {
                let (start, end) = (date_of(days.0), date_of(days.1));
                cx.emit(match (mode, from) {
                    (BarMode::Draw { .. }, _) => PlanEvent::Drawn { row, start, end },
                    (_, Some(from)) if from != days => PlanEvent::Moved { row, start, end },
                    _ => PlanEvent::Canceled,
                });
            }
            Gesture::Link { from, end, to } => cx.emit(match to {
                Some((to, to_end)) => PlanEvent::Linked {
                    from,
                    from_end: end,
                    to,
                    to_end,
                },
                None => PlanEvent::Canceled,
            }),
            // Dropped where they were lifted from, the rows stay put.
            Gesture::Reorder {
                rows,
                target: Some((target, true)),
                slot,
                home,
                into,
                ..
            } if into.is_some() || slot != home => cx.emit(PlanEvent::Reordered { rows, target }),
            Gesture::Reorder { .. } | Gesture::Label { .. } | Gesture::Pan { .. } => {}
        }
        cx.notify();
    }

    /// Scrolls toward the edge the pointer is near during a drag, a step per frame.
    fn edge_scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (horizontal, vertical) = match &self.gesture {
            Some(Gesture::Bar { .. }) => (true, false),
            Some(Gesture::Link { .. }) => (true, true),
            Some(Gesture::Reorder { .. }) => (false, true),
            _ => (false, false),
        };
        let Some(plot) = self.plot.filter(|_| horizontal || vertical) else {
            self.edge = None;
            return;
        };
        let speed = |on: bool, p: Pixels, a: Pixels, b: Pixels| {
            if on {
                EdgeScroll::speed(f32::from(p), f32::from(a), f32::from(b))
            } else {
                0.0
            }
        };
        let vx = speed(horizontal, self.pointer.x, plot.left(), plot.right());
        let vy = speed(vertical, self.pointer.y, plot.top(), plot.bottom());
        if vx == 0.0 && vy == 0.0 {
            self.edge = None;
            return;
        }
        let now = Instant::now();
        let dt = self.edge.map_or(0.0, |last| {
            now.duration_since(last)
                .min(Duration::from_millis(50))
                .as_secs_f32()
        });
        self.edge = Some(now);
        self.left += vx * dt / self.day_width();
        self.top += vy * dt;
        self.clamp();
        let pointer = self.pointer;
        self.drag_to(pointer, cx);
        window.request_animation_frame();
    }

    /// The top of row `ix` of `rows` in plot coordinates, where it is sliding to.
    fn row_top(&self, ix: usize, rows: &[PlanRow<D::Row>]) -> f32 {
        let offset = rows.get(ix).map_or(0.0, |r| {
            self.slide.offset(&r.id) + self.lift.current(&r.id).map_or(0.0, |d| d.0)
        });
        (ix as f32 + offset) * self.row_height() - self.top
    }

    /// `visible` widened by the rows sliding in from outside it, or parting for lifted ones.
    fn widen(&self, visible: Range<usize>) -> Range<usize> {
        let lifted = match &self.gesture {
            Some(Gesture::Reorder { rows, .. }) => rows.len(),
            _ => 0,
        };
        let reach = self.slide.reach() + lifted;
        let len = self.delegate.rows().len();
        visible.start.saturating_sub(reach)..(visible.end + reach).min(len)
    }

    /// The indices of the rows not among `dragged`, in order.
    fn others(&self, dragged: &[D::Row]) -> Vec<usize> {
        let dragged: HashSet<&D::Row> = dragged.iter().collect();
        let rows = self.delegate.rows();
        (0..rows.len())
            .filter(|&ix| !dragged.contains(&rows[ix].id))
            .collect()
    }

    /// Where a reorder of `dragged`, its gap at `slot`, aims with the pointer at content y `y`.
    ///
    /// The pointer is read against the rows as they are drawn, parted around the gap, so the gap
    /// holds still under it. The top or bottom quarter of a row moves the gap before or after
    /// it; its middle aims a drop into it, the gap staying put. A place the delegate refuses
    /// leaves the gap where it was.
    fn aim(&self, dragged: &[D::Row], slot: usize, y: f32) -> Aim<D::Row> {
        let rows = self.delegate.rows();
        let others = self.others(dragged);
        let m = others.len();
        let h = self.row_height();
        let n = dragged.len() as f32;
        let allowed = |t: &RowTarget<D::Row>| self.delegate.can_reorder(dragged, t);
        // A gap is before the row under it or, where the delegate refuses that (a section
        // header, say), after the row over it.
        let place = |s: usize| {
            let before = others
                .get(s)
                .map(|&ix| RowTarget::Before(rows[ix].id.clone()));
            let after = s
                .checked_sub(1)
                .and_then(|a| others.get(a))
                .map(|&ix| RowTarget::After(rows[ix].id.clone()));
            [before, after].into_iter().flatten().find(|t| allowed(t))
        };
        let stay = Aim {
            slot,
            into: None,
            target: place(slot),
        };
        let gap = (slot as f32 * h, (slot as f32 + n) * h);
        if m == 0 || (gap.0..gap.1).contains(&y) {
            return stay;
        }
        // The row under the pointer, among the others, and how far down it the pointer is.
        let at = if y < gap.0 { y / h } else { y / h - n }.max(0.0);
        let p = at.floor() as usize;
        let within = at - at.floor();
        let next = if p >= m {
            m
        } else if within < 0.25 {
            p
        } else if within > 0.75 {
            p + 1
        } else {
            let into = RowTarget::Into(rows[others[p]].id.clone());
            if !allowed(&into) {
                return stay;
            }
            return Aim {
                slot,
                into: Some(others[p]),
                target: Some(into),
            };
        };
        match place(next) {
            Some(target) => Aim {
                slot: next,
                into: None,
                target: Some(target),
            },
            None => stay,
        }
    }

    /// How far each of `shown` is displaced this frame while rows are lifted, in rows, and
    /// whether it follows the pointer rather than easing: the lifted rows hang under the
    /// pointer, and the others part around the gap.
    fn lift(&self, shown: &[usize]) -> Vec<(D::Row, (f32, f32), bool)> {
        let rows = self.delegate.rows();
        let lifted = match &self.gesture {
            Some(Gesture::Reorder {
                rows: dragged,
                slot,
                grab,
                lifted: true,
                ..
            }) => Some((dragged, *slot, *grab)),
            _ => None,
        };
        let Some((dragged, slot, grab)) = lifted else {
            return shown
                .iter()
                .map(|&ix| (rows[ix].id.clone(), (0.0, 0.0), false))
                .collect();
        };
        let h = self.row_height();
        let mut at: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| dragged.contains(&r.id))
            .map(|(ix, _)| ix)
            .collect();
        at.sort_unstable();
        let pointer = (self.local(self.pointer).1 + self.top - grab) / h;
        let n = dragged.len();
        shown
            .iter()
            .map(|&ix| {
                let id = rows[ix].id.clone();
                if let Some(k) = dragged.iter().position(|d| *d == id) {
                    let d = pointer + k as f32 - ix as f32;
                    return (id, (d, d), true);
                }
                let p = ix - at.partition_point(|&a| a < ix);
                let v = if p >= slot { p + n } else { p };
                let d = v as f32 - ix as f32;
                (id, (d, d), false)
            })
            .collect()
    }

    /// The ruler's two rows of unit labels and the today marker.
    fn ruler(&self, width: f32, theme: &Theme, window: &Window) -> AnyElement {
        let view_days = width / self.day_width();
        let (from, to) = (
            self.left.floor() as i32,
            (self.left + view_days).ceil() as i32 + 1,
        );
        let (upper, lower) = self.scale.units();
        let half = RULER_HEIGHT / 2.0;
        let size = ui_px(11.0);
        let gap = 6.0 * self.ui;
        let mut ruler = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .text_size(size)
            .text_color(theme.text_tertiary);
        // Today is a small tag among the upper labels, centred on its day above the plot's faint
        // line. A label it would cover moves right of it, or is left out.
        let today = self.x_of(day(self.today));
        let tag_width = 40.0 * self.ui;
        let tag = (0.0..width)
            .contains(&today)
            .then(|| today + self.day_width() / 2.0 - tag_width / 2.0);
        let starts = upper.starts(from, to);
        for (i, &d) in starts.iter().enumerate() {
            // A unit that began off the left keeps its label at the edge until the next unit's
            // label pushes it out, measured so the two never overlap.
            let label = upper.label(date_of(d), false);
            let w = f32::from(measure(&label, px(11.0 * self.ui), window));
            let next = starts.get(i + 1).map_or(f32::MAX, |&n| self.x_of(n));
            let mut x = self.x_of(d).max(0.0).min(next - w - 2.0 * gap);
            if let Some(tag) = tag
                && x + gap < tag + tag_width + gap
                && x + gap + w > tag - gap
            {
                x = tag + tag_width;
                if x + w + 2.0 * gap > next {
                    continue;
                }
            }
            ruler = ruler.child(
                div()
                    .absolute()
                    .left(px(x + gap))
                    .top_0()
                    .h(ui_px(half))
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .text_color(theme.text_secondary)
                    .child(label),
            );
        }
        // A lower label that would run into the one before it, or that the plot's edge would cut,
        // is left out.
        let mut clear = f32::MIN;
        for d in lower.starts(from, to) {
            let label = lower.label(date_of(d), true);
            let x = self.x_of(d) + 4.0 * self.ui;
            if x < clear || x < 0.0 {
                continue;
            }
            clear = x + f32::from(measure(&label, px(11.0 * self.ui), window)) + gap;
            ruler = ruler.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(ui_px(half))
                    .h(ui_px(half))
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .child(label),
            );
        }
        if let Some(tag) = tag {
            ruler = ruler.child(
                div()
                    .absolute()
                    .left(px(tag))
                    .top(ui_px(3.0))
                    .w(px(tag_width))
                    .h(ui_px(half - 6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(ui_px(PILL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_elevated)
                    .text_color(theme.text_primary)
                    .child("Today"),
            );
        }
        ruler.into_any_element()
    }

    /// The labels of `rows` at their places, `visible` of them.
    fn labels(
        &mut self,
        shown: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = theme(cx);
        let h = self.row_height();
        let rows: Vec<PlanRow<D::Row>> = shown
            .iter()
            .map(|&ix| self.delegate.rows()[ix].clone())
            .collect();
        let lifted = match &self.gesture {
            Some(Gesture::Reorder {
                rows, lifted: true, ..
            }) => rows.clone(),
            _ => Vec::new(),
        };
        let mut out = Vec::with_capacity(rows.len());
        for (&ix, row) in shown.iter().zip(rows) {
            let selected = self.selected.as_ref() == Some(&row.id);
            let raised = lifted.contains(&row.id);
            let content = match &row.span {
                Span::Section(text) => div()
                    .text_size(ui_px(11.0))
                    .text_color(theme.text_tertiary)
                    .child(text.clone())
                    .into_any_element(),
                _ => self.delegate.render_label(&row, selected, window, cx),
            };
            out.push(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(self.row_top(ix, self.delegate.rows())))
                    .h(px(h))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .pl(ui_px(8.0 + f32::from(row.depth) * INDENT))
                    .pr(ui_px(8.0))
                    .opacity(self.slide.opacity(&row.id))
                    .when(!matches!(row.span, Span::Section(_)), |d| {
                        d.cursor_pointer()
                    })
                    .when(self.lit(ix) && !selected, |d| {
                        d.bg(theme.selection_bg.opacity(ROW_HOVER))
                    })
                    .when(selected, |d| d.bg(theme.selection_bg))
                    // A lifted row is raised, as a dragged card is.
                    .when(raised, |d| {
                        d.bg(theme.bg_elevated)
                            .border_1()
                            .border_color(theme.border_primary)
                            .rounded(ui_px(CONTROL_RADIUS))
                    })
                    .child(content)
                    .into_any_element(),
            );
        }
        if let Some(Gesture::Reorder {
            into: Some(ix),
            lifted: true,
            ..
        }) = &self.gesture
        {
            let y = self.row_top(*ix, self.delegate.rows());
            out.insert(
                0,
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(y))
                    .h(px(h))
                    .bg(theme.drop_fill())
                    .into_any_element(),
            );
        }
        out
    }

    /// Whether row `ix` is lit under the pointer.
    fn lit(&self, ix: usize) -> bool {
        self.hover.lit == Some(ix) && !self.dragging()
    }

    /// What the plot paints this frame, in plot coordinates.
    fn scene(&self, shown: &[usize], theme: &Theme) -> Scene {
        let rows = self.delegate.rows();
        let h = self.row_height();
        let width = self.plot_width();
        let bar_h = BAR_HEIGHT * self.ui;
        let (from, to) = (
            self.left.floor() as i32,
            (self.left + width / self.day_width()).ceil() as i32 + 1,
        );
        let (_, lower) = self.scale.units();
        let mut scene = Scene {
            grid: lower
                .starts(from, to)
                .into_iter()
                .map(|d| self.x_of(d))
                .collect(),
            today: Some(self.x_of(day(self.today)) + self.day_width() / 2.0)
                .filter(|x| (0.0..width).contains(x)),
            ..Scene::default()
        };
        let lifted = match &self.gesture {
            Some(Gesture::Reorder {
                rows, lifted: true, ..
            }) => rows.as_slice(),
            _ => &[],
        };
        for &ix in shown {
            let row = &rows[ix];
            let y = self.row_top(ix, rows);
            if lifted.contains(&row.id) {
                scene.raised.push((y, h));
            }
            let shown = self.slide.opacity(&row.id);
            let centre = y + h / 2.0;
            let selected = self.selected.as_ref() == Some(&row.id);
            if selected {
                scene.select = Some((y, h));
            } else if self.lit(ix) {
                scene.lit = Some((y, h));
            }
            if let Span::Section(_) = row.span {
                scene.rules.push(y + h - 1.0);
                continue;
            }
            let hovered = self.hover.row == Some(ix);
            if let Some((x0, x1)) = self.edges(row) {
                if let Span::Summary { .. } = row.span {
                    scene.summaries.push((x0, x1, centre));
                } else {
                    // As the lists draw their pills: a dim fill inside a brighter border in the
                    // row's own color, brighter still while hovered or selected. A bar shown where it
                    // would go, dragged or waiting on the owner, is dimmed until it lands.
                    let lit = selected || (hovered && self.hover.part.is_some());
                    let (fill, border) = match (row.faint || self.proposed(&row.id), lit) {
                        (true, _) => (0.08, 0.35),
                        (false, false) => (ACCENT_FILL, 0.6),
                        (false, true) => (ACCENT_FILL + 0.1, 1.0),
                    };
                    scene.bars.push(BarShape {
                        bounds: (x0, centre - bar_h / 2.0, (x1 - x0).max(2.0), bar_h),
                        fill: Theme::dim(row.color, fill * shown),
                        border: Theme::dim(row.color, border * shown),
                        selected,
                    });
                    let linking = matches!(&self.gesture, Some(Gesture::Link { from, .. }) if *from == row.id);
                    if (hovered && self.gesture.is_none() && !row.fixed) || linking {
                        let side = geometry::HANDLE * self.ui;
                        let gap = geometry::HANDLE_GAP * self.ui;
                        scene
                            .handles
                            .push((x0 - gap - side, centre - side / 2.0, side));
                        scene.handles.push((x1 + gap, centre - side / 2.0, side));
                    }
                }
            } else if let (Some(d), true) = (self.hover.undated, hovered && self.gesture.is_none())
            {
                let (x0, x1) = (self.x_of(d), self.x_of(d + 1));
                scene.phantom = Some((x0, centre - bar_h / 2.0, x1 - x0, bar_h));
            }
        }
        for (id, points, state) in self.routes() {
            scene.links.push(LinkShape {
                points,
                color: match state {
                    LinkState::Violated => theme.error_accent,
                    _ => theme.text_tertiary,
                },
                dashed: state == LinkState::Stub,
                thick: self.hover.link == Some(id),
            });
        }
        if let Some(Gesture::Link { from, end, .. }) = &self.gesture
            && let Some(ix) = rows.iter().position(|r| r.id == *from)
            && let Some((s, e)) = self.days_of(&rows[ix])
        {
            let x = match end {
                End::Start => self.x_of(s),
                End::Finish => self.x_of(e + 1),
            };
            let y = ix as f32 * h - self.top + h / 2.0;
            scene.drawing = Some(((x, y), self.local(self.pointer)));
        }
        if let Some(Gesture::Reorder {
            into: Some(ix),
            lifted: true,
            ..
        }) = &self.gesture
        {
            scene.into = Some((self.row_top(*ix, rows), h));
        }
        scene
    }

    /// The cursor for the pointer's place, when nothing is dragged.
    fn cursor(&self) -> CursorStyle {
        match &self.gesture {
            Some(Gesture::Bar {
                mode: BarMode::Start | BarMode::Finish,
                ..
            })
            | Some(Gesture::Label { .. }) => return CursorStyle::ResizeLeftRight,
            Some(Gesture::Bar { .. }) | Some(Gesture::Pan { .. }) => {
                return CursorStyle::ClosedHand;
            }
            Some(Gesture::Link { .. }) => return CursorStyle::Crosshair,
            Some(Gesture::Reorder { target, .. }) => {
                return match target {
                    Some((_, false)) => CursorStyle::OperationNotAllowed,
                    _ => CursorStyle::ClosedHand,
                };
            }
            Some(Gesture::Pending { .. }) | None => {}
        }
        let h = &self.hover;
        if h.handle.is_some() {
            return CursorStyle::Crosshair;
        }
        match h.part {
            Some(Part::Start | Part::Finish) => CursorStyle::ResizeLeftRight,
            Some(Part::Body) => CursorStyle::OpenHand,
            None if h.undated.is_some() || h.link.is_some() => CursorStyle::PointingHand,
            None => CursorStyle::Arrow,
        }
    }
}

/// A bar to paint: `(x, y, width, height)` in plot coordinates.
#[derive(Clone, Debug)]
struct BarShape {
    bounds: (f32, f32, f32, f32),
    fill: Hsla,
    border: Hsla,
    /// Selected bars draw a heavier border.
    selected: bool,
}

#[derive(Clone, Debug)]
struct LinkShape {
    points: Vec<(f32, f32)>,
    color: Hsla,
    dashed: bool,
    thick: bool,
}

/// Everything the plot paints, in plot coordinates.
#[derive(Clone, Debug, Default)]
struct Scene {
    grid: Vec<f32>,
    today: Option<f32>,
    /// The selected row's top and height.
    select: Option<(f32, f32)>,
    /// The top and height of the row under the pointer.
    lit: Option<(f32, f32)>,
    /// Section rules' y.
    rules: Vec<f32>,
    bars: Vec<BarShape>,
    /// Summary brackets: left, right and centre y.
    summaries: Vec<(f32, f32, f32)>,
    phantom: Option<(f32, f32, f32, f32)>,
    /// Link handles: left, top and side.
    handles: Vec<(f32, f32, f32)>,
    links: Vec<LinkShape>,
    /// A link being drawn, from its anchor to the pointer.
    drawing: Option<((f32, f32), (f32, f32))>,
    /// The row a drop into would nest lifted rows under: top and height.
    into: Option<(f32, f32)>,
    /// Lifted rows' tops and heights, drawn raised under their bars.
    raised: Vec<(f32, f32)>,
}

impl Scene {
    fn paint(&self, plot: Bounds<Pixels>, ui: f32, theme: &Theme, window: &mut Window) {
        let o = plot.origin;
        let at = |x: f32, y: f32| point(o.x + px(x), o.y + px(y));
        let rect = |x: f32, y: f32, w: f32, h: f32| Bounds::new(at(x, y), size(px(w), px(h)));
        let height = f32::from(plot.size.height);
        let width = f32::from(plot.size.width);
        if let Some((y, h)) = self.lit {
            let tint = theme.selection_bg.opacity(ROW_HOVER);
            window.paint_quad(fill(rect(0.0, y, width, h), tint));
        }
        if let Some((y, h)) = self.select {
            window.paint_quad(fill(rect(0.0, y, width, h), theme.selection_bg));
        }
        if let Some((y, h)) = self.into {
            window.paint_quad(fill(rect(0.0, y, width, h), theme.drop_fill()));
        }
        for &x in &self.grid {
            window.paint_quad(fill(rect(x, 0.0, 1.0, height), theme.grid_color));
        }
        for &y in &self.rules {
            window.paint_quad(fill(rect(0.0, y, width, 1.0), theme.border_primary));
        }
        for link in &self.links {
            let mut path = PathBuilder::stroke(px(if link.thick { 2.0 } else { 1.0 }));
            if link.dashed {
                path = path.dash_array(&[px(4.0), px(3.0)]);
            }
            // Corners are lightly rounded: each bend is cut short and joined by a curve.
            let pts = &link.points;
            if let Some(&(x, y)) = pts.first() {
                path.move_to(at(x, y));
            }
            for i in 1..pts.len() {
                let (x, y) = pts[i];
                let Some(&(nx, ny)) = pts.get(i + 1) else {
                    path.line_to(at(x, y));
                    break;
                };
                let (px_, py_) = pts[i - 1];
                let (la, lb) = ((x - px_).hypot(y - py_), (nx - x).hypot(ny - y));
                let r = (LINK_RADIUS * ui).min(la / 2.0).min(lb / 2.0);
                if r <= 0.0 {
                    path.line_to(at(x, y));
                    continue;
                }
                let into = (x - (x - px_) / la * r, y - (y - py_) / la * r);
                let out = (x + (nx - x) / lb * r, y + (ny - y) / lb * r);
                path.line_to(at(into.0, into.1));
                path.curve_to(at(out.0, out.1), at(x, y));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, link.color);
            }
            if let [.., before, (x, y)] = link.points[..] {
                // An arrowhead into the bar, pointing the way the last segment runs: across into
                // an end, or down or up onto an edge.
                let (dx, dy) = (x - before.0, y - before.1);
                let len_ = dx.hypot(dy).max(f32::EPSILON);
                let (ux, uy) = (dx / len_, dy / len_);
                let (len, half) = (5.0 * ui, 3.5 * ui);
                let mut head = PathBuilder::fill();
                head.move_to(at(x, y));
                head.line_to(at(x - ux * len - uy * half, y - uy * len + ux * half));
                head.line_to(at(x - ux * len + uy * half, y - uy * len - ux * half));
                head.close();
                if let Ok(head) = head.build() {
                    window.paint_path(head, link.color);
                }
            }
        }
        let radius = px(CONTROL_RADIUS);
        for &(x0, x1, y) in &self.summaries {
            let (bar, tick) = (4.0 * ui, 6.0 * ui);
            let color = Theme::dim(theme.text_secondary, 0.6);
            window.paint_quad(fill(rect(x0, y - bar, x1 - x0, bar), color).corner_radii(px(1.0)));
            window.paint_quad(fill(rect(x0, y - bar, 2.0 * ui, bar + tick), color));
            window.paint_quad(fill(
                rect(x1 - 2.0 * ui, y - bar, 2.0 * ui, bar + tick),
                color,
            ));
        }
        // A lifted row rides raised across the plot, as its label does, under its bar.
        for &(y, h) in &self.raised {
            window.paint_quad(quad(
                rect(0.0, y, width, h),
                px(CONTROL_RADIUS * ui),
                theme.bg_elevated,
                px(1.0),
                theme.border_primary,
                BorderStyle::Solid,
            ));
        }
        for bar in &self.bars {
            let (x, y, w, h) = bar.bounds;
            let border = if bar.selected { 1.5 } else { 1.0 };
            window.paint_quad(quad(
                rect(x, y, w, h),
                radius,
                bar.fill,
                px(border),
                bar.border,
                BorderStyle::Solid,
            ));
        }
        if let Some((x, y, w, h)) = self.phantom {
            window.paint_quad(
                fill(rect(x, y, w, h), Theme::dim(theme.text_tertiary, 0.25)).corner_radii(radius),
            );
        }
        for &(x, y, side) in &self.handles {
            window.paint_quad(quad(
                rect(x, y, side, side),
                px(2.0),
                theme.bg_primary,
                px(1.0),
                theme.text_secondary,
                BorderStyle::Solid,
            ));
        }
        if let Some(((x0, y0), (x1, y1))) = self.drawing {
            let mut path = PathBuilder::stroke(px(1.5));
            path.move_to(at(x0, y0));
            path.line_to(at(x1, y1));
            if let Ok(path) = path.build() {
                window.paint_path(path, theme.drop_outline());
            }
        }
        if let Some(x) = self.today {
            window.paint_quad(fill(
                rect(x, 0.0, 1.0, height),
                Theme::dim(theme.text_tertiary, 0.35),
            ));
        }
    }
}

impl<D: PlanDelegate> Render for Plan<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.delegate.before_render(cx);
        self.ui = ui_scale(window);
        self.window = window.viewport_size();
        if !self.placed {
            self.placed = true;
            self.left = day(self.today) as f32 - self.plot_width() / self.day_width() / 4.0;
        }
        self.step_travel(window);
        self.clamp();
        self.edge_scroll(window, cx);
        let theme = theme(cx);
        let h = self.row_height();
        self.slide.tick(window, cx);
        let visible = self.widen(geometry::visible_rows(
            self.top,
            self.plot_height(),
            h,
            self.delegate.rows().len(),
        ));
        // Bars whose days changed ease there, except while a gesture moves them live.
        let spans: Vec<_> = self.delegate.rows()[visible.clone()]
            .iter()
            .filter_map(|r| {
                let (s, e) = self.days_of(r)?;
                Some((r.id.clone(), (s as f32, e as f32)))
            })
            .collect();
        if self.glide.track(spans, self.gesture.is_some(), cx) {
            window.request_animation_frame();
        }
        // Lifted rows draw wherever they are in the list, and last, so they ride above the rest.
        let lifted: Vec<D::Row> = match &self.gesture {
            Some(Gesture::Reorder {
                rows, lifted: true, ..
            }) => rows.clone(),
            _ => Vec::new(),
        };
        let mut shown: Vec<usize> = visible
            .filter(|&ix| !lifted.contains(&self.delegate.rows()[ix].id))
            .collect();
        shown.extend(
            lifted
                .iter()
                .filter_map(|id| self.delegate.rows().iter().position(|r| r.id == *id)),
        );
        if self.lift.track_each(self.lift(&shown), cx) {
            window.request_animation_frame();
        }
        let labels = self.labels(&shown, window, cx);
        let scene = self.scene(&shown, &theme);
        let ruler = self.ruler(self.plot_width(), &theme, window);
        let label_width = ui_px(self.label_width);
        let entity = cx.entity().downgrade();
        let paint_theme = theme.clone();
        let ui = self.ui;
        let cursor = self.cursor();
        let dragging = self.gesture.is_some();
        let note = self.note.clone();
        let plot = canvas(
            {
                let entity = entity.clone();
                move |bounds, window, cx| {
                    let resized = entity
                        .update(cx, |plan, _| {
                            let resized = plan.plot.map(|b| b.size) != Some(bounds.size);
                            plan.plot = Some(bounds);
                            resized
                        })
                        .unwrap_or(false);
                    // A notify while the window draws is dropped; ask for the next frame.
                    if resized {
                        let entity = entity.clone();
                        window.on_next_frame(move |_, cx| {
                            entity.update(cx, |_, cx| cx.notify()).ok();
                        });
                    }
                    window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                }
            },
            move |bounds, hitbox, window, _| {
                if dragging {
                    window.set_window_cursor_style(cursor);
                    let moves = entity.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            moves
                                .update(cx, |plan, cx| plan.drag_to(e.position, cx))
                                .ok();
                        }
                    });
                    let ups = entity.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble && e.button == MouseButton::Left {
                            ups.update(cx, |plan, cx| plan.release(e.position, cx)).ok();
                        }
                    });
                } else {
                    window.set_cursor_style(cursor, &hitbox);
                }
                scene.paint(bounds, ui, &paint_theme, window);
            },
        )
        .absolute()
        .size_full();
        div()
            .id("plan")
            .track_focus(&self.focus)
            .key_context("Plan")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.bg_primary)
            .text_color(theme.text_primary)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .on_mouse_move(cx.listener(Self::on_hover))
            .on_hover(cx.listener(|plan, over: &bool, _, cx| {
                if !over && plan.hover != Hover::default() {
                    plan.hover = Hover::default();
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .h(ui_px(RULER_HEIGHT))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .child(
                        div()
                            .flex_none()
                            .w(label_width)
                            .h_full()
                            .border_r_1()
                            .border_color(theme.border_primary),
                    )
                    .child(div().relative().flex_1().h_full().child(ruler)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(label_width)
                            .h_full()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(theme.border_primary)
                            .children(labels),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .child(plot)
                            .children(note.map(|note| {
                                div()
                                    .absolute()
                                    .right(ui_px(12.0))
                                    .bottom(ui_px(12.0))
                                    .px(ui_px(8.0))
                                    .py(ui_px(4.0))
                                    .rounded(px(6.0))
                                    .bg(theme.bg_elevated)
                                    .border_1()
                                    .border_color(theme.border_primary)
                                    .text_size(ui_px(11.0))
                                    .text_color(theme.text_secondary)
                                    .child(note)
                            })),
                    )
                    // Over the split: what a press there drags, so the pointer says it can.
                    .child(
                        div()
                            .id("plan-split")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(label_width - ui_px(EDGE_GRAB))
                            .w(ui_px(2.0 * EDGE_GRAB))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .hover(|s| s.bg(theme.selection_bg)),
                    ),
            )
    }
}
