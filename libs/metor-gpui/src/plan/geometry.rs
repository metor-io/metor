//! The planning chart's arithmetic: days and pixels at each scale, the ruler's units, which rows
//! are in view, where a dragged label lands, and how a link is routed.
//!
//! Days are numbered from 1970-01-01, so a day's x is a multiplication. Every row has one
//! height, so a row's place is too. All of this is pure and tested without a window. Lengths
//! are on-screen pixels as `f32`, already multiplied by the view's
//! [`ui_scale`](crate::ui_scale), unless a name says otherwise.

use std::ops::Range;

use jiff::ToSpan;
use jiff::civil::{Date, date};

/// The height of a row at UI scale 1.
pub const ROW_HEIGHT: f32 = 32.0;
/// The height of the two-row ruler above the rows at UI scale 1.
pub const RULER_HEIGHT: f32 = 40.0;
/// The label column's starting width at UI scale 1, and its bounds when resized.
pub const LABEL_WIDTH: f32 = 280.0;
pub const LABEL_MIN: f32 = 180.0;
pub const LABEL_MAX: f32 = 480.0;
/// How far a nested row's label is indented per level at UI scale 1.
pub const INDENT: f32 = 16.0;
/// A bar's height at UI scale 1, centred in its row.
pub const BAR_HEIGHT: f32 = 20.0;
/// How far inside a bar's ends a press resizes rather than moves it, at UI scale 1.
pub const RESIZE_ZONE: f32 = 6.0;
/// A link handle's side, and its gap from the bar's end, at UI scale 1.
pub const HANDLE: f32 = 8.0;
pub const HANDLE_GAP: f32 = 4.0;
/// How far a link runs straight out of and into a bar before it turns, at UI scale 1.
pub const LINK_STUB: f32 = 8.0;
/// How round a link's bends are.
pub const LINK_RADIUS: f32 = 4.0;
/// How far past the rows in view rows are built, so they don't pop in while scrolling.
pub const OVERDRAW: f32 = 200.0;
/// The days the plot reaches before the first bar and after the last.
pub const LEAD_DAYS: i32 = 8 * 7;
pub const TRAIL_DAYS: i32 = 26 * 7;

/// Day 0: 1970-01-01.
const EPOCH: Date = date(1970, 1, 1);

/// The number of `d`: days since 1970-01-01.
pub fn day(d: Date) -> i32 {
    d.since(EPOCH).map_or(0, |span| span.get_days())
}

/// The date of day number `n`, clamped to the dates jiff can hold.
pub fn date_of(n: i32) -> Date {
    EPOCH
        .checked_add(n.days())
        .unwrap_or(if n < 0 { Date::MIN } else { Date::MAX })
}

/// How much of the calendar a pixel shows (plan 09 decision 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Scale {
    Week,
    #[default]
    Month,
    Quarter,
    Year,
}

impl Scale {
    /// Every scale, from the closest to the furthest.
    pub const ALL: [Scale; 4] = [Self::Week, Self::Month, Self::Quarter, Self::Year];

    /// A day's width at UI scale 1.
    pub fn day_width(self) -> f32 {
        match self {
            Self::Week => 48.0,
            Self::Month => 16.0,
            Self::Quarter => 6.0,
            Self::Year => 2.0,
        }
    }

    /// The scale's name, as a switcher shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Week => "Week",
            Self::Month => "Month",
            Self::Quarter => "Quarter",
            Self::Year => "Year",
        }
    }

    /// The next scale out (`out`) or in, staying put at either end.
    pub fn step(self, out: bool) -> Self {
        let ix = Self::ALL.iter().position(|s| *s == self).unwrap_or(1);
        let ix = if out {
            (ix + 1).min(Self::ALL.len() - 1)
        } else {
            ix.saturating_sub(1)
        };
        Self::ALL[ix]
    }

    /// The ruler's upper and lower units.
    pub fn units(self) -> (Unit, Unit) {
        match self {
            Self::Week => (Unit::Month, Unit::Day),
            Self::Month => (Unit::Month, Unit::Week),
            Self::Quarter => (Unit::Quarter, Unit::Month),
            Self::Year => (Unit::Year, Unit::Month),
        }
    }
}

/// A unit the ruler marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Day,
    /// Weeks start on Monday.
    Week,
    Month,
    Quarter,
    Year,
}

impl Unit {
    /// The first day of the unit holding `d`.
    pub fn floor(self, d: Date) -> Date {
        match self {
            Self::Day => d,
            Self::Week => d
                .checked_sub(i64::from(d.weekday().to_monday_zero_offset()).days())
                .unwrap_or(d),
            Self::Month => d.first_of_month(),
            Self::Quarter => date(d.year(), (d.month() - 1) / 3 * 3 + 1, 1),
            Self::Year => date(d.year(), 1, 1),
        }
    }

