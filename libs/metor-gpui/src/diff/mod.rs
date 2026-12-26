//! A virtualized diff: files' headers, notices, folds of hidden context, lines and blocks the
//! host draws, such as comment threads, in a unified or a split layout.
//!
//! The view draws rows; it never computes a diff. A [`DiffDelegate`] holds the rows as plain
//! data ([`DiffRow`]), each line with its numbers, its kind, its text, its syntax tokens and its
//! changed words. The same rows lay out as one column or as two sides, so switching layouts
//! recomputes nothing but the pairing of removed and added lines.
//!
//! Rows live in gpui's variable-height [`list`](gpui::list): only the rows in view are built
//! and laid out, so a diff of a hundred thousand lines scrolls as fast as one of a hundred.
//! When the host changes rows, such as folding a file or opening a composer, it tells the view
//! with [`DiffView::splice`], which keeps the measured heights of everything else.
//!
//! The header of the file at the top sticks, pushed up by the next one. Lines don't wrap
//! unless asked: a file's lines scroll sideways together, and in the split layout each side
//! scrolls on its own. A cursor in the gutter moves with the arrow keys and extends with
//! shift, and the numbers take clicks and drags; the view reports the selection in
//! [`DiffEvent::Selection`].

mod layout;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Axis, Context, Div, ElementId, EventEmitter, FocusHandle, Focusable,
    HighlightStyle, Hsla, KeyDownEvent, ListAlignment, ListOffset, ListState, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, Render, ScrollEvent, SharedString, Stateful,
    StyledText, Window, canvas, div, list, point, prelude::*, px,
};
use smallvec::SmallVec;

pub use layout::{FileMetrics, Layout, RunStyle, Slot, Sticky};

use crate::markdown::syntax::Spans;
use crate::row::PILL_RADIUS;
use crate::{CONTROL_RADIUS, Icon, Scrollbar, ScrollbarEvent, Theme, theme, ui_px};

/// A file header's height.
pub const HEADER_HEIGHT: f32 = 32.0;
/// A notice's height.
pub const NOTICE_HEIGHT: f32 = 32.0;
/// A fold's height.
pub const FOLD_HEIGHT: f32 = 24.0;
/// A line's height, unwrapped.
pub const LINE_HEIGHT: f32 = 20.0;

/// Code's text size: the label size.
const TEXT: f32 = 12.0;
/// Counts and tags.
const SMALL: f32 = 11.0;
/// The bundled monospace font's advance as a share of its size, for widths measured before
/// any text is shaped.
const MONO_ADVANCE: f32 = 0.6;
/// Padding either side of a gutter's numbers.
const NUMBER_PAD: f32 = 8.0;
/// The sign column's width.
const SIGN_WIDTH: f32 = 16.0;
/// Space kept after a file's longest line when it scrolls sideways.
const END_PAD: f32 = 32.0;
/// How far past the viewport rows are built.
const OVERDRAW: f32 = 400.0;
/// The hover group of a line, which shows its comment button.
const LINE_GROUP: &str = "diff-line";

/// Which side of a diff a line or block belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Side {
    /// The old file.
    Left,
    /// The new file.
    #[default]
    Right,
}

/// How a diff is laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiffMode {
    /// One column: removed lines above the added lines that replace them.
    #[default]
    Unified,
    /// The old file on the left and the new on the right, changed lines side by side.
    Split,
}

/// What a file's change is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileStatus {
    Added,
    #[default]
    Modified,
    Removed,
    Renamed,
    Copied,
}

impl FileStatus {
    /// The letter a header and a file tree show.
    pub fn letter(self) -> &'static str {
        match self {
            FileStatus::Added => "A",
            FileStatus::Modified => "M",
            FileStatus::Removed => "D",
            FileStatus::Renamed => "R",
            FileStatus::Copied => "C",
        }
    }

    /// The letter's color.
    pub fn color(self, theme: &Theme) -> Hsla {
        let syntax = theme.syntax_colors();
        match self {
            FileStatus::Added => syntax.inserted,
            FileStatus::Removed => syntax.deleted,
            FileStatus::Modified => theme.text_secondary,
            FileStatus::Renamed | FileStatus::Copied => theme.diff_colors().moved,
        }
    }
}

/// A file's header, which starts its rows and sticks while they are in view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileHeader {
    pub path: SharedString,
    /// The path before a rename or copy, drawn as `old → new`.
    pub old_path: Option<SharedString>,
    pub status: FileStatus,
    /// A short tag after the status, such as `generated` or `binary`.
    pub tag: Option<SharedString>,
    pub additions: u32,
    pub deletions: u32,
    /// Whether the host has folded the file to its header. The chevron shows it; the host
    /// leaves the file's rows out.
    pub folded: bool,
}

/// A row of text in place of lines, such as "Binary file not shown", maybe with an action
/// such as "Load diff".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    pub text: SharedString,
    /// A button after the text; a click is [`DiffEvent::Action`].
    pub action: Option<SharedString>,
}

