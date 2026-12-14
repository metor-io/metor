//! The diff's pure core: how the host's rows become the list's slots in each layout, what a
//! change to the rows changes in the list, which file header sticks, and how a line's tokens,
//! changed words and find matches become styled runs.

use std::collections::HashMap;
use std::ops::Range;

use crate::Token;

use super::{DiffMode, DiffRow, FindMatch, LineKind, Side};

/// One item of the list: a row drawn across the whole width, or a line pair of the split
/// layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// A row across the width: a file header, a notice, a fold, a block, or a line in the
    /// unified layout.
    Row(usize),
    /// The split layout's two sides. A context line is the same row on both; a removed line
    /// pairs with the added line in the same place of its change, and the side with fewer
    /// lines is left empty.
    Pair {
        left: Option<usize>,
        right: Option<usize>,
    },
}

impl Slot {
    /// The rows the slot draws, left first.
    pub fn rows(self) -> impl Iterator<Item = usize> {
        let (a, b) = match self {
            Slot::Row(row) => (Some(row), None),
            Slot::Pair { left, right } if left == right => (left, None),
            Slot::Pair { left, right } => (left, right),
        };
        a.into_iter().chain(b)
    }

    /// The row on `side`, or the slot's row when it spans both.
    pub fn row_on(self, side: Side) -> Option<usize> {
        match (self, side) {
            (Slot::Row(row), _) => Some(row),
            (Slot::Pair { left, .. }, Side::Left) => left,
            (Slot::Pair { right, .. }, Side::Right) => right,
        }
    }

    /// Shifted `by` rows, for comparing slots after a splice.
    fn shifted(self, by: isize) -> Self {
        let shift = |row: usize| (row as isize + by) as usize;
        match self {
            Slot::Row(row) => Slot::Row(shift(row)),
            Slot::Pair { left, right } => Slot::Pair {
                left: left.map(shift),
                right: right.map(shift),
            },
        }
    }
}

/// What a file's lines need laid out: the widest line number and the longest line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileMetrics {
    /// Digits in the largest line number, so the gutter fits it.
    pub digits: u32,
    /// Characters in the longest line, which bounds the file's sideways scroll.
    pub widest: usize,
}

/// Marks a slot before the first file header.
const NO_FILE: u32 = u32::MAX;

/// The rows as the list lays them out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub slots: Vec<Slot>,
    /// The slot of each row.
    pub slot_of: Vec<u32>,
    /// The row of each slot's file header, or [`NO_FILE`].
    file_of: Vec<u32>,
    /// The slots of file headers, ascending.
    pub headers: Vec<u32>,
    /// Each file's metrics, by the row of its header. Rows before the first header count as
    /// a file of their own, under `usize::MAX`.
    pub files: HashMap<usize, FileMetrics>,
}