    /// The first day of the next unit after the one starting on `d`.
    pub fn next(self, d: Date) -> Date {
        let span = match self {
            Self::Day => 1.day(),
            Self::Week => 1.week(),
            Self::Month => 1.month(),
            Self::Quarter => 3.months(),
            Self::Year => 1.year(),
        };
        d.checked_add(span).unwrap_or(Date::MAX)
    }

    /// How a unit starting on `d` is labelled: `12`, `Dec 7`, `December 2026`, `Dec`,
    /// `Q4 2026` or `2026`. `lower` is whether it is the ruler's lower row, which names months
    /// shortly.
    pub fn label(self, d: Date, lower: bool) -> String {
        match (self, lower) {
            (Self::Day, _) => d.day().to_string(),
            (Self::Week, _) => d.strftime("%b %-d").to_string(),
            (Self::Month, true) => d.strftime("%b").to_string(),
            (Self::Month, false) => d.strftime("%B %Y").to_string(),
            (Self::Quarter, _) => format!("Q{} {}", (d.month() - 1) / 3 + 1, d.year()),
            (Self::Year, _) => d.year().to_string(),
        }
    }

    /// The day numbers where units start, from the one holding day `from` to the last before
    /// day `to`.
    pub fn starts(self, from: i32, to: i32) -> Vec<i32> {
        let mut out = Vec::new();
        let mut d = self.floor(date_of(from));
        while day(d) < to {
            out.push(day(d));
            let next = self.next(d);
            if next <= d {
                break;
            }
            d = next;
        }
        out
    }
}

/// The days the plot spans for bars over `days` (first and last day of each) and `today`: from
/// [`LEAD_DAYS`] before the earliest to [`TRAIL_DAYS`] after the latest.
pub fn extent(days: impl IntoIterator<Item = (i32, i32)>, today: i32) -> Range<i32> {
    let (first, last) = days
        .into_iter()
        .fold((today, today), |(lo, hi), (s, e)| (lo.min(s), hi.max(e)));
    first - LEAD_DAYS..last + TRAIL_DAYS + 1
}

/// The rows of `len`, `height` tall, that reach into the viewport from `top` to `top + view`
/// (content coordinates), with [`OVERDRAW`] either side.
pub fn visible_rows(top: f32, view: f32, height: f32, len: usize) -> Range<usize> {
    if height <= 0.0 || len == 0 {
        return 0..0;
    }
    let start = ((top - OVERDRAW) / height).floor().max(0.0) as usize;
    let end = ((top + view + OVERDRAW) / height).ceil().max(0.0) as usize;
    start.min(len)..end.min(len)
}

/// The row at content y `y`, if any.
pub fn row_at(y: f32, height: f32, len: usize) -> Option<usize> {
    if y < 0.0 || height <= 0.0 {
        return None;
    }
    let ix = (y / height) as usize;
    (ix < len).then_some(ix)
}

/// Where a label dropped at content y `y` lands among `len` rows: before a row in its upper
/// quarter, after it in its lower quarter, and into it between. Below the last row is after it.
pub fn drop_at(y: f32, height: f32, len: usize) -> Option<(usize, Place)> {
    if len == 0 || height <= 0.0 {
        return None;
    }
    let y = y.max(0.0);
    let ix = (y / height) as usize;
    if ix >= len {
        return Some((len - 1, Place::After));
    }
    let within = y / height - ix as f32;
    let place = if within < 0.25 {
        Place::Before
    } else if within > 0.75 {
        Place::After
    } else {
        Place::Into
    };
    Some((ix, place))
}

/// Where a dragged label lands relative to a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Before,
    After,
    Into,
}

/// Which end of a bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum End {
    Start,
    Finish,
}

/// The four link kinds, named by the ends they join (D16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// Finish to start.
    Fs,
    /// Start to start.
    Ss,
    /// Finish to finish.
    Ff,
    /// Start to finish.
    Sf,
}

impl LinkKind {
    /// The kind a link drawn from the predecessor's end `from` to the successor's end `to`
    /// makes (plan 09 decision 3).
    pub fn of(from: End, to: End) -> Self {
        match (from, to) {
            (End::Finish, End::Start) => Self::Fs,
            (End::Start, End::Start) => Self::Ss,
            (End::Finish, End::Finish) => Self::Ff,
            (End::Start, End::Finish) => Self::Sf,
        }
    }

    /// The ends the kind joins: the predecessor's, then the successor's.
    pub fn ends(self) -> (End, End) {
        match self {
            Self::Fs => (End::Finish, End::Start),
            Self::Ss => (End::Start, End::Start),
            Self::Ff => (End::Finish, End::Finish),
            Self::Sf => (End::Start, End::Finish),
        }
    }
}