/// Context left out between hunks, which expands on click.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fold {
    /// How many lines are hidden.
    pub hidden: u32,
    /// Whether it can expand upward, showing the lines above the next hunk.
    pub up: bool,
    /// Whether it can expand downward, showing the lines after the previous hunk.
    pub down: bool,
    /// The scope the next hunk is in, such as `impl ChangesView`, drawn at the right.
    pub scope: Option<SharedString>,
}

/// Which way a fold expands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Expand {
    Up,
    Down,
    All,
}

/// What a line is in the change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// Unchanged, on both sides.
    #[default]
    Context,
    /// Only in the new file.
    Added,
    /// Only in the old file.
    Removed,
}

/// A line of a block of code that moved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MoveMark {
    /// What the block's first line says, such as "moved from line 400". A click on it is
    /// [`DiffEvent::Moved`].
    pub label: Option<SharedString>,
}

/// One line of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiffLine {
    pub kind: LineKind,
    /// The line's number in the old file; none for an added line.
    pub old: Option<u32>,
    /// The line's number in the new file; none for a removed line.
    pub new: Option<u32>,
    /// The text, without its line ending. Tabs should be expanded by the host.
    pub text: SharedString,
    /// Syntax tokens, sorted and disjoint, as [`Token::lines`](crate::Token::lines) gives
    /// them. Empty draws plain.
    pub tokens: Spans,
    /// Byte ranges of the words that changed, sorted, drawn stronger than the line.
    pub changed: SmallVec<[Range<usize>; 2]>,
    /// Part of a moved block: drawn dimmed, with a bar in the move color.
    pub moved: Option<MoveMark>,
    /// Changed by a rebase rather than its author: drawn with the neutral hatch.
    pub rebase: bool,
    /// Whether a comment can start here: the hovered line shows a `+`.
    pub commentable: bool,
}

impl DiffLine {
    /// A line of `kind` reading `text`.
    pub fn new(
        kind: LineKind,
        old: Option<u32>,
        new: Option<u32>,
        text: impl Into<SharedString>,
    ) -> Self {
        Self {
            kind,
            old,
            new,
            text: text.into(),
            tokens: Rc::from([]),
            ..Self::default()
        }
    }
}

/// One row of a diff.
#[derive(Clone, Debug, PartialEq)]
pub enum DiffRow {
    File(FileHeader),
    Notice(Notice),
    Fold(Fold),
    Line(DiffLine),
    /// A row the host draws with [`DiffDelegate::render_block`], such as a comment thread or
    /// a composer, measured when it comes into view. In the split layout it spans both sides,
    /// marked on the left when it belongs to the old file.
    Block {
        side: Option<Side>,
    },
}

/// A find match: bytes of a line's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub row: usize,
    pub range: Range<usize>,
}

/// The cursor and the rows selected from it: `anchor` stays where a selection started and
/// `head` moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffSelection {
    pub anchor: usize,
    pub head: usize,
}

impl DiffSelection {
    /// A cursor on `row`, selecting it alone.
    pub fn at(row: usize) -> Self {
        Self {
            anchor: row,
            head: row,
        }
    }

    /// The rows selected, in order.
    pub fn rows(self) -> RangeInclusive<usize> {
        self.anchor.min(self.head)..=self.anchor.max(self.head)
    }
}

/// What a [`DiffView`] tells its host.
#[derive(Clone, Debug, PartialEq)]
pub enum DiffEvent {
    /// The header of the file at `row` was clicked, to fold or unfold it.
    ToggleFile { row: usize },
    /// The header at `row` was right-clicked at `position`, in window coordinates.
    FileMenu { row: usize, position: Point<Pixels> },
    /// The fold at `row` was asked to expand.
    Expand { row: usize, direction: Expand },
    /// The action of the notice at `row` was clicked.
    Action { row: usize },
    /// The move label of the line at `row` was clicked.
    Moved { row: usize },
    /// The cursor moved or the selection changed.
    Selection(Option<DiffSelection>),
    /// The `+` of a commentable line was clicked: comment on `rows`, the selection when the
    /// line is in it.
    Comment { rows: RangeInclusive<usize> },
    /// The file at the top of the view changed: the row of its header.
    TopFile(Option<usize>),
}

/// The rows behind a [`DiffView`].
pub trait DiffDelegate: Sized + 'static {
    fn rows_count(&self) -> usize;

    /// Row `ix`. It is read for every row when the layout is built and for the rows in view
    /// each frame, so it should be one the delegate keeps rather than one it builds.
    fn row(&self, ix: usize) -> &DiffRow;

    /// The element of the [`DiffRow::Block`] at `ix`, as wide as the view.
    fn render_block(
        &mut self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<DiffView<Self>>,
    ) -> AnyElement {
        div().into_any_element()
    }

    /// What ends the header of the file at `ix`, such as a "Viewed" box, a thread count and a
    /// `⋯` menu. Its clicks should stop propagating, so the file doesn't fold.
    fn render_header_end(
        &mut self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<DiffView<Self>>,
    ) -> Option<AnyElement> {
        None
    }

    /// A key pressed while the view has focus, before the view's own keys (the arrows, with
    /// shift to extend). Return `true` to take it.
    fn key(
        &mut self,
        _event: &KeyDownEvent,
        _window: &mut Window,
        _cx: &mut Context<DiffView<Self>>,
    ) -> bool {
        false
    }
}

