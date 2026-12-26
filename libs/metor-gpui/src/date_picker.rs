//! A date picker for a span of days, such as an issue's start and due dates: a text field that
//! reads dates as they are typed, presets, and a month to click or drag on, on one menu card.
//!
//! The span has two ends and one is active. A click, a preset or Enter on the calendar moves the
//! active end; a drag, or text the host reads as a range, sets both. Hovering a day previews the
//! span it would make.
//!
//! What typed text means is the host's business: it gives a reader
//! ([`with_reader`](DatePicker::with_reader)), and the picker shows each reading in words before
//! anything is picked. Without one the picker reads ISO dates.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, Render, SharedString, Stateful, Task, Window, div, prelude::*, px,
};
use jiff::civil::{Date, Weekday};
use jiff::{ToSpan, Zoned};
use web_time::Instant;

use crate::menu::{menu_card, menu_separator};
use crate::motion::{self, TextSwap};
use crate::{CONTROL_RADIUS, Icon, StateTone, TextField, TextFieldHost, Theme, theme};

/// A day's cell, wide enough that the two ends' names and dates fit over a week.
const CELL_WIDTH: f32 = 42.0;
const CELL_HEIGHT: f32 = 28.0;
/// The space either side of the card's contents.
const PAD: f32 = 10.0;
const GRID_WIDTH: f32 = CELL_WIDTH * 7.0;
/// Every month shows six weeks, so the card keeps its height.
const WEEKS: i64 = 6;
/// The reading's line, which is there whether or not it says anything.
const LINE: f32 = 18.0;
const TEXT: f32 = 12.0;
const SMALL: f32 = 11.0;

/// The next month sliding in.
const MONTH_SLIDE: Duration = Duration::from_millis(360);
/// How far a month slides, fading, when it isn't next to the last one shown.
const MONTH_JUMP: f32 = 24.0;
/// How long typing rests before text that can't be read gets a hint.
const HINT_AFTER: Duration = Duration::from_millis(700);

/// Which end of the span a pick moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateEnd {
    Start,
    End,
}

/// Days from `start` to `end`, both included. Either end can be missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DateSpan {
    pub start: Option<Date>,
    pub end: Option<Date>,
}

impl DateSpan {
    /// The date at `end`.
    pub fn at(&self, end: DateEnd) -> Option<Date> {
        match end {
            DateEnd::Start => self.start,
            DateEnd::End => self.end,
        }
    }

    /// The span after `change`.
    pub fn after(&self, change: DateChange) -> Self {
        Self {
            start: change.start.unwrap_or(self.start),
            end: change.end.unwrap_or(self.end),
        }
    }

    /// The change that puts `end` at `date`. The other end comes along when it would be left on
    /// the wrong side, so a span never runs backwards.
    fn moving(&self, end: DateEnd, date: Date) -> DateChange {
        match end {
            DateEnd::Start => DateChange {
                start: Some(Some(date)),
                end: self.end.filter(|e| *e < date).map(|_| Some(date)),
            },
            DateEnd::End => DateChange {
                start: self.start.filter(|s| *s > date).map(|_| Some(date)),
                end: Some(Some(date)),
            },
        }
    }
}

/// The ends a pick sets: the outer `None` leaves an end as it is, the inner one clears it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DateChange {
    pub start: Option<Option<Date>>,
    pub end: Option<Option<Date>>,
}

impl DateChange {
    /// Both ends, whichever order the days come in.
    fn both(a: Date, b: Date) -> Self {
        Self {
            start: Some(Some(a.min(b))),
            end: Some(Some(a.max(b))),
        }
    }

    fn clearing(end: DateEnd) -> Self {
        match end {
            DateEnd::Start => Self {
                start: Some(None),
                end: None,
            },
            DateEnd::End => Self {
                start: None,
                end: Some(None),
            },
        }
    }
}

/// What typed text means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateReading {
    /// The first day, when the text names a range.
    pub start: Option<Date>,
    /// The day, or a range's last one.
    pub date: Date,
    /// The reading in words, such as "Fri, Jan 1 · in 11 days".
    pub words: SharedString,
    /// What it was not read as, such as "not Apr 3", shown as a warning.
    pub note: Option<SharedString>,
}

/// A date offered as a row under the field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatePreset {
    pub label: SharedString,
    pub date: Date,
}