/// A bar's horizontal extent and its row's vertical centre, for routing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub left: f32,
    pub right: f32,
    pub y: f32,
}

impl Anchor {
    fn x(&self, end: End) -> f32 {
        match end {
            End::Start => self.left,
            End::Finish => self.right,
        }
    }
}

/// A link's path from the predecessor `from` to the successor `to`, as orthogonal points: out of
/// the predecessor's end by `stub`, along, and into the successor's end from its outside. When
/// one vertical can't serve both, as when the successor starts right where the predecessor ends,
/// the path drops onto the successor's bar from above or below, `stub` inside its end, rather
/// than doubling back. Only when that misses the bar does it run along the row boundary next to
/// the successor. The last point is where the arrowhead goes; `bar` is the bars' height.
pub fn route(
    kind: LinkKind,
    from: Anchor,
    to: Anchor,
    row: f32,
    bar: f32,
    stub: f32,
) -> Vec<(f32, f32)> {
    let (out_end, in_end) = kind.ends();
    let (ax, bx) = (from.x(out_end), to.x(in_end));
    // Out of a finish goes right; out of a start goes left. Into a start comes from the left.
    let out = if out_end == End::Finish { 1.0 } else { -1.0 };
    let side = if in_end == End::Start { -1.0 } else { 1.0 };
    let (p0, p_end) = ((ax, from.y), (bx, to.y));
    let single = if out == side {
        Some(if out > 0.0 {
            (ax + stub).max(bx + stub)
        } else {
            (ax - stub).min(bx - stub)
        })
    } else if out > 0.0 && ax + stub <= bx - stub {
        Some(bx - stub)
    } else if out < 0.0 && bx + stub <= ax - stub {
        Some(bx + stub)
    } else {
        None
    };
    if let Some(v) = single {
        return vec![p0, (v, from.y), (v, to.y), p_end];
    }
    // Onto the bar's top or bottom edge, a stub inside the end it links to.
    let inside = bx - side * stub;
    let v = if out > 0.0 {
        (ax + stub).max(inside)
    } else {
        (ax - stub).min(inside)
    };
    let edge = (to.y - from.y).signum() * bar / 2.0;
    if to.y != from.y && (to.left + 2.0..=to.right - 2.0).contains(&v) {
        return vec![p0, (v, from.y), (v, to.y - edge)];
    }
    let lane = if to.y >= from.y {
        to.y - row / 2.0
    } else {
        to.y + row / 2.0
    };
    let (a, b) = (ax + out * stub, bx + side * stub);
    vec![p0, (a, from.y), (a, lane), (b, lane), (b, to.y), p_end]
}

