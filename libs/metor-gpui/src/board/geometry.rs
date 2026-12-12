//! The board's layout arithmetic: where columns, lanes and cards sit, which cards are in view,
//! and which slot a pointer is over.
//!
//! Every card has one height, so a card's place is arithmetic rather than measurement, and all
//! of this is pure: it is tested without a window. Lengths are on-screen pixels as `f32`, already
//! multiplied by the view's [`ui_scale`](crate::ui_scale).

use std::ops::Range;

/// The width of an unfolded column, in unscaled pixels, unless the delegate says otherwise.
pub const COLUMN_WIDTH: f32 = 300.0;
/// The width of a folded column's rail.
pub const RAIL_WIDTH: f32 = 36.0;
/// The height of the column headers and of a lane's band.
pub const HEADER_HEIGHT: f32 = 36.0;
/// The space between a card and its column's edges, and above the first card in a cell.
pub const GUTTER: f32 = 4.0;
/// The space between two cards in a cell.
pub const CARD_GAP: f32 = 8.0;
/// How far past the viewport cards are built, so they don't pop in while scrolling.
pub const OVERDRAW: f32 = 200.0;
/// The thickness of the insertion line a drag draws.
pub const LINE_WIDTH: f32 = 2.0;

/// The sizes a board lays out with, scaled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub column: f32,
    pub rail: f32,
    pub header: f32,
    pub gutter: f32,
    pub gap: f32,
    pub card: f32,
}

impl Metrics {
    /// The metrics for unscaled `column` width and `card` height at `scale`.
    pub fn new(column: f32, card: f32, scale: f32) -> Self {
        Self {
            column: column * scale,
            rail: RAIL_WIDTH * scale,
            header: HEADER_HEIGHT * scale,
            gutter: GUTTER * scale,
            gap: CARD_GAP * scale,
            card: card * scale,
        }
    }

    /// The distance from one card's top to the next's.
    pub fn pitch(&self) -> f32 {
        self.card + self.gap
    }

    /// The width of a card: the column less a gutter each side.
    pub fn card_width(&self) -> f32 {
        (self.column - 2.0 * self.gutter).max(0.0)
    }

    /// The top of card `ix` in a cell whose prefix is `prefix` tall, from the cell's top.
    pub fn card_top(&self, prefix: f32, ix: usize) -> f32 {
        self.gutter + prefix + ix as f32 * self.pitch()
    }

    /// The height of a cell holding `len` cards under a prefix `prefix` tall.
    pub fn cell_height(&self, prefix: f32, len: usize) -> f32 {
        let cards = match len {
            0 => 0.0,
            n => n as f32 * self.pitch() - self.gap,
        };
        2.0 * self.gutter + prefix + cards
    }

    /// The height of a lane's cells: its tallest cell, and at least room for one card, so an
    /// empty lane still takes a drop.
    pub fn lane_height(&self, cells: impl IntoIterator<Item = (f32, usize)>) -> f32 {
        cells
            .into_iter()
            .map(|(prefix, len)| self.cell_height(prefix, len))
            .fold(self.cell_height(0.0, 1), f32::max)
    }

    /// Where the insertion line for full slot `slot` is drawn, from the cell's top: centred in
    /// the gap above card `slot`, or under the last card when `slot` is the end.
    pub fn line_top(&self, prefix: f32, slot: usize) -> f32 {
        let gap = if slot == 0 { self.gutter } else { self.gap };
        (self.card_top(prefix, slot) - (gap + LINE_WIDTH) / 2.0).max(0.0)
    }
}

/// The columns' horizontal extents, left to right.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Columns {
    /// Each column's left edge.
    pub left: Vec<f32>,
    pub width: Vec<f32>,
    pub folded: Vec<bool>,
}