/// The virtualized diff. See the [module docs](self).
pub struct DiffView<D: DiffDelegate> {
    delegate: D,
    mode: DiffMode,
    wrap: bool,
    layout: Layout,
    /// The list's items, one per slot.
    list: ListState,
    focus: FocusHandle,
    selection: Option<DiffSelection>,
    /// The side the cursor is on, so it stays there moving through the split layout.
    side: Side,
    /// Whether keys moved the cursor last, which shows it.
    lit: bool,
    /// A drag down the numbers is under way.
    dragging: bool,
    finds: Vec<FindMatch>,
    current_find: Option<usize>,
    /// Each file's sideways scroll, by path and side.
    scroll_x: HashMap<(SharedString, Side), f32>,
    top_file: Option<usize>,
    /// The space kept clear under the last row.
    bottom_inset: Pixels,
}

impl<D: DiffDelegate> Focusable for DiffView<D> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<D: DiffDelegate> EventEmitter<DiffEvent> for DiffView<D> {}

impl<D: DiffDelegate> DiffView<D> {
    /// Keeps `inset` clear under the last row, so what floats over the diff's bottom edge
    /// covers nothing once it is scrolled to the end.
    pub fn set_bottom_inset(&mut self, inset: Pixels, cx: &mut Context<Self>) {
        if self.bottom_inset != inset {
            self.bottom_inset = inset;
            cx.notify();
        }
    }

    pub fn new(delegate: D, cx: &mut Context<Self>) -> Self {
        let mode = DiffMode::default();
        let layout = Self::lay_out(&delegate, mode);
        let list = ListState::new(0, ListAlignment::Top, px(OVERDRAW));
        list.reset_with_uniform_height(layout.slots.len(), px(LINE_HEIGHT));
        Self {
            delegate,
            mode,
            wrap: false,
            layout,
            list,
            focus: cx.focus_handle(),
            selection: None,
            side: Side::Right,
            lit: false,
            dragging: false,
            finds: Vec::new(),
            current_find: None,
            scroll_x: HashMap::new(),
            top_file: None,
            bottom_inset: px(0.0),
        }
    }

    fn lay_out(delegate: &D, mode: DiffMode) -> Layout {
        Layout::new(delegate.rows_count(), |ix| delegate.row(ix), mode)
    }

    pub fn delegate(&self) -> &D {
        &self.delegate
    }

    /// The delegate, to change its rows. Tell the view what changed with
    /// [`splice`](Self::splice) or [`reset`](Self::reset).
    pub fn delegate_mut(&mut self) -> &mut D {
        &mut self.delegate
    }

    /// The layout the rows are drawn in.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The rows `rows` of the old rows were replaced by `added` rows. Rows outside keep their
    /// measured heights and the scroll stays where it is.
    pub fn splice(&mut self, rows: Range<usize>, added: usize, cx: &mut Context<Self>) {
        let layout = Self::lay_out(&self.delegate, self.mode);
        let (old, count) = Layout::changed(&self.layout, &layout, rows.clone(), added);
        self.list.splice(old, count);
        // New rows have no height until drawn, so scrolling to a row past them would land at
        // the first; a line's height stands in, as it does after a reset.
        let _ = self.list.clone().with_uniform_item_height(px(LINE_HEIGHT));
        self.layout = layout;
        let shift = |row: usize| match row {
            r if r < rows.start => Some(r),
            r if r >= rows.end => Some(r + added - rows.len()),
            _ => None,
        };
        self.selection = self.selection.and_then(|s| {
            Some(DiffSelection {
                anchor: shift(s.anchor)?,
                head: shift(s.head)?,
            })
        });
        cx.notify();
    }