/// How long the selection takes to reach a day that was picked.
const PICK_GLIDE: Duration = Duration::from_millis(220);
/// How long it takes to reach one that typed text previews, short enough to keep up with typing.
/// The pointer's preview doesn't glide, or it would trail the pointer.
const TYPED_GLIDE: Duration = Duration::from_millis(120);

/// Where one end of the drawn selection is, in cells of an endless grid of weeks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mark {
    /// Days along the grid, which the band follows from week to week.
    day: f32,
    /// The square's column and row, which it crosses in a straight line.
    x: f32,
    y: f32,
    opacity: f32,
}

impl Mark {
    /// The mark on the day `days` after the grid's first.
    fn new(days: i32) -> Self {
        Self {
            day: days as f32,
            x: days.rem_euclid(7) as f32,
            y: days.div_euclid(7) as f32,
            opacity: 1.0,
        }
    }

    fn lerp(self, to: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            day: mix(self.day, to.day),
            x: mix(self.x, to.x),
            y: mix(self.y, to.y),
            opacity: mix(self.opacity, to.opacity),
        }
    }

    /// Where a glide from `self` to `to` starts and stops. An end that appears or goes away
    /// fades where it is.
    fn toward(self, to: Option<Self>) -> (Self, Self) {
        match to {
            Some(to) if self.opacity == 0.0 => (Self { opacity: 0.0, ..to }, to),
            Some(to) => (self, to),
            None => (
                self,
                Self {
                    opacity: 0.0,
                    ..self
                },
            ),
        }
    }
}

/// The selection as drawn, between days while it glides.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Selection {
    start: Mark,
    end: Mark,
    /// 1 when the span is picked and 0 when it is a preview, which is outlined.
    fill: f32,
}

/// The selection's way from where it was to the span shown now.
struct Glide {
    span: DateSpan,
    /// The span picked when the glide began, which tells a pick from a preview.
    value: DateSpan,
    /// Whether the span shown is the pointer's preview.
    hovered: bool,
    from: Selection,
    to: Selection,
    since: Instant,
    lasts: Duration,
}

impl Glide {
    /// The selection now, and whether it has arrived.
    fn sample(&self) -> (Selection, bool) {
        let elapsed = self.since.elapsed();
        if elapsed >= self.lasts {
            return (self.to, true);
        }
        let t = motion::ease_out(elapsed.as_secs_f32() / self.lasts.as_secs_f32());
        let now = Selection {
            start: self.from.start.lerp(self.to.start, t),
            end: self.from.end.lerp(self.to.end, t),
            fill: self.from.fill + (self.to.fill - self.from.fill) * t,
        };
        (now, false)
    }
}

/// What the date picker tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatePickerEvent {
    /// Dates were picked or cleared. The picker stays open, so the host saves the change and
    /// keeps showing it.
    Picked(DateChange),
    /// The host closes the picker: Escape, a click outside, or a pick that finishes, which is
    /// Enter or a preset and comes just after its [`Picked`](Self::Picked).
    Dismissed,
}

type Reader = Rc<dyn Fn(&str) -> Option<DateReading>>;

/// The picker. The host creates it with the current span, focuses it and subscribes.
pub struct DatePicker {
    focus: FocusHandle,
    value: DateSpan,
    active: DateEnd,
    labels: [SharedString; 2],
    /// The highlighted day; its month is the one shown.
    cursor: Date,
    today: Date,
    week_start: Weekday,
    presets: Vec<DatePreset>,
    reader: Reader,
    field: TextField,
    /// What the field's text means, or the last text that meant anything.
    reading: Option<DateReading>,
    /// Whether `reading` is of the text as it stands.
    read: bool,
    /// Typing rested on text that can't be read.
    hint: bool,
    hint_timer: Option<Task<()>>,
    /// The reading's words, which slide as they change.
    words: TextSwap,
    /// The day under the pointer.
    hover: Option<Date>,
    /// The day a drag started on.
    drag: Option<Date>,
    /// The month sliding out, by its first day, and since when.
    leaving: Option<(Date, Instant)>,
    /// The drawn selection, once there has been one.
    glide: Option<Glide>,
}

impl DatePicker {
    /// A picker of `value` with `active` the end a pick moves, showing that end's month, or this
    /// month when there is no date.
    pub fn new(value: DateSpan, active: DateEnd, cx: &mut Context<Self>) -> Self {
        Self::with_today(value, active, Zoned::now().date(), cx)
    }