impl Columns {
    /// Lays out columns folded as `folded`, unfolded ones `m.column` wide and rails `m.rail`.
    pub fn new(folded: Vec<bool>, m: &Metrics) -> Self {
        let mut left = Vec::with_capacity(folded.len());
        let mut width = Vec::with_capacity(folded.len());
        let mut x = 0.0;
        for &f in &folded {
            let w = if f { m.rail } else { m.column };
            left.push(x);
            width.push(w);
            x += w;
        }
        Self {
            left,
            width,
            folded,
        }
    }

    pub fn len(&self) -> usize {
        self.left.len()
    }

    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    /// The width of every column together.
    pub fn total(&self) -> f32 {
        self.left
            .last()
            .zip(self.width.last())
            .map_or(0.0, |(l, w)| l + w)
    }

    /// The column under `x`, measured from the first column's left edge.
    pub fn at(&self, x: f32) -> Option<usize> {
        if x < 0.0 || x >= self.total() {
            return None;
        }
        Some(self.left.partition_point(|&l| l <= x) - 1)
    }

    /// The columns that reach into `left..right`.
    pub fn visible(&self, left: f32, right: f32) -> Range<usize> {
        let start = self
            .left
            .iter()
            .zip(&self.width)
            .position(|(l, w)| l + w > left)
            .unwrap_or(self.len());
        let end = self.left.partition_point(|&l| l < right).max(start);
        start..end
    }
}

/// The lanes' vertical extents, top to bottom: each a band over its cells.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lanes {
    /// Each lane's band's top.
    pub top: Vec<f32>,
    /// Each lane's cells' height under its band; 0 when the lane is folded.
    pub cells: Vec<f32>,
    /// The band's height.
    pub band: f32,
}

impl Lanes {
    /// Lays out lanes whose cells are `cells` tall, under bands `band` tall.
    pub fn new(cells: Vec<f32>, band: f32) -> Self {
        let mut top = Vec::with_capacity(cells.len());
        let mut y = 0.0;
        for &h in &cells {
            top.push(y);
            y += band + h;
        }
        Self { top, cells, band }
    }

    pub fn len(&self) -> usize {
        self.top.len()
    }

    pub fn is_empty(&self) -> bool {
        self.top.is_empty()
    }

    /// The height of every lane together.
    pub fn total(&self) -> f32 {
        self.top
            .last()
            .zip(self.cells.last())
            .map_or(0.0, |(t, h)| t + self.band + h)
    }

    /// The top of lane `lane`'s cells.
    pub fn cells_top(&self, lane: usize) -> f32 {
        self.top[lane] + self.band
    }

    /// The lane under `y`, band or cells, measured from the first lane's top.
    pub fn at(&self, y: f32) -> Option<usize> {
        if y < 0.0 || y >= self.total() {
            return None;
        }
        Some(self.top.partition_point(|&t| t <= y) - 1)
    }

    /// The lanes that reach into `top..bottom`.
    pub fn visible(&self, top: f32, bottom: f32) -> Range<usize> {
        let start = (0..self.len())
            .find(|&l| self.cells_top(l) + self.cells[l] > top)
            .unwrap_or(self.len());
        let end = self.top.partition_point(|&t| t < bottom).max(start);
        start..end
    }
}

/// The cards of a stack of `len` whose first card's top is at `first` that reach into
/// `view`, in the same coordinates.
pub fn visible_cards(first: f32, len: usize, pitch: f32, view: Range<f32>) -> Range<usize> {
    if len == 0 || pitch <= 0.0 || view.end <= first {
        return 0..0;
    }
    let start = ((view.start - first) / pitch).floor().max(0.0) as usize;
    let end = ((view.end - first) / pitch).floor() as usize + 1;
    start.min(len)..end.min(len)
}

/// The full slot under `y`, measured from the first card's top, in a stack of `len` cards: the
/// number of cards whose middle is above `y`. Slot 0 is before the first card and `len` after
/// the last.
pub fn slot_at(y: f32, len: usize, m: &Metrics) -> usize {
    let past = y - m.card / 2.0;
    if past <= 0.0 {
        return 0;
    }
    ((past / m.pitch()).ceil() as usize).min(len)
}