    /// Every row may have changed: lay out again and measure everything again. The scroll
    /// returns to the top.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.layout = Self::lay_out(&self.delegate, self.mode);
        self.list
            .reset_with_uniform_height(self.layout.slots.len(), px(LINE_HEIGHT));
        let count = self.delegate.rows_count();
        self.selection = self.selection.filter(|s| s.anchor.max(s.head) < count);
        cx.notify();
    }

    /// The block at `row` changed height, such as a thread that unfolded.
    pub fn remeasure(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(slot) = self.layout.slot_of.get(row) {
            let slot = *slot as usize;
            self.list.remeasure_items(slot..slot + 1);
            cx.notify();
        }
    }

    pub fn mode(&self) -> DiffMode {
        self.mode
    }

    /// Lays the rows out in `mode`, keeping the row at the top in view.
    pub fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if mode == self.mode {
            return;
        }
        let top = self.list.logical_scroll_top();
        let row = self
            .layout
            .slots
            .get(top.item_ix)
            .and_then(|s| s.rows().next());
        self.mode = mode;
        self.layout = Self::lay_out(&self.delegate, mode);
        self.list
            .reset_with_uniform_height(self.layout.slots.len(), px(LINE_HEIGHT));
        if let Some(row) = row {
            self.list.scroll_to(ListOffset {
                item_ix: self.layout.slot_of[row] as usize,
                offset_in_item: top.offset_in_item,
            });
        }
        cx.notify();
    }

    /// Whether long lines wrap rather than scroll sideways.
    pub fn set_wrap(&mut self, wrap: bool, cx: &mut Context<Self>) {
        if wrap != self.wrap {
            self.wrap = wrap;
            self.list.remeasure();
            cx.notify();
        }
    }

    /// Highlights `matches`, sorted by row and then by range, the one at `current` drawn
    /// stronger. Reveal the current one with [`reveal`](Self::reveal).
    pub fn set_find(
        &mut self,
        matches: Vec<FindMatch>,
        current: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.finds = matches;
        self.current_find = current.filter(|c| *c < self.finds.len());
        cx.notify();
    }

    /// Scrolls just enough to show `row`.
    pub fn reveal(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(slot) = self.layout.slot_of.get(row) {
            self.list.scroll_to_reveal_item(*slot as usize);
            cx.notify();
        }
    }

    /// Scrolls `row` to the top, under the sticky header unless it is a header.
    pub fn scroll_to(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.layout.slot_of.get(row).map(|s| *s as usize) else {
            return;
        };
        let under_header = !matches!(self.delegate.row(row), DiffRow::File(_))
            && self.layout.file_of(slot).is_some();
        self.list.scroll_to(ListOffset {
            item_ix: slot,
            offset_in_item: px(0.0),
        });
        // A negative offset into the slot would leave the list blank above it; scrolling back
        // walks into the rows before.
        if under_header {
            self.list.scroll_by(px(-HEADER_HEIGHT));
        }
        cx.notify();
    }

    pub fn selection(&self) -> Option<DiffSelection> {
        self.selection
    }

    /// Places the cursor, or clears it, without telling the host.
    pub fn set_selection(&mut self, selection: Option<DiffSelection>, cx: &mut Context<Self>) {
        self.selection = selection;
        cx.notify();
    }

    /// Places the cursor on `row` and shows it, as the arrow keys do, without telling the
    /// host: for a host's own keys that jump, such as to the next change.
    pub fn set_cursor(&mut self, row: usize, cx: &mut Context<Self>) {
        if row >= self.delegate.rows_count() {
            return;
        }
        self.lit = true;
        self.selection = Some(DiffSelection::at(row));
        self.reveal(row, cx);
    }

    /// Whether the cursor shows: keys moved it last.
    pub fn is_lit(&self) -> bool {
        self.lit && self.selection.is_some()
    }

    /// The header row of the file at the top of the view.
    pub fn top_file(&self) -> Option<usize> {
        self.top_file
    }

    /// The row at the top of the view: the first of its slot's, which a split pair may
    /// hold two of. For a host that checks where a jump landed.
    pub fn top_row(&self) -> Option<usize> {
        match *self.layout.slots.get(self.list.logical_scroll_top().item_ix)? {
            Slot::Row(row) => Some(row),
            Slot::Pair { left, right } => left.or(right),
        }
    }

    /// The text of the selected lines, one per line, without numbers or signs.
    pub fn selected_text(&self) -> Option<String> {
        let rows = self.selection?.rows();
        let lines: Vec<&str> = rows
            .filter_map(|r| match self.delegate.row(r) {
                DiffRow::Line(line) => Some(line.text.as_ref()),
                _ => None,
            })
            .collect();
        Some(lines.join("\n"))
    }

    /// Moves the cursor `by` rows, extending the selection when `extend`, and shows it.
    pub fn move_cursor(&mut self, by: isize, extend: bool, cx: &mut Context<Self>) {
        let count = self.delegate.rows_count();
        if count == 0 {
            return;
        }
        let next = match self.selection {
            None => {
                let top = self.list.logical_scroll_top().item_ix;
                self.layout.step(
                    self.layout
                        .slots
                        .get(top)
                        .and_then(|s| s.rows().next())
                        .unwrap_or(0),
                    self.side,
                    0,
                )
            }
            Some(s) => self.layout.step(s.head, self.side, by),
        };
        let Some((row, side)) = next else {
            return;
        };
        self.side = side;
        self.lit = true;
        let selection = match (self.selection, extend) {
            (Some(s), true) => DiffSelection {
                anchor: s.anchor,
                head: row,
            },
            _ => DiffSelection::at(row),
        };
        self.select(Some(selection), cx);
        self.reveal(row, cx);
    }

    fn select(&mut self, selection: Option<DiffSelection>, cx: &mut Context<Self>) {
        if selection != self.selection {
            self.selection = selection;
            cx.emit(DiffEvent::Selection(selection));
        }
        cx.notify();
    }

    fn selected(&self, row: usize) -> bool {
        self.selection.is_some_and(|s| s.rows().contains(&row))
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.delegate.key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "up" => self.move_cursor(-1, shift, cx),
            "down" => self.move_cursor(1, shift, cx),
            "escape" if self.selection.is_some() => {
                self.lit = false;
                self.select(None, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// A press on the numbers of `row`, on `side`.
    fn press(
        &mut self,
        row: usize,
        side: Side,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        self.side = side;
        self.lit = false;
        self.dragging = true;
        let selection = match (self.selection, event.modifiers.shift) {
            (Some(s), true) => DiffSelection {
                anchor: s.anchor,
                head: row,
            },
            _ => DiffSelection::at(row),
        };
        self.select(Some(selection), cx);
        cx.stop_propagation();
    }

    /// The pointer moved over the numbers of `row`, maybe dragging a selection.
    fn drag_over(&mut self, row: usize, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.dragging || event.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            return;
        }
        if let Some(s) = self.selection
            && s.head != row
        {
            self.select(
                Some(DiffSelection {
                    anchor: s.anchor,
                    head: row,
                }),
                cx,
            );
        }
    }

    /// A sideways scroll over a file's code, on `side`.
    fn scroll_sideways(
        &mut self,
        key: (SharedString, Side),
        max: f32,
        event: &ScrollEvent,
        cx: &mut Context<Self>,
    ) {
        if self.wrap {
            return;
        }
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        let dx = match event.modifiers.shift && dx == 0.0 {
            true => dy,
            false => dx,
        };
        if dx.abs() <= dy.abs() && !event.modifiers.shift {
            return;
        }
        let at = self.scroll_x.entry(key).or_default();
        *at = (*at - dx).clamp(0.0, max.max(0.0));
        cx.stop_propagation();
        cx.notify();
    }

    /// The pixel width of `chars` characters of code.
    fn advance(window: &Window) -> f32 {
        let font = window.text_style().font();
        let system = window.text_system();
        let id = system.resolve_font(&font);
        system
            .advance(id, px(TEXT), 'm')
            .map(|a| f32::from(a.width) / f32::from(window.rem_size()) * 16.0)
            .unwrap_or(TEXT * MONO_ADVANCE)
    }
}

/// What every row of a frame shares.
#[derive(Clone)]
struct Frame {
    theme: Arc<Theme>,
    advance: f32,
    /// The list's width, for bounding sideways scroll.
    width: f32,
}

impl<D: DiffDelegate> DiffView<D> {
    fn render_slot(
        &mut self,
        ix: usize,
        frame: &Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(slot) = self.layout.slots.get(ix).copied() else {
            return div().into_any_element();
        };
        match slot {
            Slot::Row(row) => match self.delegate.row(row).clone() {
                DiffRow::File(header) => self.render_header(row, header, false, frame, window, cx),
                DiffRow::Notice(notice) => self.render_notice(row, notice, frame, cx),
                DiffRow::Fold(fold) => self.render_fold(row, fold, frame, cx),
                DiffRow::Line(line) => {
                    let metrics = self.layout.metrics(ix);
                    let file = self.file_key(ix);
                    let max = self.max_scroll(metrics, frame, 2, frame.width);
                    div()
                        .id(("diff-slot", ix))
                        .w_full()
                        .child(self.render_line(
                            row,
                            &line,
                            Side::Right,
                            true,
                            metrics,
                            file,
                            max,
                            frame,
                            cx,
                        ))
                        .into_any_element()
                }
                DiffRow::Block { side } => {
                    let block = self.delegate.render_block(row, window, cx);
                    let marked = side == Some(Side::Left) && self.mode == DiffMode::Split;
                    div()
                        .relative()
                        .w_full()
                        .when(marked, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(2.0))
                                    .bg(frame.theme.text_tertiary),
                            )
                        })
                        .child(block)
                        .into_any_element()
                }
            },
            Slot::Pair { left, right } => {
                let metrics = self.layout.metrics(ix);
                let file = self.file_key(ix);
                let half = frame.width / 2.0;
                let max = self.max_scroll(metrics, frame, 1, half);
                let side =
                    |this: &mut Self, row: Option<usize>, side: Side, cx: &mut Context<Self>| {
                        let content = row.and_then(|r| match this.delegate.row(r) {
                            DiffRow::Line(line) => Some((r, line.clone())),
                            _ => None,
                        });
                        let cell = div().flex_1().min_w_0().h_full();
                        match content {
                            Some((r, line)) => cell.child(this.render_line(
                                r,
                                &line,
                                side,
                                false,
                                metrics,
                                file.clone(),
                                max,
                                frame,
                                cx,
                            )),
                            // The side without a line in a change shows the gutter's tone, empty.
                            None => cell.bg(frame.theme.bg_secondary),
                        }
                    };
                let left = side(self, left, Side::Left, cx);
                let right = side(self, right, Side::Right, cx);
                div()
                    .id(("diff-slot", ix))
                    .w_full()
                    .flex()
                    .flex_row()
                    .when(!self.wrap, |d| d.h(ui_px(LINE_HEIGHT)))
                    .child(left.border_r_1().border_color(frame.theme.border_primary))
                    .child(right)
                    .into_any_element()
            }
        }
    }

    /// The key of the sideways scroll of the file `slot` is in.
    fn file_key(&self, slot: usize) -> SharedString {
        match self.layout.file_of(slot).map(|r| self.delegate.row(r)) {
            Some(DiffRow::File(header)) => header.path.clone(),
            _ => SharedString::default(),
        }
    }

    /// How far a file's code scrolls sideways in a cell `width` wide with `gutters` number
    /// columns.
    fn max_scroll(&self, metrics: FileMetrics, frame: &Frame, gutters: u32, width: f32) -> f32 {
        let gutter = gutters as f32 * Self::gutter_width(metrics, frame) + SIGN_WIDTH;
        metrics.widest as f32 * frame.advance + END_PAD - (width - gutter)
    }

    fn gutter_width(metrics: FileMetrics, frame: &Frame) -> f32 {
        metrics.digits.max(1) as f32 * frame.advance + 2.0 * NUMBER_PAD
    }

    #[allow(clippy::too_many_arguments)]
    fn render_line(
        &mut self,
        row: usize,
        line: &DiffLine,
        side: Side,
        unified: bool,
        metrics: FileMetrics,
        file: SharedString,
        max: f32,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = &frame.theme;
        let diff = theme.diff_colors();
        let syntax = theme.syntax_colors();
        let (bg, word, sign, sign_color) = match line.kind {
            LineKind::Context => (None, None, " ", theme.text_tertiary),
            LineKind::Added => (
                Some(diff.added_bg),
                Some(diff.added_word),
                "+",
                syntax.inserted,
            ),
            LineKind::Removed => (
                Some(diff.removed_bg),
                Some(diff.removed_word),
                "−",
                syntax.deleted,
            ),
        };
        let bg = match line.rebase {
            true => Some(diff.rebase),
            false => bg,
        };
        let selected = self.selected(row);
        let cursor = self.lit && self.selection.is_some_and(|s| s.head == row);
        let gutter_w = Self::gutter_width(metrics, frame);
        let number = |n: Option<u32>, slot: &'static str| {
            div()
                .flex_none()
                .w(ui_px(gutter_w))
                .px(ui_px(NUMBER_PAD))
                .flex()
                .justify_end()
                .text_color(theme.text_tertiary)
                .when(selected, |d| d.bg(theme.text_selection))
                .child(
                    n.map(|n| SharedString::from(n.to_string()))
                        .unwrap_or_else(|| SharedString::new_static(slot)),
                )
        };
        let numbers = match (unified, side) {
            (true, _) => vec![number(line.old, ""), number(line.new, "")],
            (false, Side::Left) => vec![number(line.old, "")],
            (false, Side::Right) => vec![number(line.new, "")],
        };
        let gutter_id = ElementId::from(("diff-gutter", row * 2 + side as usize));
        let mut gutter = div()
            .id(gutter_id)
            .flex_none()
            .h_full()
            .flex()
            .flex_row()
            .cursor_pointer()
            .children(numbers)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.press(row, side, event, window, cx)
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                this.drag_over(row, event, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            );
        if line.rebase {
            gutter = gutter.tooltip(|_, cx| {
                crate::TooltipText::build("Changed by the rebase, not the author".into(), cx)
            });
        }
        // The sign, or the comment button over it while the line is hovered.
        let plus = line.commentable.then(|| {
            let hover = theme.selection_bg;
            div()
                .id(("diff-comment", row))
                .absolute()
                .top_0()
                .left_0()
                .size(ui_px(LINE_HEIGHT - 4.0))
                .mt(ui_px(2.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(ui_px(CONTROL_RADIUS))
                .bg(theme.bg_elevated)
                .border_1()
                .border_color(theme.border_primary)
                .invisible()
                .group_hover(LINE_GROUP, |s| s.visible())
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(Icon::Add.svg(10.0, theme.text_primary))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let rows = match this.selection {
                        Some(s) if s.rows().contains(&row) => s.rows(),
                        _ => row..=row,
                    };
                    cx.emit(DiffEvent::Comment { rows });
                }))
        });
        let sign = div()
            .relative()
            .flex_none()
            .w(ui_px(SIGN_WIDTH))
            .h_full()
            .text_color(sign_color)
            .child(sign)
            .children(plus);
        // The code, its tokens colored, its changed words and find matches behind.
        let current = self
            .current_find
            .and_then(|c| self.finds.get(c))
            .filter(|f| f.row == row)
            .map(|f| f.range.clone());
        let finds: SmallVec<[Range<usize>; 4]> = layout::finds_on(&self.finds, row)
            .iter()
            .map(|f| f.range.clone())
            .collect();
        let text = line.text.clone();
        let runs = layout::runs(text.len(), &line.tokens, &line.changed, &finds, current);
        let highlights = runs.into_iter().filter_map(|(range, style)| {
            let range = char_floor(&text, range.start)..char_floor(&text, range.end);
            (!range.is_empty()).then(|| {
                let background = match style.find {
                    Some(true) => Some(diff.find_current),
                    Some(false) => Some(diff.find),
                    None => style.word.then_some(word).flatten(),
                };
                (
                    range,
                    HighlightStyle {
                        color: style.token.map(|t| syntax.color(t)),
                        background_color: background,
                        ..HighlightStyle::default()
                    },
                )
            })
        });
        let highlights: Vec<_> = highlights.collect();
        let styled = StyledText::new(text).with_highlights(highlights);
        let key = (file, if unified { Side::Right } else { side });
        let offset = self
            .scroll_x
            .get(&key)
            .copied()
            .unwrap_or(0.0)
            .min(max.max(0.0));
        let moved = line.moved.as_ref().map(|m| {
            let label = m.label.clone().map(|label| {
                div()
                    .id(("diff-moved", row))
                    .absolute()
                    .top_0()
                    .right(ui_px(8.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .px(ui_px(6.0))
                    .text_size(ui_px(SMALL))
                    .text_color(diff.moved)
                    .bg(theme.bg_primary)
                    .rounded(ui_px(PILL_RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(label)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(DiffEvent::Moved { row })))
            });
            (
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.0))
                    .bg(diff.moved),
                label,
            )
        });
        let (bar, label) = match moved {
            Some((bar, label)) => (Some(bar), label),
            None => (None, None),
        };
        let code = match self.wrap {
            true => div()
                .flex_1()
                .min_w_0()
                .when(line.moved.is_some(), |d| d.opacity(0.55))
                .child(styled)
                .into_any_element(),
            false => div()
                .id(("diff-code", row * 2 + side as usize))
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(ui_px(-offset))
                        .h_full()
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .when(line.moved.is_some(), |d| d.opacity(0.55))
                        .child(styled),
                )
                .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                    this.scroll_sideways(key.clone(), max, event, cx)
                }))
                .into_any_element(),
        };
        div()
            .id(("diff-line", row * 2 + side as usize))
            .group(LINE_GROUP)
            .relative()
            .w_full()
            .flex()
            .flex_row()
            .when(self.wrap, |d| d.min_h(ui_px(LINE_HEIGHT)).items_start())
            .when(!self.wrap, |d| d.h(ui_px(LINE_HEIGHT)).items_center())
            .when_some(bg, |d, bg| d.bg(bg))
            .line_height(ui_px(LINE_HEIGHT))
            // Over the line's own tint, which says whether it was added or removed.
            .when(selected && self.lit, |d| {
                d.bg(match bg {
                    Some(bg) => theme
                        .bg_primary
                        .blend(bg)
                        .blend(theme.selection_bg.opacity(0.4)),
                    None => theme.selection_bg,
                })
            })
            .children(bar)
            .when(cursor, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.0))
                        .bg(theme.text_primary),
                )
            })
            .child(gutter)
            .child(sign)
            .child(code)
            .children(label)
    }

    fn render_header(
        &mut self,
        row: usize,
        header: FileHeader,
        sticky: bool,
        frame: &Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &frame.theme;
        let syntax = theme.syntax_colors();
        let chevron = match header.folded {
            true => Icon::ChevronRight,
            false => Icon::ChevronDown,
        };
        let path = match &header.old_path {
            Some(old) => SharedString::from(format!("{old} → {}", header.path)),
            None => header.path.clone(),
        };
        let end = self.delegate.render_header_end(row, window, cx);
        let count =
            |text: String, color: Hsla| div().text_size(ui_px(SMALL)).text_color(color).child(text);
        let selected = self.selected(row) && self.lit;
        let under_header = row > 0 && matches!(self.delegate.row(row - 1), DiffRow::File(_));
        div()
            .id(match sticky {
                true => ElementId::from(("diff-sticky", row)),
                false => ElementId::from(("diff-header", row)),
            })
            .w_full()
            .h(ui_px(HEADER_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(8.0))
            .px(ui_px(8.0))
            .bg(theme.bg_secondary)
            .border_b_1()
            .border_color(theme.border_primary)
            // A header right above already rules this edge.
            .when(row > 0 && !sticky && !under_header, |d| d.border_t_1())
            .when(selected, |d| d.bg(theme.selection_bg))
            .cursor_pointer()
            .child(chevron.svg(12.0, theme.text_secondary))
            .child(
                div()
                    .flex_none()
                    .text_size(ui_px(SMALL))
                    .text_color(header.status.color(theme))
                    .child(header.status.letter()),
            )
            .child(
                div()
                    .flex_shrink(1.0)
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_primary)
                    .child(path),
            )
            .children(header.tag.map(|tag| {
                div()
                    .flex_none()
                    .px(ui_px(6.0))
                    .rounded(ui_px(PILL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_elevated)
                    .text_size(ui_px(SMALL))
                    .text_color(theme.text_secondary)
                    .child(tag)
            }))
            .when(header.additions > 0, |d| {
                d.child(count(format!("+{}", header.additions), syntax.inserted))
            })
            .when(header.deletions > 0, |d| {
                d.child(count(format!("−{}", header.deletions), syntax.deleted))
            })
            .child(div().flex_1())
            .children(end)
            .on_click(cx.listener(move |this, _, _, cx| {
                if sticky {
                    this.scroll_to(row, cx);
                }
                cx.emit(DiffEvent::ToggleFile { row });
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(DiffEvent::FileMenu {
                        row,
                        position: event.position,
                    });
                }),
            )
            .into_any_element()
    }

    fn render_notice(
        &mut self,
        row: usize,
        notice: Notice,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &frame.theme;
        let hover = theme.selection_bg;
        div()
            .id(("diff-notice", row))
            .w_full()
            .h(ui_px(NOTICE_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(10.0))
            .px(ui_px(16.0))
            .text_color(theme.text_secondary)
            .when(self.selected(row) && self.lit, |d| d.bg(theme.selection_bg))
            .child(notice.text)
            .children(notice.action.map(|action| {
                div()
                    .id(("diff-notice-action", row))
                    .h(ui_px(crate::CONTROL_HEIGHT - 4.0))
                    .flex()
                    .items_center()
                    .px(ui_px(8.0))
                    .rounded(ui_px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_elevated)
                    .text_color(theme.text_primary)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(action)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(DiffEvent::Action { row })))
            }))
            .into_any_element()
    }

    fn render_fold(
        &mut self,
        row: usize,
        fold: Fold,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &frame.theme;
        let hover = theme.selection_bg;
        let button = |id: &'static str, icon: Icon, direction: Expand, cx: &mut Context<Self>| {
            div()
                .id((id, row))
                .flex_none()
                .size(ui_px(FOLD_HEIGHT - 4.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(ui_px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(icon.svg(12.0, theme.text_secondary))
                .on_click(
                    cx.listener(move |_, _, _, cx| cx.emit(DiffEvent::Expand { row, direction })),
                )
        };
        let lines = match fold.hidden {
            1 => SharedString::new_static("Expand 1 line"),
            n => SharedString::from(format!("Expand {n} lines")),
        };
        let up = fold
            .up
            .then(|| button("diff-fold-up", Icon::ChevronUp, Expand::Up, cx));
        let down = fold
            .down
            .then(|| button("diff-fold-down", Icon::ChevronDown, Expand::Down, cx));
        div()
            .id(("diff-fold", row))
            .w_full()
            .h(ui_px(FOLD_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(4.0))
            .px(ui_px(8.0))
            .bg(theme.bg_secondary)
            .text_size(ui_px(SMALL))
            .text_color(theme.text_secondary)
            .when(self.selected(row) && self.lit, |d| d.bg(theme.selection_bg))
            .child("⋯")
            .children(up)
            .children(down)
            .child(
                div()
                    .id(("diff-fold-all", row))
                    .px(ui_px(4.0))
                    .rounded(ui_px(CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(lines)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(DiffEvent::Expand {
                            row,
                            direction: Expand::All,
                        })
                    })),
            )
            .child(div().flex_1())
            .children(fold.scope.map(|scope| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_tertiary)
                    .child(SharedString::from(format!("@@ {scope}")))
            }))
            .into_any_element()
    }
}