    /// As [`new`](Self::new), with `today` given, by a host that keeps its own clock or a test.
    pub fn with_today(
        value: DateSpan,
        active: DateEnd,
        today: Date,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            value,
            active,
            labels: ["Start".into(), "End".into()],
            cursor: value
                .at(active)
                .or(value.end)
                .or(value.start)
                .unwrap_or(today),
            today,
            week_start: Weekday::Monday,
            presets: Vec::new(),
            reader: Rc::new(|text| {
                let date = text.parse::<Date>().ok()?;
                Some(DateReading {
                    start: None,
                    date,
                    words: date.strftime("%a, %b %-d, %Y").to_string().into(),
                    note: None,
                })
            }),
            field: TextField::new("Type a date…", cx),
            reading: None,
            read: false,
            hint: false,
            hint_timer: None,
            words: TextSwap::default(),
            hover: None,
            drag: None,
            leaving: None,
            glide: None,
        }
    }

    /// Reads typed text with `reader`, which runs on each edit. `placeholder` shows in the empty
    /// field.
    pub fn with_reader(
        mut self,
        placeholder: impl Into<String>,
        reader: impl Fn(&str) -> Option<DateReading> + 'static,
    ) -> Self {
        self.field.set_placeholder(placeholder);
        self.reader = Rc::new(reader);
        self
    }

    /// Names the span's two ends.
    pub fn with_labels(
        mut self,
        start: impl Into<SharedString>,
        end: impl Into<SharedString>,
    ) -> Self {
        self.labels = [start.into(), end.into()];
        self
    }

    /// Offers `presets` between the field and the calendar. One sets the span's end, whichever
    /// end is active.
    pub fn with_presets(mut self, presets: Vec<DatePreset>) -> Self {
        self.presets = presets;
        self
    }

    /// Starts weeks on `day` rather than Monday.
    pub fn with_week_start(mut self, day: Weekday) -> Self {
        self.week_start = day;
        self
    }

    /// The highlighted day.
    pub fn cursor(&self) -> Date {
        self.cursor
    }

    /// The end a pick moves.
    pub fn active(&self) -> DateEnd {
        self.active
    }

    /// What the typed text means, if it can be read as it stands.
    pub fn reading(&self) -> Option<&DateReading> {
        self.reading.as_ref().filter(|_| self.read)
    }

    /// Highlights `date`, sliding to its month.
    fn move_to(&mut self, date: Date, cx: &mut Context<Self>) {
        let from = self.cursor.first_of_month();
        if date.first_of_month() != from {
            self.leaving = Some((from, Instant::now()));
        }
        self.cursor = date;
        cx.notify();
    }

    fn move_by(&mut self, span: jiff::Span, cx: &mut Context<Self>) {
        if let Ok(d) = self.cursor.checked_add(span) {
            self.move_to(d, cx);
        }
    }

    fn activate(&mut self, end: DateEnd, cx: &mut Context<Self>) {
        self.active = end;
        if let Some(date) = self.value.at(end) {
            self.move_to(date, cx);
        }
        cx.notify();
    }

    /// Picks `change` and stays open on the active end's day, so another pick can correct it.
    /// Typed text goes, as it no longer says what is picked.
    fn pick(&mut self, change: DateChange, cx: &mut Context<Self>) {
        self.value = self.value.after(change);
        self.field.clear();
        self.read_field(cx);
        if let Some(date) = self.value.at(self.active) {
            self.move_to(date, cx);
        }
        cx.emit(DatePickerEvent::Picked(change));
    }

    /// Picks `change` and closes.
    fn finish(&mut self, change: DateChange, cx: &mut Context<Self>) {
        self.pick(change, cx);
        cx.emit(DatePickerEvent::Dismissed);
    }

    /// The change picking `date` makes: the active end moves there.
    fn change_to(&self, date: Date) -> DateChange {
        self.value.moving(self.active, date)
    }

    fn change_for(&self, reading: &DateReading) -> DateChange {
        match reading.start {
            Some(start) => DateChange::both(start, reading.date),
            None => self.change_to(reading.date),
        }
    }

    /// Reads the field again after an edit. Text that can't be read keeps the last reading,
    /// dimmed, and gets a hint once typing rests.
    fn read_field(&mut self, cx: &mut Context<Self>) {
        let text = self.field.text.trim().to_owned();
        self.hint = false;
        self.hint_timer = None;
        self.read = false;
        cx.notify();
        if text.is_empty() {
            self.reading = None;
            return;
        }
        if let Some(reading) = (self.reader)(&text) {
            self.move_to(reading.date, cx);
            self.reading = Some(reading);
            self.read = true;
            return;
        }
        self.hint_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HINT_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.hint = true;
                cx.notify();
            });
        }));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let typed = !self.field.text.trim().is_empty();
        // A browser pastes only if the key goes on unhandled.
        if !(ks.key == "v" && crate::primary_modifier(&ks.modifiers)) {
            cx.stop_propagation();
        }
        match ks.key.as_str() {
            "escape" => cx.emit(DatePickerEvent::Dismissed),
            "enter" if typed => match self.reading() {
                Some(reading) => {
                    let change = self.change_for(reading);
                    self.finish(change, cx);
                }
                None => {
                    self.hint = true;
                    cx.notify();
                }
            },
            "enter" => self.finish(self.change_to(self.cursor), cx),
            "tab" => {
                let other = match self.active {
                    DateEnd::Start => DateEnd::End,
                    DateEnd::End => DateEnd::Start,
                };
                self.activate(other, cx);
            }
            key @ ("up" | "down" | "pageup" | "pagedown") => {
                // The walk goes on from the day the text named.
                if typed {
                    self.field.clear();
                    self.read_field(cx);
                }
                let months = if ks.modifiers.shift { 12 } else { 1 };
                let by = match key {
                    "up" => (-1).weeks(),
                    "down" => 1.weeks(),
                    "pageup" => (-months).months(),
                    _ => months.months(),
                };
                self.move_by(by, cx);
            }
            "left" if !typed => self.move_by((-1).days(), cx),
            "right" if !typed => self.move_by(1.days(), cx),
            "home" if !typed => self.move_to(self.today, cx),
            "backspace" | "delete" if self.field.text.is_empty() => {
                self.pick(DateChange::clearing(self.active), cx);
            }
            _ => {
                let before = self.field.text.clone();
                self.field.handle_key_down(event, cx);
                if self.field.text != before {
                    self.read_field(cx);
                }
                cx.notify();
            }
        }
    }

    /// The span the pointer or the text would pick, if it isn't the one picked now.
    fn preview(&self) -> Option<DateSpan> {
        let change = match (self.drag, self.hover) {
            (Some(from), Some(to)) if from != to => DateChange::both(from, to),
            (_, Some(day)) => self.change_to(day),
            _ => self.change_for(self.reading()?),
        };
        Some(self.value.after(change)).filter(|span| *span != self.value)
    }

    /// Days from the first of the endless grid the selection glides on, which starts at the top
    /// left of this month.
    fn grid_days(&self, date: Date) -> i32 {
        let base = grid_start(self.today.first_of_month(), self.week_start);
        (date - base).get_days()
    }

    /// Moves the drawn selection on toward the span shown now, asking for frames until it gets
    /// there.
    fn glide(&mut self, window: &Window, cx: &App) -> Selection {
        let preview = self.preview();
        let span = preview.unwrap_or(self.value);
        let fill = if preview.is_some() { 0.0 } else { 1.0 };
        let hovered = preview.is_some() && self.hover.is_some();
        let moved = self
            .glide
            .as_ref()
            .is_none_or(|g| g.span != span || g.to.fill != fill || g.value != self.value);
        if moved {
            let mark = |date: Option<Date>| date.map(|d| Mark::new(self.grid_days(d)));
            let (now, lasts) = match &self.glide {
                Some(g) if g.value != self.value => (g.sample().0, PICK_GLIDE),
                // Snaps to the pointer, and back when it leaves.
                Some(g) if hovered || g.hovered => (g.sample().0, Duration::ZERO),
                Some(g) => (g.sample().0, TYPED_GLIDE),
                None => (Selection::default(), Duration::ZERO),
            };
            let (start, to_start) = now.start.toward(mark(span.start));
            let (end, to_end) = now.end.toward(mark(span.end));
            self.glide = Some(Glide {
                span,
                value: self.value,
                hovered,
                from: Selection { start, end, ..now },
                to: Selection {
                    start: to_start,
                    end: to_end,
                    fill,
                },
                since: Instant::now(),
                lasts,
            });
        }
        let Some(glide) = &mut self.glide else {
            return Selection::default();
        };
        if !motion::enabled(cx) {
            glide.lasts = Duration::ZERO;
        }
        let (now, arrived) = glide.sample();
        if !arrived {
            window.request_animation_frame();
        }
        now
    }

    /// The band and the ends' squares, under the days of the grid that starts at `start`.
    fn selection(&self, start: Date, shown: Selection, cx: &App) -> Vec<Div> {
        let theme = theme(cx);
        let accent = theme.state_color(StateTone::Active);
        let first = self.grid_days(start);
        let mut layer = Vec::new();
        // The band runs between the middles of the span's first and last days, fainter while it
        // is only a preview.
        let strength = (0.10 + 0.08 * shown.fill) * shown.start.opacity.min(shown.end.opacity);
        let from = shown.start.day - first as f32 + 0.5;
        let to = shown.end.day - first as f32 + 0.5;
        for week in 0..WEEKS {
            let left = from.max((week * 7) as f32) - (week * 7) as f32;
            let right = to.min((week * 7 + 7) as f32) - (week * 7) as f32;
            if strength > 0.0 && right > left {
                layer.push(
                    div()
                        .absolute()
                        .top(px(week as f32 * CELL_HEIGHT))
                        .left(px(left * CELL_WIDTH))
                        .w(px((right - left) * CELL_WIDTH))
                        .h(px(CELL_HEIGHT))
                        .bg(Theme::dim(accent, strength)),
                );
            }
        }
        for mark in [shown.start, shown.end] {
            if mark.opacity > 0.0 {
                let row = mark.y - first.div_euclid(7) as f32;
                layer.push(
                    div()
                        .absolute()
                        .top(px(row * CELL_HEIGHT + 1.0))
                        .left(px(mark.x * CELL_WIDTH + (CELL_WIDTH - CELL_HEIGHT) / 2.0))
                        .w(px(CELL_HEIGHT))
                        .h(px(CELL_HEIGHT - 2.0))
                        .rounded(px(CONTROL_RADIUS))
                        .border_1()
                        .border_color(accent)
                        .bg(theme.bg_elevated.blend(accent.opacity(shown.fill)))
                        .opacity(mark.opacity),
                );
            }
        }
        layer
    }

    fn day(
        &self,
        date: Date,
        month: Date,
        shown: Selection,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme(cx);
        let accent = theme.state_color(StateTone::Active);
        let span = self.preview().unwrap_or(self.value);
        let is_end = span.start == Some(date) || span.end == Some(date);
        // The number turns dark as a filled square covers it, not when the square sets off.
        let here = Mark::new(self.grid_days(date));
        let covered = shown.fill > 0.5
            && [shown.start, shown.end].iter().any(|m| {
                m.opacity > 0.5 && (m.x - here.x).abs() < 0.5 && (m.y - here.y).abs() < 0.5
            });
        let color = if covered {
            theme.bg_primary
        } else if date == self.today {
            accent
        } else if date.first_of_month() != month {
            theme.text_tertiary
        } else {
            theme.text_primary
        };
        let number = div()
            .absolute()
            .top(px(1.0))
            .left(px((CELL_WIDTH - CELL_HEIGHT) / 2.0))
            .w(px(CELL_HEIGHT))
            .h(px(CELL_HEIGHT - 2.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(CONTROL_RADIUS))
            .text_size(px(TEXT))
            .text_color(color)
            .when(self.cursor == date && !is_end, |d| d.bg(theme.selection_bg))
            .child(date.day().to_string());
        div()
            // Two months are drawn while one slides out, so a day's id names its month too.
            .id(SharedString::from(format!("day-{month}-{date}")))
            .relative()
            .flex()
            .flex_row()
            .w(px(CELL_WIDTH))
            .h(px(CELL_HEIGHT))
            .cursor_pointer()
            .child(number)
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.hover != Some(date) {
                    this.hover = Some(date);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.drag = Some(date);
                    this.hover = Some(date);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    let Some(from) = this.drag.take() else {
                        return;
                    };
                    let change = if from == date {
                        this.change_to(date)
                    } else {
                        DateChange::both(from, date)
                    };
                    // A double click picks once.
                    if this.value.after(change) != this.value {
                        this.pick(change, cx);
                    }
                }),
            )
    }

    /// The six weeks around the month starting at `month`.
    fn month(&self, month: Date, shown: Selection, cx: &mut Context<Self>) -> Div {
        let start = grid_start(month, self.week_start);
        let mut weeks = div()
            .relative()
            .children(self.selection(start, shown, cx))
            .flex()
            .flex_col()
            .w(px(GRID_WIDTH));
        for week in 0..WEEKS {
            let mut row = div().flex().flex_row();
            for day in 0..7 {
                if let Ok(date) = start.checked_add((week * 7 + day).days()) {
                    row = row.child(self.day(date, month, shown, cx));
                }
            }
            weeks = weeks.child(row);
        }
        weeks
    }

    /// The shown month, with the last one sliding out beside it.
    fn calendar(&mut self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let month = self.cursor.first_of_month();
        let shown = self.glide(window, cx);
        let frame = div()
            .id("month")
            .relative()
            .overflow_hidden()
            .w(px(GRID_WIDTH))
            .h(px(CELL_HEIGHT * WEEKS as f32))
            // Leaving the calendar ends the preview. Moving between days doesn't, or it would
            // blink.
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if !over && this.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            );
        let sliding = self.leaving.and_then(|(from, since)| {
            let t = since.elapsed().as_secs_f32() / MONTH_SLIDE.as_secs_f32();
            (t < 1.0 && from != month && motion::enabled(cx)).then(|| (from, motion::ease_out(t)))
        });
        let Some((from, t)) = sliding else {
            self.leaving = None;
            return frame.child(self.month(month, shown, cx));
        };
        window.request_animation_frame();
        let way = if month > from { 1.0 } else { -1.0 };
        let near = from.checked_add(1.months()).ok() == Some(month)
            || from.checked_sub(1.months()).ok() == Some(month);
        let reach = if near { GRID_WIDTH } else { MONTH_JUMP };
        let slide = |x: f32, opacity: f32, month: Div| {
            div()
                .absolute()
                .top_0()
                .left(px(x))
                .opacity(if near { 1.0 } else { opacity })
                .child(month)
        };
        let (old, new) = (self.month(from, shown, cx), self.month(month, shown, cx));
        frame
            .child(slide(-way * reach * t, 1.0 - t, old))
            .child(slide(way * reach * (1.0 - t), t, new))
    }

    /// The line under the field: what the text means, a hint when it means nothing, or how long
    /// the shown span is.
    fn reading_line(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let warning = theme.caution();
        let line = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .h(px(LINE))
            .px(px(PAD))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(px(SMALL))
            .text_color(theme.text_secondary);
        if self.hint {
            return line
                .text_color(warning)
                .child("Try “tomorrow”, “next fri” or “jan 4 - 8”");
        }
        let Some(reading) = self.reading.clone() else {
            self.words.set("");
            let span = self.preview().unwrap_or(self.value);
            let days = match (span.start, span.end) {
                (Some(s), Some(e)) => (e - s).get_days() + 1,
                _ => 0,
            };
            return line.children(match days {
                1 => Some("1 day".to_string()),
                2.. => Some(format!("{days} days")),
                _ => None,
            });
        };
        self.words.set(reading.words);
        line.when(!self.read, |l| l.opacity(0.55))
            .child(self.words.render(px(LINE), window, cx))
            .children(reading.note.map(|note| {
                div()
                    .flex_none()
                    .line_height(px(LINE))
                    .text_color(warning)
                    .child(SharedString::from(format!("· {note}")))
            }))
    }

    /// One end of the span as a segment: its name and date, outlined while it is active.
    fn end_tab(&self, end: DateEnd, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = theme(cx);
        let (id, label) = match end {
            DateEnd::Start => ("date-start", &self.labels[0]),
            DateEnd::End => ("date-end", &self.labels[1]),
        };
        let shown = self.preview().unwrap_or(self.value).at(end);
        div()
            .id(id)
            .flex_1()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(24.0))
            .px(px(8.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(if self.active == end {
                theme.focus_ring()
            } else {
                theme.border_primary
            })
            .text_size(px(SMALL))
            .text_color(theme.text_tertiary)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.activate(end, cx)))
            .child(label.clone())
            .child(match shown {
                Some(date) => div().text_color(theme.text_primary).child(self.short(date)),
                None => div().child("–"),
            })
    }

    /// A date as "Dec 24", with the year when it isn't this one.
    fn short(&self, date: Date) -> String {
        let format = if date.year() == self.today.year() {
            "%b %-d"
        } else {
            "%b %-d, %Y"
        };
        date.strftime(format).to_string()
    }

    fn preset(&self, ix: usize, preset: &DatePreset, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = theme(cx);
        let hover = theme.selection_bg;
        let date = preset.date;
        div()
            .id(("date-preset", ix))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(24.0))
            .mx(px(4.0))
            .px(px(PAD - 4.0))
            .rounded(px(CONTROL_RADIUS))
            .text_size(px(TEXT))
            .text_color(theme.text_primary)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.finish(this.value.moving(DateEnd::End, date), cx);
            }))
            .child(preset.label.clone())
            .child(
                div()
                    .text_size(px(SMALL))
                    .text_color(theme.text_tertiary)
                    .child(format!("{}, {}", date.strftime("%a"), self.short(date))),
            )
    }

    /// The shown month's name between the arrows that turn it.
    fn month_header(&self, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let arrow = |id: &'static str, icon: Icon, by: i64| {
            let hover = theme.selection_bg;
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.0))
                .rounded(px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| this.move_by(by.months(), cx)))
                .child(icon.svg(12.0, theme.text_secondary))
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(PAD))
            .h(px(CELL_HEIGHT))
            .child(arrow("month-back", Icon::ChevronLeft, -1))
            .child(
                div()
                    .text_size(px(TEXT))
                    .text_color(theme.text_primary)
                    .child(self.cursor.strftime("%B %Y").to_string()),
            )
            .child(arrow("month-next", Icon::ChevronRight, 1))
    }

    fn weekdays(&self, cx: &App) -> Div {
        let days = self.week_start.cycle_forward().take(7).map(|day| {
            div()
                .flex()
                .justify_center()
                .w(px(CELL_WIDTH))
                .child(format!("{day:?}")[..2].to_string())
        });
        div()
            .flex()
            .flex_row()
            .px(px(PAD))
            .text_size(px(SMALL))
            .text_color(theme(cx).text_tertiary)
            .children(days)
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let hover = theme.text_primary;
        let action = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .cursor_pointer()
                .hover(move |s| s.text_color(hover))
                .child(label)
        };
        div()
            .flex()
            .flex_row()
            .justify_between()
            .px(px(PAD))
            .py(px(4.0))
            .text_size(px(SMALL))
            .text_color(theme.text_secondary)
            .child(
                action("today", "Today").on_click(cx.listener(|this, _, _, cx| {
                    this.pick(this.change_to(this.today), cx);
                })),
            )
            .when(self.value.at(self.active).is_some(), |f| {
                f.child(
                    action("clear", "Clear").on_click(cx.listener(|this, _, _, cx| {
                        this.pick(DateChange::clearing(this.active), cx);
                    })),
                )
            })
    }
}