impl Layout {
    /// Lays out `count` rows, read with `row`, in `mode`.
    pub fn new<'a>(count: usize, row: impl Fn(usize) -> &'a DiffRow, mode: DiffMode) -> Self {
        let mut layout = Self {
            slots: Vec::with_capacity(count),
            slot_of: vec![0; count],
            file_of: Vec::with_capacity(count),
            headers: Vec::new(),
            files: HashMap::new(),
        };
        let mut file = NO_FILE;
        let mut metrics = FileMetrics::default();
        // The split layout's pending change: removed rows, then added rows.
        let mut removed: Vec<usize> = Vec::new();
        let mut added: Vec<usize> = Vec::new();
        for ix in 0..count {
            let current = row(ix);
            if let DiffRow::Line(line) = current {
                let number = line.old.max(line.new).unwrap_or(0);
                metrics.digits = metrics.digits.max(digits(number));
                metrics.widest = metrics.widest.max(line.text.chars().count());
            }
            match (mode, current) {
                (DiffMode::Split, DiffRow::Line(line)) => match line.kind {
                    LineKind::Removed if added.is_empty() => removed.push(ix),
                    LineKind::Removed => {
                        layout.flush(&mut removed, &mut added, file);
                        removed.push(ix);
                    }
                    LineKind::Added => added.push(ix),
                    LineKind::Context => {
                        layout.flush(&mut removed, &mut added, file);
                        layout.push(
                            Slot::Pair {
                                left: Some(ix),
                                right: Some(ix),
                            },
                            file,
                        );
                    }
                },
                (_, DiffRow::File(_)) => {
                    layout.flush(&mut removed, &mut added, file);
                    layout.files.insert(file_key(file), metrics);
                    metrics = FileMetrics::default();
                    file = ix as u32;
                    layout.headers.push(layout.slots.len() as u32);
                    layout.push(Slot::Row(ix), file);
                }
                _ => {
                    layout.flush(&mut removed, &mut added, file);
                    layout.push(Slot::Row(ix), file);
                }
            }
        }
        layout.flush(&mut removed, &mut added, file);
        layout.files.insert(file_key(file), metrics);
        layout
    }

    fn push(&mut self, slot: Slot, file: u32) {
        let at = self.slots.len() as u32;
        for row in slot.rows() {
            self.slot_of[row] = at;
        }
        self.slots.push(slot);
        self.file_of.push(file);
    }

    /// Pairs a change's removed rows with its added rows, in order.
    fn flush(&mut self, removed: &mut Vec<usize>, added: &mut Vec<usize>, file: u32) {
        for ix in 0..removed.len().max(added.len()) {
            let slot = Slot::Pair {
                left: removed.get(ix).copied(),
                right: added.get(ix).copied(),
            };
            self.push(slot, file);
        }
        removed.clear();
        added.clear();
    }

    /// The row of the file header `slot` is under.
    pub fn file_of(&self, slot: usize) -> Option<usize> {
        self.file_of
            .get(slot)
            .filter(|f| **f != NO_FILE)
            .map(|f| *f as usize)
    }

    /// The metrics of the file `slot` is in.
    pub fn metrics(&self, slot: usize) -> FileMetrics {
        let key = self.file_of(slot).unwrap_or(usize::MAX);
        self.files.get(&key).copied().unwrap_or_default()
    }

    /// The first header slot after `slot`.
    pub fn next_header(&self, slot: usize) -> Option<usize> {
        let at = self.headers.partition_point(|h| *h as usize <= slot);
        self.headers.get(at).map(|h| *h as usize)
    }

    /// Which slots a splice of the rows changed: `old`'s slots in the returned range were
    /// replaced by the returned count of `new`'s. `rows` is the old rows replaced, and `added`
    /// how many rows replaced them. Slots before the change and after it, shifted, are kept,
    /// so the list keeps their measured heights.
    pub fn changed(
        old: &Self,
        new: &Self,
        rows: Range<usize>,
        added: usize,
    ) -> (Range<usize>, usize) {
        let before = |slot: &Slot| slot.rows().all(|r| r < rows.start);
        let prefix = old
            .slots
            .iter()
            .zip(&new.slots)
            .take_while(|(a, b)| a == b && before(a))
            .count();
        let shift = added as isize - rows.len() as isize;
        let room = old.slots.len().min(new.slots.len()) - prefix;
        let suffix = old
            .slots
            .iter()
            .rev()
            .zip(new.slots.iter().rev())
            .take(room)
            .take_while(|(a, b)| a.rows().all(|r| r >= rows.end) && a.shifted(shift) == **b)
            .count();
        (
            prefix..old.slots.len() - suffix,
            new.slots.len() - suffix - prefix,
        )
    }

    /// The slot `by` slots from `row`'s that has a row, preferring the one on `side`, and the
    /// side it is on. Stops at the ends.
    pub fn step(&self, row: usize, side: Side, by: isize) -> Option<(usize, Side)> {
        let from = *self.slot_of.get(row)? as isize;
        let to = (from + by).clamp(0, self.slots.len() as isize - 1) as usize;
        let slot = self.slots[to];
        let other = match side {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        slot.row_on(side)
            .map(|r| (r, side))
            .or_else(|| slot.row_on(other).map(|r| (r, other)))
    }
}