/// Full slot `full` counted without the dragged cards: how many of the cards before it are not
/// being dragged. `dragged` says, for each card in order, whether it is.
pub fn slot_without(full: usize, dragged: impl IntoIterator<Item = bool>) -> usize {
    dragged.into_iter().take(full).filter(|d| !d).count()
}

/// The scroll position, from the top, that shows `item` within a viewport `view` tall now
/// scrolled to `scroll`: unchanged when it is already in full view, else the least movement
/// that brings it in, its top first when it is taller than the viewport.
pub fn reveal(scroll: f32, view: f32, item: Range<f32>) -> f32 {
    if item.start < scroll || item.end - item.start > view {
        item.start
    } else if item.end > scroll + view {
        item.end - view
    } else {
        scroll
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Metrics {
        // Cards 100 tall: a pitch of 108, the first card's top 4 below the cell's.
        Metrics::new(COLUMN_WIDTH, 100.0, 1.0)
    }

    #[test]
    fn cards_sit_a_pitch_apart_under_the_prefix() {
        let m = metrics();
        assert_eq!(m.card_top(0.0, 0), 4.0);
        assert_eq!(m.card_top(0.0, 3), 4.0 + 3.0 * 108.0);
        assert_eq!(m.card_top(30.0, 1), 4.0 + 30.0 + 108.0);
        assert_eq!(m.card_width(), 292.0);
        assert_eq!(m.cell_height(0.0, 0), 8.0);
        assert_eq!(m.cell_height(0.0, 2), 8.0 + 208.0);
        assert_eq!(m.cell_height(20.0, 1), 8.0 + 20.0 + 100.0);
    }

    #[test]
    fn a_lane_is_its_tallest_cell_and_never_shorter_than_one_card() {
        let m = metrics();
        assert_eq!(m.lane_height([(0.0, 0), (0.0, 0)]), m.cell_height(0.0, 1));
        assert_eq!(m.lane_height([(0.0, 1), (0.0, 4)]), m.cell_height(0.0, 4));
        assert_eq!(m.lane_height([(50.0, 3), (0.0, 3)]), m.cell_height(50.0, 3));
    }

    #[test]
    fn the_slot_flips_at_each_cards_middle() {
        let m = metrics();
        // Above the first card's middle, and above the cell entirely.
        assert_eq!(slot_at(-20.0, 5, &m), 0);
        assert_eq!(slot_at(49.0, 5, &m), 0);
        // Past card 0's middle but above card 1's.
        assert_eq!(slot_at(51.0, 5, &m), 1);
        assert_eq!(slot_at(108.0 + 49.0, 5, &m), 1);
        assert_eq!(slot_at(108.0 + 51.0, 5, &m), 2);
        // In the gap between cards 1 and 2, the slot is between them.
        assert_eq!(slot_at(2.0 * 108.0 - 4.0, 5, &m), 2);
        // Below the last card, and far below.
        assert_eq!(slot_at(4.0 * 108.0 + 51.0, 5, &m), 5);
        assert_eq!(slot_at(10_000.0, 5, &m), 5);
        assert_eq!(slot_at(500.0, 0, &m), 0);
    }

    #[test]
    fn slots_are_counted_without_the_dragged_cards() {
        // Cards a, B, c, D, e with B and D dragged.
        let dragged = [false, true, false, true, false];
        assert_eq!(slot_without(0, dragged), 0);
        // Either side of B is the same slot: after a.
        assert_eq!(slot_without(1, dragged), 1);
        assert_eq!(slot_without(2, dragged), 1);
        assert_eq!(slot_without(3, dragged), 2);
        assert_eq!(slot_without(4, dragged), 2);
        assert_eq!(slot_without(5, dragged), 3);
    }

    #[test]
    fn the_insertion_line_sits_in_the_gap_above_its_card() {
        let m = metrics();
        // Centred in the 4px gutter above the first card: 4 - 3 = 1.
        assert_eq!(m.line_top(0.0, 0), 1.0);
        // Centred in the 8px gap above card 2: 4 + 216 - 5.
        assert_eq!(m.line_top(0.0, 2), 215.0);
        // The end slot of three cards sits in the gap a fourth card would have above it.
        assert_eq!(m.line_top(0.0, 3), 4.0 + 324.0 - 5.0);
    }

    #[test]
    fn only_cards_in_view_are_built() {
        let pitch = 108.0;
        // A viewport 500 tall at the top of 10,000 cards.
        assert_eq!(visible_cards(4.0, 10_000, pitch, 0.0..500.0), 0..5);
        // Scrolled a long way down, with an overdraw margin either side.
        let r = visible_cards(4.0, 10_000, pitch, 54_000.0 - 200.0..54_500.0 + 200.0);
        assert_eq!(r, 498..507);
        assert!(r.len() < 12);
        // Past the end, and before the first card.
        assert_eq!(visible_cards(4.0, 10, pitch, 5_000.0..5_500.0), 10..10);
        assert_eq!(visible_cards(400.0, 10, pitch, 0.0..300.0), 0..0);
        assert_eq!(visible_cards(4.0, 0, pitch, 0.0..300.0), 0..0);
    }

    #[test]
    fn columns_and_rails_are_found_by_x() {
        let m = metrics();
        let cols = Columns::new(vec![false, true, false, false], &m);
        assert_eq!(cols.left, vec![0.0, 300.0, 336.0, 636.0]);
        assert_eq!(cols.total(), 936.0);
        assert_eq!(cols.at(-1.0), None);
        assert_eq!(cols.at(0.0), Some(0));
        assert_eq!(cols.at(299.0), Some(0));
        assert_eq!(cols.at(300.0), Some(1));
        assert_eq!(cols.at(340.0), Some(2));
        assert_eq!(cols.at(935.0), Some(3));
        assert_eq!(cols.at(936.0), None);
        assert_eq!(cols.visible(0.0, 320.0), 0..2);
        assert_eq!(cols.visible(310.0, 700.0), 1..4);
        assert_eq!(cols.visible(650.0, 2000.0), 3..4);
        assert_eq!(cols.visible(2000.0, 3000.0), 4..4);
    }

    #[test]
    fn lanes_are_found_by_y_band_or_cells() {
        // Three lanes, the second folded, under bands 36 tall.
        let lanes = Lanes::new(vec![200.0, 0.0, 100.0], 36.0);
        assert_eq!(lanes.top, vec![0.0, 236.0, 272.0]);
        assert_eq!(lanes.total(), 408.0);
        assert_eq!(lanes.cells_top(2), 308.0);
        assert_eq!(lanes.at(10.0), Some(0));
        assert_eq!(lanes.at(235.0), Some(0));
        assert_eq!(lanes.at(250.0), Some(1));
        assert_eq!(lanes.at(300.0), Some(2));
        assert_eq!(lanes.at(408.0), None);
        assert_eq!(lanes.visible(0.0, 100.0), 0..1);
        assert_eq!(lanes.visible(240.0, 280.0), 1..3);
        assert_eq!(lanes.visible(400.0, 900.0), 2..3);
    }

    #[test]
    fn reveal_moves_as_little_as_it_can() {
        // Already in view.
        assert_eq!(reveal(100.0, 500.0, 200.0..300.0), 100.0);
        // Above: its top comes to the viewport's top.
        assert_eq!(reveal(400.0, 500.0, 200.0..300.0), 200.0);
        // Below: its bottom comes to the viewport's bottom.
        assert_eq!(reveal(0.0, 500.0, 600.0..700.0), 200.0);
        // Taller than the viewport: its top shows.
        assert_eq!(reveal(0.0, 50.0, 600.0..700.0), 600.0);
    }
}