/// The first day of the week holding the month's first day, where weeks start on `week_start`.
fn grid_start(month: Date, week_start: Weekday) -> Date {
    let first = month.first_of_month();
    let back = first.weekday().since(week_start);
    first.checked_sub(i64::from(back).days()).unwrap_or(first)
}

impl EventEmitter<DatePickerEvent> for DatePicker {}

impl Focusable for DatePicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextFieldHost for DatePicker {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.read_field(cx);
    }
}

impl Render for DatePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = self
            .field
            .input_element(&self.focus, cx.entity().downgrade())
            .into_any_element();
        let reading = self.reading_line(window, cx);
        let calendar = self.calendar(window, cx);
        let presets: Vec<AnyElement> = self
            .presets
            .iter()
            .enumerate()
            .map(|(ix, p)| self.preset(ix, p, cx).into_any_element())
            .collect();
        menu_card(cx)
            .id("date-picker")
            .key_context("DatePicker")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DatePickerEvent::Dismissed)))
            .occlude()
            // The grid and its padding, inside the card's border.
            .w(px(GRID_WIDTH + PAD * 2.0 + 2.0))
            .child(div().px(px(PAD)).pt(px(6.0)).child(field))
            .child(reading)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .px(px(PAD))
                    .py(px(4.0))
                    .child(self.end_tab(DateEnd::Start, cx))
                    .child(self.end_tab(DateEnd::End, cx)),
            )
            .children(presets)
            .child(menu_separator(cx))
            .child(self.month_header(cx))
            .child(self.weekdays(cx))
            .child(div().px(px(PAD)).pb(px(4.0)).child(calendar))
            .child(menu_separator(cx))
            .child(self.footer(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use jiff::civil::date;

    #[test]
    fn the_grid_starts_on_the_week_start() {
        // 2026-12-01 is a Tuesday.
        let december = date(2026, 12, 15);
        assert_eq!(grid_start(december, Weekday::Monday), date(2026, 11, 30));
        assert_eq!(grid_start(december, Weekday::Sunday), date(2026, 11, 29));
        // 2026-06-01 is a Monday.
        let june = date(2026, 6, 20);
        assert_eq!(grid_start(june, Weekday::Monday), date(2026, 6, 1));
    }

    #[test]
    fn an_end_moved_past_the_other_takes_it_along() {
        let span = DateSpan {
            start: Some(date(2026, 12, 10)),
            end: Some(date(2026, 12, 20)),
        };
        let within = span.moving(DateEnd::End, date(2026, 12, 15));
        assert_eq!(within.start, None);
        assert_eq!(within.end, Some(Some(date(2026, 12, 15))));
        for (end, day) in [
            (DateEnd::End, date(2026, 12, 5)),
            (DateEnd::Start, date(2026, 12, 25)),
        ] {
            let moved = span.after(span.moving(end, day));
            assert_eq!((moved.start, moved.end), (Some(day), Some(day)));
        }
    }

    #[test]
    fn a_mark_glides_between_days_and_fades_when_it_comes_or_goes() {
        let (from, to) = Mark::new(5).toward(Some(Mark::new(15)));
        let half = from.lerp(to, 0.5);
        assert_eq!((half.day, half.x, half.y), (10.0, 3.0, 1.0));
        // A day before the grid's first is in the week above.
        assert_eq!((Mark::new(-1).x, Mark::new(-1).y), (6.0, -1.0));
        let (from, to) = Mark::default().toward(Some(Mark::new(15)));
        assert_eq!((from.x, from.opacity, to.opacity), (to.x, 0.0, 1.0));
        let (from, to) = Mark::new(15).toward(None);
        assert_eq!((from.day, to.day, to.opacity), (15.0, 15.0, 0.0));
    }

    #[gpui::test]
    fn moves_and_reads(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let today = date(2026, 12, 12);
        let picker =
            cx.new(|cx| DatePicker::with_today(DateSpan::default(), DateEnd::End, today, cx));
        picker.update(cx, |p, cx| {
            assert_eq!(p.cursor(), today);
            p.move_by(1.weeks(), cx);
            p.move_by(1.months(), cx);
            assert_eq!(p.cursor(), date(2027, 1, 19));

            p.field.set_text("2026-03-04");
            p.read_field(cx);
            let read = date(2026, 3, 4);
            assert_eq!(p.reading().map(|r| r.date), Some(read));
            assert_eq!(p.cursor(), read);
            assert_eq!(p.preview().and_then(|s| s.end), Some(read));

            // Text that can't be read keeps the last reading to show, but not to pick.
            p.field.set_text("2026-03-0");
            p.read_field(cx);
            assert_eq!(p.reading(), None);
            assert!(p.reading.is_some());
        });
    }

    #[gpui::test]
    fn a_pick_stays_open_and_a_finished_one_closes(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let today = date(2026, 12, 12);
        let picker =
            cx.new(|cx| DatePicker::with_today(DateSpan::default(), DateEnd::End, today, cx));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&picker, move |_, event: &DatePickerEvent, _| {
                seen.borrow_mut().push(event.clone());
            })
            .detach();
        });
        let day = date(2027, 1, 5);
        let change = DateSpan::default().moving(DateEnd::End, day);
        picker.update(cx, |p, cx| {
            p.field.set_text("2026-03-04");
            p.read_field(cx);
            p.pick(change, cx);
            // The text's reading no longer hides what was picked.
            assert_eq!((p.reading(), p.preview()), (None, None));
            assert_eq!(
                (p.value.end, p.cursor(), p.active()),
                (Some(day), day, DateEnd::End)
            );
        });
        assert_eq!(events.take(), [DatePickerEvent::Picked(change)]);
        picker.update(cx, |p, cx| p.finish(change, cx));
        assert_eq!(
            events.take(),
            [DatePickerEvent::Picked(change), DatePickerEvent::Dismissed]
        );
    }
}