/// The key of a file in [`Layout::files`].
fn file_key(file: u32) -> usize {
    match file {
        NO_FILE => usize::MAX,
        file => file as usize,
    }
}

/// Decimal digits in `n`, at least one.
fn digits(n: u32) -> u32 {
    n.checked_ilog10().unwrap_or(0) + 1
}

/// Where the sticky file header sits: the header's row, and how far it is pushed up by the
/// next file's header coming in under it (zero or less).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sticky {
    pub header: usize,
    pub y: f32,
}

impl Sticky {
    /// The sticky header for a list scrolled to `top` slot, `offset` pixels into it, with the
    /// next file's header `next_top` pixels below the list's top when it is laid out.
    ///
    /// No header sticks above the first file, or while a header sits at the top in its own
    /// place.
    pub fn new(
        layout: &Layout,
        top: usize,
        offset: f32,
        next_top: impl FnOnce(usize) -> Option<f32>,
        height: f32,
    ) -> Option<Self> {
        let header = layout.file_of(top)?;
        if layout.slot_of[header] as usize == top && offset <= 0.0 {
            return None;
        }
        let y = layout
            .next_header(top)
            .and_then(next_top)
            .map_or(0.0, |t| (t - height).min(0.0));
        Some(Self { header, y })
    }
}

/// How a run of a line's text is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunStyle {
    pub token: Option<Token>,
    /// Inside a changed word.
    pub word: bool,
    /// Inside a find match, and whether it is the current one.
    pub find: Option<bool>,
}

/// The styled runs of a line `len` bytes long from its tokens, changed words and find matches,
/// each sorted. The runs are sorted and disjoint and leave out plain text. `current` is the
/// current match's range, when it is on this line.
pub fn runs(
    len: usize,
    tokens: &[(Range<usize>, Token)],
    words: &[Range<usize>],
    finds: &[Range<usize>],
    current: Option<Range<usize>>,
) -> Vec<(Range<usize>, RunStyle)> {
    let clamp = |r: &Range<usize>| r.start.min(len)..r.end.min(len);
    let mut cuts: Vec<usize> = tokens
        .iter()
        .map(|(r, _)| clamp(r))
        .chain(words.iter().map(clamp))
        .chain(finds.iter().map(clamp))
        .flat_map(|r| [r.start, r.end])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let inside = |ranges: &[Range<usize>], at: usize| {
        let ix = ranges.partition_point(|r| r.end <= at);
        ranges.get(ix).is_some_and(|r| r.start <= at)
    };
    let mut out: Vec<(Range<usize>, RunStyle)> = Vec::new();
    for pair in cuts.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start == end {
            continue;
        }
        let at = tokens.partition_point(|(r, _)| r.end <= start);
        let token = tokens
            .get(at)
            .filter(|(r, _)| r.start <= start)
            .map(|(_, t)| *t);
        let style = RunStyle {
            token,
            word: inside(words, start),
            find: inside(finds, start).then(|| {
                current
                    .as_ref()
                    .is_some_and(|c| c.start <= start && start < c.end)
            }),
        };
        if style == RunStyle::default() {
            continue;
        }
        match out.last_mut() {
            Some((r, s)) if r.end == start && *s == style => r.end = end,
            _ => out.push((start..end, style)),
        }
    }
    out
}

/// The matches on `row`, from matches sorted by row.
pub fn finds_on(finds: &[FindMatch], row: usize) -> &[FindMatch] {
    let start = finds.partition_point(|f| f.row < row);
    let end = start + finds[start..].partition_point(|f| f.row == row);
    &finds[start..end]
}