/// The distance from `p` to the segment `a`–`b`.
pub fn distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    let t = if len == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0)
    };
    let (x, y) = (a.0 + t * dx - p.0, a.1 + t * dy - p.1);
    (x * x + y * y).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_round_trip() {
        assert_eq!(day(date(1970, 1, 1)), 0);
        assert_eq!(day(date(1970, 1, 31)), 30);
        assert_eq!(day(date(1969, 12, 31)), -1);
        let d = date(2026, 12, 12);
        assert_eq!(date_of(day(d)), d);
    }

    #[test]
    fn units_start_where_the_calendar_does() {
        let d = date(2026, 12, 12); // a Saturday
        assert_eq!(Unit::Week.floor(d), date(2026, 12, 7));
        assert_eq!(Unit::Month.floor(d), date(2026, 12, 1));
        assert_eq!(Unit::Quarter.floor(d), date(2026, 10, 1));
        assert_eq!(Unit::Year.floor(d), date(2026, 1, 1));
        let months = Unit::Month.starts(day(date(2026, 11, 15)), day(date(2027, 2, 2)));
        let months: Vec<Date> = months.into_iter().map(date_of).collect();
        assert_eq!(
            months,
            [
                date(2026, 11, 1),
                date(2026, 12, 1),
                date(2027, 1, 1),
                date(2027, 2, 1)
            ]
        );
        assert_eq!(Unit::Month.label(date(2026, 12, 1), false), "December 2026");
        assert_eq!(Unit::Month.label(date(2026, 12, 1), true), "Dec");
        assert_eq!(Unit::Week.label(date(2026, 12, 7), true), "Dec 7");
        assert_eq!(Unit::Quarter.label(date(2026, 10, 1), false), "Q4 2026");
    }

    #[test]
    fn scales_step_and_stop_at_the_ends() {
        assert_eq!(Scale::Month.step(true), Scale::Quarter);
        assert_eq!(Scale::Month.step(false), Scale::Week);
        assert_eq!(Scale::Week.step(false), Scale::Week);
        assert_eq!(Scale::Year.step(true), Scale::Year);
    }

    #[test]
    fn the_extent_reaches_past_the_bars_and_today() {
        assert_eq!(extent([], 100), 100 - LEAD_DAYS..100 + TRAIL_DAYS + 1);
        assert_eq!(
            extent([(50, 60), (200, 230)], 100),
            50 - LEAD_DAYS..230 + TRAIL_DAYS + 1
        );
    }

    #[test]
    fn rows_in_view_and_under_the_pointer() {
        assert_eq!(visible_rows(0.0, 320.0, 32.0, 1000), 0..17);
        assert_eq!(visible_rows(3200.0, 320.0, 32.0, 1000), 93..117);
        assert_eq!(visible_rows(0.0, 320.0, 32.0, 5), 0..5);
        assert_eq!(row_at(-1.0, 32.0, 5), None);
        assert_eq!(row_at(40.0, 32.0, 5), Some(1));
        assert_eq!(row_at(160.0, 32.0, 5), None);
    }

    #[test]
    fn a_label_drops_before_into_or_after_a_row() {
        assert_eq!(drop_at(33.0, 32.0, 5), Some((1, Place::Before)));
        assert_eq!(drop_at(48.0, 32.0, 5), Some((1, Place::Into)));
        assert_eq!(drop_at(62.0, 32.0, 5), Some((1, Place::After)));
        assert_eq!(drop_at(999.0, 32.0, 5), Some((4, Place::After)));
        assert_eq!(drop_at(0.0, 32.0, 0), None);
    }

    #[test]
    fn drawn_ends_make_the_kinds() {
        for kind in [LinkKind::Fs, LinkKind::Ss, LinkKind::Ff, LinkKind::Sf] {
            let (a, b) = kind.ends();
            assert_eq!(LinkKind::of(a, b), kind);
        }
    }

    #[test]
    fn links_route_out_of_and_into_their_ends() {
        let a = Anchor {
            left: 0.0,
            right: 100.0,
            y: 16.0,
        };
        let b = Anchor {
            left: 200.0,
            right: 300.0,
            y: 80.0,
        };
        // Finish to start with room between: one vertical just before the successor.
        assert_eq!(
            route(LinkKind::Fs, a, b, 32.0, 20.0, 8.0),
            [(100.0, 16.0), (192.0, 16.0), (192.0, 80.0), (200.0, 80.0)]
        );
        // Start to start: one vertical left of both.
        assert_eq!(
            route(LinkKind::Ss, a, b, 32.0, 20.0, 8.0),
            [(0.0, 16.0), (-8.0, 16.0), (-8.0, 80.0), (200.0, 80.0)]
        );
        // Finish to finish: one vertical right of both.
        assert_eq!(
            route(LinkKind::Ff, a, b, 32.0, 20.0, 8.0),
            [(100.0, 16.0), (308.0, 16.0), (308.0, 80.0), (300.0, 80.0)]
        );
        // Finish to start with the successor starting earlier: along the boundary above it.
        let early = Anchor {
            left: 40.0,
            right: 90.0,
            y: 80.0,
        };
        assert_eq!(
            route(LinkKind::Fs, a, early, 32.0, 20.0, 8.0),
            [
                (100.0, 16.0),
                (108.0, 16.0),
                (108.0, 64.0),
                (32.0, 64.0),
                (32.0, 80.0),
                (40.0, 80.0)
            ]
        );
        // Finish to start, back to back: down onto the successor's top, a stub inside its start.
        let next = Anchor {
            left: 100.0,
            right: 160.0,
            y: 80.0,
        };
        assert_eq!(
            route(LinkKind::Fs, a, next, 32.0, 20.0, 8.0),
            [(100.0, 16.0), (108.0, 16.0), (108.0, 70.0)]
        );
        // The same from below: onto its bottom edge.
        let above = Anchor { y: -48.0, ..next };
        assert_eq!(
            route(LinkKind::Fs, a, above, 32.0, 20.0, 8.0),
            [(100.0, 16.0), (108.0, 16.0), (108.0, -38.0)]
        );
        // Start to finish with room: one vertical just right of the successor's finish.
        let before = Anchor {
            left: -300.0,
            right: -200.0,
            y: 80.0,
        };
        assert_eq!(
            route(LinkKind::Sf, a, before, 32.0, 20.0, 8.0),
            [(0.0, 16.0), (-192.0, 16.0), (-192.0, 80.0), (-200.0, 80.0)]
        );
    }

    #[test]
    fn segments_measure_their_distance() {
        assert_eq!(distance((5.0, 3.0), (0.0, 0.0), (10.0, 0.0)), 3.0);
        assert_eq!(distance((-4.0, 3.0), (0.0, 0.0), (10.0, 0.0)), 5.0);
    }
}