/// The largest char boundary of `text` at or before `at`.
fn char_floor(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

impl<D: DiffDelegate> Render for DiffView<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let viewport = self.list.viewport_bounds();
        let frame = Frame {
            theme: theme.clone(),
            advance: Self::advance(window),
            width: f32::from(viewport.size.width) / f32::from(window.rem_size()) * 16.0,
        };
        // The file at the top, and its header stuck over the rows.
        let top = self.list.logical_scroll_top();
        let top_file = self.layout.file_of(top.item_ix);
        if top_file != self.top_file {
            self.top_file = top_file;
            cx.emit(DiffEvent::TopFile(top_file));
        }
        let list_state = self.list.clone();
        let sticky = Sticky::new(
            &self.layout,
            top.item_ix,
            f32::from(top.offset_in_item),
            |next| {
                list_state
                    .bounds_for_item(next)
                    .map(|b| f32::from(b.top() - viewport.top()))
            },
            f32::from(window.rem_size()) / 16.0 * HEADER_HEIGHT,
        );
        let sticky = sticky.and_then(|s| match self.delegate.row(s.header).clone() {
            DiffRow::File(header) => {
                let element = self.render_header(s.header, header, true, &frame, window, cx);
                Some(
                    div()
                        .absolute()
                        .top(px(s.y))
                        .left_0()
                        .right_0()
                        .child(element),
                )
            }
            _ => None,
        });
        let scrollbar = {
            let list = self.list.clone();
            let max = f32::from(self.list.max_offset_for_scrollbar().y);
            let offset = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
            let height = f32::from(viewport.size.height);
            Scrollbar::new(Axis::Vertical, height, height + max, offset).on_event(
                "diff-scrollbar",
                move |event, window, _| {
                    match event {
                        ScrollbarEvent::DragStarted => list.scrollbar_drag_started(),
                        ScrollbarEvent::Scrolled(y) => {
                            list.set_offset_from_scrollbar(point(px(0.0), px(-y)))
                        }
                        ScrollbarEvent::DragEnded => list.scrollbar_drag_ended(),
                    }
                    window.refresh();
                },
            )
        };
        let rows = list(
            self.list.clone(),
            cx.processor(move |this, ix, window, cx| this.render_slot(ix, &frame, window, cx)),
        )
        .size_full()
        .pb(self.bottom_inset);
        // Laying the rows out holds the scroll to their end, when they have become shorter: the
        // stuck header and the scrollbar were placed before that, so they need another frame.
        let settled = {
            let list = self.list.clone();
            canvas(
                move |_, window, _| {
                    let now = list.logical_scroll_top();
                    if (now.item_ix, now.offset_in_item) != (top.item_ix, top.offset_in_item) {
                        window.on_next_frame(|window, _| window.refresh());
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        };
        div()
            .id("diff")
            .key_context("DiffView")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.bg_primary)
            .text_size(ui_px(TEXT))
            .text_color(theme.text_primary)
            .child(rows)
            .child(settled)
            .children(sticky)
            .child(scrollbar)
    }
}
