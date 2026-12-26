//! A small text editor that is also the window's input handler.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    App, Bounds, ClipboardItem, DispatchPhase, ParentElement, FocusHandle, HitboxBehavior, Hsla, InputHandler,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ShapedLine, SharedString, Styled, TextRun, UTF16Selection, WeakEntity, Window, canvas,
    fill, point, px, size,
};
use web_time::Instant;

use crate::{Theme, theme};

pub(crate) fn cursor_width() -> Pixels {
    px(1.5)
}

fn scroll_margin() -> Pixels {
    px(4.0)
}

/// How long the caret stays on, and then off, while the field is idle. Zed blinks at the same
/// rate.
const BLINK_INTERVAL: Duration = Duration::from_millis(500);

/// What a press, and the drag that follows it, selects by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Char,
    Word,
    /// The line in a multiline field, otherwise everything.
    Line,
}

/// A press being dragged: what it selects by, and what the press itself selected, which the
/// selection always keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Drag {
    unit: Unit,
    anchor: Range<usize>,
}

/// The caret's blink, kept between paints.
#[derive(Default)]
pub(crate) struct Blink {
    /// The text length, cursor and mark at the last paint, so an edit or a move restarts the
    /// blink with the caret on.
    seen: Option<(usize, usize, usize)>,
    /// When the caret last turned on for good: the last edit, move or focus.
    since: Option<Instant>,
    /// When the next repaint for a toggle is due, so each toggle schedules one.
    due: Option<Instant>,
}

/// The single line as the last paint laid it out, for the input methods' point queries.
#[derive(Clone)]
struct Painted {
    /// Where offset 0 sits, in window coordinates.
    origin: Point<Pixels>,
    line: ShapedLine,
    placeholder: bool,
}

impl Painted {
    /// The offset closest to window x coordinate `x`.
    fn offset_for_x(&self, x: Pixels) -> usize {
        match self.placeholder {
            true => 0,
            false => self.line.closest_index_for_x(x - self.origin.x),
        }
    }
}

/// Runs an edit on the host's field and repaints the host when the edit says it changed
/// something. Built by [`TextField::input_element`] from the host's [`TextFieldHost`] impl.
pub(crate) type EditField = Rc<dyn Fn(&mut App, &mut dyn FnMut(&mut TextField) -> bool)>;

/// One change to a field's text: `range`, in the text as it was, became `text`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

impl Edit {
    /// Where `offset` lands once this edit is made. An offset inside the replaced range moves to
    /// its end, and one at an insertion point moves past the inserted text.
    pub fn shift(&self, offset: usize) -> usize {
        match offset {
            o if o < self.range.start => o,
            o if o >= self.range.end => o - self.range.len() + self.text.len(),
            _ => self.range.start + self.text.len(),
        }
    }
}

/// Colors and metrics a [`TextField`] paints with, taken from the theme.
pub struct TextFieldStyle {
    pub font_size: Pixels,
    pub line_height: Pixels,
    pub text_color: Hsla,
    pub placeholder_color: Hsla,
    pub cursor_color: Hsla,
    pub selection_color: Hsla,
}

impl TextFieldStyle {
    fn from_theme(theme: &Theme) -> Self {
        Self {
            font_size: px(12.0),
            line_height: px(20.0),
            text_color: theme.text_primary,
            placeholder_color: theme.text_tertiary,
            cursor_color: theme.text_primary,
            selection_color: theme.text_selection,
        }
    }
}

/// Which edge a [`TextField`]'s text sits against while it fits.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TextAlign {
    #[default]
    Left,
    Right,
}

/// A small text editor, single-line unless made [`multiline`](Self::multiline).
///
/// It handles cursor movement, selection, the standard shortcuts (Cmd-A/C/X/V, and Emacs-style
/// Ctrl-A/E/F/B/D/K on macOS) and the clipboard. The host view feeds it keys through
/// [`handle_key_down`](Self::handle_key_down) and repaints after each. Drawn with
/// [`input_element`](Self::input_element), it is also the window's input handler, so input
/// methods compose into it and, on the web, paste reaches it.
pub struct TextField {
    /// The contents.
    pub text: String,
    /// The cursor, as a byte offset into `text`.
    pub cursor: usize,
    /// The other end of the selection; equal to `cursor` when nothing is selected.
    pub mark: usize,
    pub(crate) placeholder: String,
    pub(crate) style: TextFieldStyle,
    align: TextAlign,
    /// Newlines are text rather than a submit gesture, and the field paints every line instead
    /// of scrolling one horizontally.
    multiline: bool,
    /// Byte ranges to underline and their colors, such as compiler diagnostics.
    pub marks: Vec<(std::ops::Range<usize>, Hsla)>,
    /// Byte ranges to tint and their colors, such as a phrase the host recognized. Only a
    /// single-line field draws them, behind its text.
    pub tints: Vec<(std::ops::Range<usize>, Hsla)>,
    /// First visible line, kept following the cursor.
    scroll_line: usize,
    /// Lines that fit, as the last paint measured them. Written from the
    /// prepaint pass and read by [`follow_cursor`](Self::follow_cursor), so
    /// scrolling follows the height the field actually has rather than one
    /// the caller guessed.
    rows: Arc<AtomicUsize>,
    /// How far a single line's text is scrolled left, kept between paints so the text moves only
    /// when the caret would leave the field.
    scroll_x: Rc<Cell<Pixels>>,
    /// Where the caret's baseline landed, in window coordinates, as the last
    /// paint placed it — the anchor a completion popup hangs from. Packed
    /// f32 bits so the paint closure can write it without a lock.
    pub(crate) caret_px: Arc<AtomicU64>,
    /// Text an input method is composing, as a byte range of `text`. It is replaced when the
    /// composition commits or changes.
    pub(crate) marked: Option<Range<usize>>,
    /// Whether the last paint registered this field as the window's input handler, through
    /// [`input_element`](Self::input_element). Pasting then arrives as a paste event on the web.
    platform_input: Cell<bool>,
    /// The mouse press being dragged, if any.
    drag: Option<Drag>,
    pub(crate) blink: Arc<Mutex<Blink>>,
    /// The line as last painted, for [`InputHandler::character_index_for_point`].
    painted: Arc<Mutex<Option<Painted>>>,
    /// Edits made since the host last took them, while [`recording`](Self::recording).
    edits: Option<Vec<Edit>>,
    /// How many times [`apply`](Self::apply) has changed the field, which tells a caret moved by
    /// someone else's edit from one moved by typing.
    pub(crate) applied: usize,
}

impl TextField {
    /// An empty field showing `placeholder`, styled from the current theme.
    pub fn new(placeholder: impl Into<String>, cx: &App) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            mark: 0,
            placeholder: placeholder.into(),
            style: TextFieldStyle::from_theme(&theme(cx)),
            align: TextAlign::Left,
            multiline: false,
            marks: Vec::new(),
            tints: Vec::new(),
            scroll_line: 0,
            rows: Arc::new(AtomicUsize::new(1)),
            scroll_x: Rc::default(),
            caret_px: Arc::new(AtomicU64::new(0)),
            marked: None,
            platform_input: Cell::new(false),
            drag: None,
            blink: Arc::default(),
            painted: Arc::default(),
            edits: None,
            applied: 0,
        }
    }

    /// Where the caret sat below its line at the last paint, in window
    /// coordinates — the anchor for a popup that follows typing. A frame
    /// stale at worst, which is invisible under a keystroke.
    pub fn caret_position(&self) -> Point<Pixels> {
        let packed = self.caret_px.load(Ordering::Relaxed);
        let x = f32::from_bits((packed >> 32) as u32);
        let y = f32::from_bits(packed as u32);
        point(px(x), px(y))
    }

    /// Where `offset` sits in the window, at the top of its line, as a single-line field was
    /// last drawn as the input handler; `None` before that. For menus that open under a word.
    pub fn position_for_offset(&self, offset: usize) -> Option<Point<Pixels>> {
        let painted = self.painted.lock().unwrap_or_else(|e| e.into_inner());
        let layout = painted.as_ref()?;
        let x = match layout.placeholder {
            true => px(0.0),
            false => layout.line.x_for_index(offset.min(self.text.len())),
        };
        Some(point(layout.origin.x + x, layout.origin.y))
    }

    /// Turn the field into an editor: Enter inserts a newline, Up and Down
    /// move by line, and paste keeps the newlines it was given.
    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Draw the text at `size`, for a field that edits a title or other text shown larger than
    /// a label. The line height keeps the default's proportion.
    pub fn font_size(mut self, size: Pixels) -> Self {
        self.style.line_height = size * (20.0 / 12.0);
        self.style.font_size = size;
        self
    }

    /// Records every edit typing, pasting and input methods make, for the host to take with
    /// [`take_edits`](Self::take_edits): what a collaborative document sends. Setting or
    /// clearing the text is not recorded, nor is [`apply`](Self::apply).
    pub fn recording(mut self) -> Self {
        self.edits = Some(Vec::new());
        self
    }

    /// The edits recorded since the last call, oldest first.
    pub fn take_edits(&mut self) -> Vec<Edit> {
        self.edits.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Every change to the text goes through here, so a recording field sees it.
    fn splice(&mut self, range: Range<usize>, text: &str) {
        self.text.replace_range(range.clone(), text);
        if let Some(edits) = &mut self.edits {
            edits.push(Edit {
                range,
                text: text.to_string(),
            });
        }
    }

    /// Replaces `range` with `text` as typing would, recorded, keeping the selection on the
    /// text it was on.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let edit = Edit {
            range: range.clone(),
            text: text.to_string(),
        };
        self.splice(range, text);
        self.follow(&edit);
    }

    /// Makes edits that came from elsewhere, such as a collaborator, without recording them.
    /// The selection and any composition move with the text around them.
    pub fn apply(&mut self, edits: &[Edit]) {
        self.applied += 1;
        for edit in edits {
            if edit.range.end > self.text.len()
                || !self.text.is_char_boundary(edit.range.start)
                || !self.text.is_char_boundary(edit.range.end)
            {
                continue;
            }
            self.text.replace_range(edit.range.clone(), &edit.text);
            self.follow(edit);
        }
    }

    /// Moves the selection and composition across `edit`.
    fn follow(&mut self, edit: &Edit) {
        self.cursor = edit.shift(self.cursor);
        self.mark = edit.shift(self.mark);
        self.marked = self
            .marked
            .take()
            .map(|m| edit.shift(m.start)..edit.shift(m.end))
            .filter(|m| !m.is_empty());
    }

    /// Replaces the text, keeping the cursor where it still fits.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.cursor.min(self.text.len());
        self.mark = self.cursor;
    }

    /// Byte offset each line starts at, first included and last excluded —
    /// the index every line-wise movement is computed against.
    fn line_starts(&self) -> Vec<usize> {
        let mut starts = vec![0];
        starts.extend(
            self.text
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        );
        starts
    }

    fn line_of(&self, offset: usize) -> usize {
        self.line_starts()
            .iter()
            .rposition(|start| *start <= offset)
            .unwrap_or(0)
    }

    fn line_bounds(&self, line: usize) -> std::ops::Range<usize> {
        let starts = self.line_starts();
        let start = starts.get(line).copied().unwrap_or(self.text.len());
        let end = starts
            .get(line + 1)
            .map(|next| next - 1)
            .unwrap_or(self.text.len());
        start..end
    }

    /// Move the cursor `delta` lines, holding the column where the line is
    /// long enough and clamping to its end where it is not.
    fn move_line(&mut self, delta: isize, extend_selection: bool) {
        let line = self.line_of(self.cursor);
        let column = self.cursor - self.line_bounds(line).start;
        let target = match delta < 0 {
            true => line.saturating_sub(delta.unsigned_abs()),
            false => (line + delta as usize).min(self.line_starts().len() - 1),
        };
        let bounds = self.line_bounds(target);
        let mut at = (bounds.start + column).min(bounds.end);
        while at > bounds.start && !self.text.is_char_boundary(at) {
            at -= 1;
        }
        self.move_cursor(at, extend_selection);
    }

    /// Replaces the text shown while the field is empty.
    pub fn set_placeholder(&mut self, placeholder: impl Into<String>) {
        self.placeholder = placeholder.into();
    }

    /// Sets which edge the text sits against.
    pub fn set_align(&mut self, align: TextAlign) {
        self.align = align;
    }

    /// Removes all text.
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.mark = 0;
    }

    /// Whether any text is selected.
    pub fn has_selection(&self) -> bool {
        self.mark != self.cursor
    }

    pub(crate) fn selection_range(&self) -> std::ops::Range<usize> {
        let start = self.mark.min(self.cursor);
        let end = self.mark.max(self.cursor);
        start..end
    }

    fn selected_text(&self) -> &str {
        &self.text[self.selection_range()]
    }

    fn prev_char_boundary(&self, offset: usize) -> usize {
        let mut o = offset.saturating_sub(1);
        while o > 0 && !self.text.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    fn next_char_boundary(&self, offset: usize) -> usize {
        let mut o = (offset + 1).min(self.text.len());
        while o < self.text.len() && !self.text.is_char_boundary(o) {
            o += 1;
        }
        o
    }

    fn delete_selection(&mut self) {
        let range = self.selection_range();
        self.splice(range.clone(), "");
        self.cursor = range.start;
        self.mark = self.cursor;
    }

    fn insert_text(&mut self, s: &str) {
        if self.has_selection() {
            self.delete_selection();
        }
        self.splice(self.cursor..self.cursor, s);
        self.cursor += s.len();
        self.mark = self.cursor;
    }

    fn copy(&self, cx: &mut App) {
        if self.has_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.selected_text().to_string()));
        }
    }

    fn cut(&mut self, cx: &mut App) {
        if self.has_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.selected_text().to_string()));
            self.delete_selection();
        }
    }

    fn paste(&mut self, cx: &mut App) {
        if let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
        {
            let text = match self.multiline {
                true => text,
                false => text.replace('\n', ""),
            };
            self.insert_text(&text);
        }
    }

    pub(crate) fn move_cursor(&mut self, offset: usize, extend_selection: bool) {
        self.cursor = offset;
        if !extend_selection {
            self.mark = self.cursor;
        }
    }

    fn move_to_start(&mut self, extend_selection: bool) {
        self.move_cursor(0, extend_selection);
    }

    fn move_to_end(&mut self, extend_selection: bool) {
        self.move_cursor(self.text.len(), extend_selection);
    }

    fn move_left(&mut self, extend_selection: bool) {
        if !extend_selection && self.has_selection() {
            let start = self.selection_range().start;
            self.move_cursor(start, false);
        } else {
            self.move_cursor(self.prev_char_boundary(self.cursor), extend_selection);
        }
    }

    fn move_right(&mut self, extend_selection: bool) {
        if !extend_selection && self.has_selection() {
            let end = self.selection_range().end;
            self.move_cursor(end, false);
        } else {
            self.move_cursor(self.next_char_boundary(self.cursor), extend_selection);
        }
    }

    /// The run of word characters, whitespace or punctuation around `offset`: what a
    /// double-click selects. The character after `offset` decides which, except at the end.
    fn word_at(&self, offset: usize) -> Range<usize> {
        #[derive(PartialEq)]
        enum Class {
            Word,
            Space,
            Newline,
            Punctuation,
        }
        let class = |c: char| match c {
            '\n' => Class::Newline,
            c if c.is_whitespace() => Class::Space,
            c if c.is_alphanumeric() || c == '_' => Class::Word,
            _ => Class::Punctuation,
        };
        let (before, after) = self.text.split_at(offset);
        let Some(target) = after
            .chars()
            .next()
            .or_else(|| before.chars().next_back())
            .map(class)
        else {
            return offset..offset;
        };
        if target == Class::Newline {
            return offset..offset;
        }
        let start = offset
            - before
                .chars()
                .rev()
                .take_while(|c| class(*c) == target)
                .map(char::len_utf8)
                .sum::<usize>();
        let end = offset
            + after
                .chars()
                .take_while(|c| class(*c) == target)
                .map(char::len_utf8)
                .sum::<usize>();
        start..end
    }

    /// The start of the word before the cursor, past any space or punctuation between.
    fn word_left(&self) -> usize {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let before = &self.text[..self.cursor];
        let end = before.trim_end_matches(|c| !word(c)).len();
        before[..end].trim_end_matches(word).len()
    }

    /// The end of the word after the cursor, past any space or punctuation between.
    fn word_right(&self) -> usize {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let after = &self.text[self.cursor..];
        let rest = after
            .trim_start_matches(|c| !word(c))
            .trim_start_matches(word);
        self.text.len() - rest.len()
    }

    /// The range `unit` selects around `offset`.
    fn unit_at(&self, unit: Unit, offset: usize) -> Range<usize> {
        match unit {
            Unit::Char => offset..offset,
            Unit::Word => self.word_at(offset),
            Unit::Line if self.multiline => self.line_bounds(self.line_of(offset)),
            Unit::Line => 0..self.text.len(),
        }
    }

    /// Selects `range` with the cursor at the end `toward_start` names.
    fn select(&mut self, range: Range<usize>, toward_start: bool) {
        (self.mark, self.cursor) = match toward_start {
            true => (range.end, range.start),
            false => (range.start, range.end),
        };
    }

    /// A mouse press at `offset`. One click places the cursor, or with `extend` moves it and
    /// keeps the selection's other end; two select a word and three the line. Dragging
    /// afterwards extends by the same unit.
    pub fn press(&mut self, offset: usize, click_count: usize, extend: bool) {
        let offset = offset.min(self.text.len());
        let unit = match click_count {
            0 | 1 => Unit::Char,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        if unit == Unit::Char && extend {
            self.cursor = offset;
            self.drag = Some(Drag {
                unit,
                anchor: self.mark..self.mark,
            });
            return;
        }
        let anchor = self.unit_at(unit, offset);
        self.select(anchor.clone(), false);
        self.drag = Some(Drag { unit, anchor });
    }

    /// The pressed mouse moved over `offset`. Returns whether the selection changed.
    pub fn drag_to(&mut self, offset: usize) -> bool {
        let Some(Drag { unit, anchor }) = self.drag.clone() else {
            return false;
        };
        let before = (self.mark, self.cursor);
        let under = self.unit_at(unit, offset.min(self.text.len()));
        match under.start < anchor.start {
            true => self.select(under.start..anchor.end, true),
            false => self.select(anchor.start..under.end.max(anchor.end), false),
        }
        before != (self.mark, self.cursor)
    }

    /// The mouse button came up, ending any drag.
    pub fn release(&mut self) {
        self.drag = None;
    }

    /// Whether a mouse press on the field is being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Dispatch a key event. Returns `true` when the field consumed it.
    ///
    /// `false` means the key did nothing visible and the host can interpret
    /// it (e.g. empty-field backspace pops the inspector page).
    pub fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut App) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        let primary = crate::primary_modifier(mods);

        // By word: ⌥ on macOS, Ctrl elsewhere, as each platform's fields move.
        let by_word = match crate::is_mac() {
            true => mods.alt && !mods.platform && !mods.control,
            false => mods.control && !mods.alt && !mods.platform,
        };
        match key {
            "left" if by_word => {
                self.move_cursor(self.word_left(), mods.shift);
                return true;
            }
            "right" if by_word => {
                self.move_cursor(self.word_right(), mods.shift);
                return true;
            }
            "backspace" | "delete" if by_word => {
                if !self.has_selection() {
                    let to = match key {
                        "backspace" => self.word_left(),
                        _ => self.word_right(),
                    };
                    self.move_cursor(to, true);
                }
                self.delete_selection();
                return true;
            }
            "home" | "end" => {
                let line = match self.multiline && !primary {
                    true => self.line_bounds(self.line_of(self.cursor)),
                    false => 0..self.text.len(),
                };
                let at = if key == "home" { line.start } else { line.end };
                self.move_cursor(at, mods.shift);
                return true;
            }
            _ => {}
        }

        // Line-wise movement replaces document-wise where there are lines to
        // move through; the document ends stay on cmd-up and cmd-down.
        if self.multiline {
            match (primary, key) {
                (_, "enter") if !mods.shift => {
                    self.insert_text("\n");
                    return true;
                }
                (false, "up") => {
                    self.move_line(-1, mods.shift);
                    return true;
                }
                (false, "down") => {
                    self.move_line(1, mods.shift);
                    return true;
                }
                (true, "up") => {
                    self.move_to_start(mods.shift);
                    return true;
                }
                (true, "down") => {
                    self.move_to_end(mods.shift);
                    return true;
                }
                (true, "left") => {
                    let start = self.line_bounds(self.line_of(self.cursor)).start;
                    self.move_cursor(start, mods.shift);
                    return true;
                }
                (true, "right") => {
                    let end = self.line_bounds(self.line_of(self.cursor)).end;
                    self.move_cursor(end, mods.shift);
                    return true;
                }
                _ => {}
            }
        }

        if primary {
            match key {
                "a" => {
                    self.mark = 0;
                    self.cursor = self.text.len();
                    return true;
                }
                "c" => {
                    self.copy(cx);
                    return true;
                }
                "x" => {
                    self.cut(cx);
                    return true;
                }
                "v" => {
                    // On the web the clipboard can only be read from the browser's paste event,
                    // which reaches the input handler, so the key is left to the browser.
                    if cfg!(target_family = "wasm") && self.platform_input.get() {
                        return false;
                    }
                    self.paste(cx);
                    return true;
                }
                "left" => {
                    self.move_to_start(mods.shift);
                    return true;
                }
                "right" => {
                    self.move_to_end(mods.shift);
                    return true;
                }
                "backspace" => {
                    if self.has_selection() {
                        self.delete_selection();
                    } else if self.cursor > 0 {
                        self.splice(0..self.cursor, "");
                        self.cursor = 0;
                        self.mark = 0;
                    }
                    return true;
                }
                _ => return false,
            }
        }

        if crate::is_mac() && mods.control {
            match key {
                "a" => {
                    let at = match self.multiline {
                        true => self.line_bounds(self.line_of(self.cursor)).start,
                        false => 0,
                    };
                    self.move_cursor(at, mods.shift);
                    return true;
                }
                "e" => {
                    let at = match self.multiline {
                        true => self.line_bounds(self.line_of(self.cursor)).end,
                        false => self.text.len(),
                    };
                    self.move_cursor(at, mods.shift);
                    return true;
                }
                "f" => {
                    self.move_right(mods.shift);
                    return true;
                }
                "b" => {
                    self.move_left(mods.shift);
                    return true;
                }
                "d" => {
                    if self.has_selection() {
                        self.delete_selection();
                    } else if self.cursor < self.text.len() {
                        let next = self.next_char_boundary(self.cursor);
                        self.splice(self.cursor..next, "");
                    }
                    return true;
                }
                "k" => {
                    let end = match self.multiline {
                        true => self.line_bounds(self.line_of(self.cursor)).end,
                        false => self.text.len(),
                    };
                    if self.cursor < end {
                        let killed = self.text[self.cursor..end].to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(killed));
                        self.splice(self.cursor..end, "");
                        self.mark = self.cursor;
                    }
                    return true;
                }
                _ => return false,
            }
        }

        match key {
            "backspace" => {
                if self.has_selection() {
                    self.delete_selection();
                } else if self.cursor > 0 {
                    let prev = self.prev_char_boundary(self.cursor);
                    self.splice(prev..self.cursor, "");
                    self.cursor = prev;
                    self.mark = self.cursor;
                } else {
                    // Empty field: bubble so host can pop the page.
                    return false;
                }
                true
            }
            "delete" => {
                if self.has_selection() {
                    self.delete_selection();
                } else if self.cursor < self.text.len() {
                    let next = self.next_char_boundary(self.cursor);
                    self.splice(self.cursor..next, "");
                }
                true
            }
            "left" => {
                self.move_left(mods.shift);
                true
            }
            "right" => {
                self.move_right(mods.shift);
                true
            }
            _ => {
                if let Some(ch) = &event.keystroke.key_char
                    && !mods.control
                    && !mods.alt
                {
                    self.insert_text(ch);
                    return true;
                }
                false
            }
        }
    }

    /// Keep the cursor's line inside the window the last paint measured.
    pub fn follow_cursor(&mut self) {
        let line = self.line_of(self.cursor);
        let rows = self.rows.load(Ordering::Relaxed).max(1);
        if line < self.scroll_line {
            self.scroll_line = line;
        } else if line >= self.scroll_line + rows {
            self.scroll_line = line + 1 - rows;
        }
    }

    /// Paint every line, with the selection, the cursor, and any diagnostic
    /// underlines placed against the same shaped runs.
    ///
    /// Each line is shaped on its own, so a column is an `x_for_index` into
    /// that line rather than a measurement of the whole document — which is
    /// what keeps a thousand-line module from being reshaped per frame.
    pub fn lines_element(&self) -> impl IntoElement {
        let text = self.text.clone();
        let placeholder = self.placeholder.clone();
        let cursor = self.cursor;
        let mark = self.mark;
        let scroll = self.scroll_line;
        let marks = self.marks.clone();
        let font_size = self.style.font_size;
        let line_height = self.style.line_height;
        let text_color = self.style.text_color;
        let placeholder_color = self.style.placeholder_color;
        let cursor_color = self.style.cursor_color;
        let selection_color = self.style.selection_color;
        let rows_seen = self.rows.clone();
        let caret_seen = self.caret_px.clone();

        canvas(
            move |bounds, window, _cx| {
                let font = window.text_style().font();
                let showing_placeholder = text.is_empty();
                let body = if showing_placeholder {
                    placeholder.clone()
                } else {
                    text.clone()
                };
                let color = if showing_placeholder {
                    placeholder_color
                } else {
                    text_color
                };

                let rows = (f32::from(bounds.size.height) / f32::from(line_height)).ceil() as usize;
                rows_seen.store(rows.max(1), Ordering::Relaxed);
                let mut shaped = Vec::with_capacity(rows);
                let mut at = 0usize;
                for (index, line) in body.split('\n').enumerate() {
                    let start = at;
                    at += line.len() + 1;
                    if index < scroll || shaped.len() >= rows {
                        continue;
                    }
                    let run = TextRun {
                        len: line.len(),
                        font: font.clone(),
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    shaped.push((
                        start,
                        line.len(),
                        window.text_system().shape_line(
                            SharedString::from(line.to_string()),
                            font_size,
                            &[run],
                            None,
                        ),
                    ));
                }
                (bounds, shaped, showing_placeholder)
            },
            move |_, (bounds, shaped, showing_placeholder), window, cx| {
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    for (row, (start, len, line)) in shaped.iter().enumerate() {
                        let y = bounds.origin.y + line_height * row as f32;
                        let origin = point(bounds.origin.x, y);
                        let x_at = |offset: usize| {
                            line.x_for_index(offset.saturating_sub(*start).min(*len))
                        };
                        let overlaps = |range: &std::ops::Range<usize>| {
                            range.start <= start + len && range.end >= *start
                        };

                        if !showing_placeholder && mark != cursor {
                            let selection = mark.min(cursor)..mark.max(cursor);
                            if overlaps(&selection) {
                                // A selection running past this line's end
                                // shows the newline it swallowed, so a
                                // multi-line drag reads as one region.
                                let to = match selection.end > start + len {
                                    true => line.width + px(4.0),
                                    false => x_at(selection.end),
                                };
                                let from = x_at(selection.start);
                                window.paint_quad(fill(
                                    gpui::Bounds::new(
                                        point(origin.x + from, y),
                                        size(to - from, line_height),
                                    ),
                                    selection_color,
                                ));
                            }
                        }

                        for (range, color) in &marks {
                            if !overlaps(range) || range.start == range.end {
                                continue;
                            }
                            let from = x_at(range.start);
                            let to = x_at(range.end).max(from + px(2.0));
                            window.paint_quad(fill(
                                gpui::Bounds::new(
                                    point(origin.x + from, y + line_height - px(2.0)),
                                    size(to - from, px(1.5)),
                                ),
                                *color,
                            ));
                        }

                        let _ = line.paint(
                            origin,
                            line_height,
                            gpui::TextAlign::Left,
                            None,
                            window,
                            cx,
                        );

                        if !showing_placeholder && (*start..=start + len).contains(&cursor) {
                            let caret_x = origin.x + x_at(cursor);
                            let packed = ((f32::from(caret_x).to_bits() as u64) << 32)
                                | f32::from(y + line_height).to_bits() as u64;
                            caret_seen.store(packed, Ordering::Relaxed);
                            window.paint_quad(fill(
                                gpui::Bounds::new(
                                    point(caret_x - cursor_width() / 2.0, y),
                                    size(cursor_width(), line_height),
                                ),
                                cursor_color,
                            ));
                        }
                    }
                });
            },
        )
        .size_full()
    }

    /// The field as an element that takes keys only through its host's key handler.
    pub fn element(&self) -> impl IntoElement {
        self.platform_input.set(false);
        self.render_element(None, true)
    }

    /// The field's text, or its placeholder, as [`element`](Self::element) draws it but
    /// without a caret: a field shown while another has the keys.
    pub fn static_element(&self) -> impl IntoElement {
        self.platform_input.set(false);
        self.render_element(None, false)
    }

    /// The field as an element that is also the window's input handler while `focus` is
    /// focused, so input methods can compose text into it and, on the web, paste reaches it.
    ///
    /// `view` is the host, which says through [`TextFieldHost`] which field input goes to. Only
    /// that field should be drawn this way, since a window has one input handler.
    pub fn input_element<V: TextFieldHost>(
        &self,
        focus: &FocusHandle,
        view: WeakEntity<V>,
    ) -> impl IntoElement {
        let input = self.interactive(focus, view);
        match self.multiline {
            true => self.wrapped_element(input).into_any_element(),
            false => self.render_element(Some(input), true).into_any_element(),
        }
    }

    /// What drawing the field as the input handler needs: registering it, and editing it
    /// through the host from mouse events.
    pub(crate) fn interactive<V: TextFieldHost>(
        &self,
        focus: &FocusHandle,
        view: WeakEntity<V>,
    ) -> Interactive {
        self.platform_input.set(true);
        let handle = focus.clone();
        let host = view.clone();
        let register: RegisterInput = Box::new(move |bounds, window, cx| {
            window.handle_input(&handle, TextFieldInput { view, bounds }, cx);
        });
        let edit: EditField = Rc::new(move |cx, edit| {
            let _ = host.update(cx, |host, cx| {
                if host.text_field().is_some_and(&mut *edit) {
                    cx.notify();
                }
            });
        });
        Interactive {
            focus: focus.clone(),
            register,
            edit,
        }
    }

    /// A multiline field drawn as the input handler: its lines wrap at the field's width, and
    /// the field grows to hold them.
    ///
    /// Its height comes from an invisible copy of the text, wrapped by layout at the same width
    /// and line height, so the field is the right height in its first frame.
    fn wrapped_element(&self, input: Interactive) -> impl IntoElement {
        let text = self.text.clone();
        let placeholder = self.placeholder.clone();
        let cursor = self.cursor;
        let mark = self.mark;
        let font_size = self.style.font_size;
        let line_height = self.style.line_height;
        let text_color = self.style.text_color;
        let placeholder_color = self.style.placeholder_color;
        let cursor_color = self.style.cursor_color;
        let selection_color = self.style.selection_color;
        let blink = self.blink.clone();
        let caret_seen = self.caret_px.clone();
        let snapshot = (self.text.len(), cursor, mark);
        // A trailing newline, or nothing, still takes a line.
        let sizer = match self.text.is_empty() || self.text.ends_with('\n') {
            true => format!("{} ", self.text),
            false => self.text.clone(),
        };

        let canvas = canvas(
            move |bounds, window, _cx| {
                let font = window.text_style().font();
                let showing_placeholder = text.is_empty();
                let (body, color) = match showing_placeholder {
                    true => (placeholder.clone(), placeholder_color),
                    false => (text.clone(), text_color),
                };
                // One wrapped line per paragraph, with its start in the text.
                let mut shaped = Vec::new();
                let mut at = 0usize;
                for paragraph in body.split('\n') {
                    let run = TextRun {
                        len: paragraph.len(),
                        font: font.clone(),
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let wrapped = window
                        .text_system()
                        .shape_text(
                            SharedString::from(paragraph.to_string()),
                            font_size,
                            &[run],
                            Some(bounds.size.width),
                            None,
                        )
                        .ok()
                        .and_then(|mut lines| lines.pop());
                    if let Some(wrapped) = wrapped {
                        shaped.push((at, wrapped));
                    }
                    at += paragraph.len() + 1;
                }
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                (shaped, showing_placeholder, hitbox)
            },
            move |bounds, (shaped, showing_placeholder, hitbox), window, cx| {
                let focused = input.focus.is_focused(window);
                let show_caret = caret_visible(&blink, focused, snapshot, &input.edit, cx);
                (input.register)(bounds, window, cx);

                // Each paragraph's top, for hit tests and painting.
                let mut y = bounds.origin.y;
                let laid: Rc<Vec<(usize, Pixels, gpui::WrappedLine)>> = Rc::new(
                    shaped
                        .into_iter()
                        .map(|(start, line)| {
                            let top = y;
                            y += line.size(line_height).height;
                            (start, top, line)
                        })
                        .collect(),
                );
                let hits = laid.clone();
                let origin_x = bounds.origin.x;
                let offset_at: Rc<dyn Fn(Point<Pixels>) -> usize> = Rc::new(move |p| {
                    if showing_placeholder {
                        return 0;
                    }
                    let Some((start, top, line)) = hits
                        .iter()
                        .rev()
                        .find(|(_, top, _)| p.y >= *top)
                        .or(hits.first())
                    else {
                        return 0;
                    };
                    let local = point(p.x - origin_x, (p.y - *top).max(px(0.0)));
                    let index = line
                        .closest_index_for_position(local, line_height)
                        .unwrap_or_else(|end| end);
                    start + index.min(line.len())
                });
                window.set_cursor_style(gpui::CursorStyle::IBeam, &hitbox);
                listen_for_mouse(input.focus, input.edit, hitbox, offset_at, window);

                // Where an offset into a paragraph sits, relative to the paragraph's origin.
                let position = |line: &gpui::WrappedLine, index: usize| {
                    line.position_for_index(index, line_height)
                        .unwrap_or_else(|| point(line.width(), line.size(line_height).height - line_height))
                };
                let selection = mark.min(cursor)..mark.max(cursor);
                for (start, top, line) in laid.iter() {
                    let origin = point(bounds.origin.x, *top);
                    let end = start + line.len();
                    if !showing_placeholder && !selection.is_empty()
                        && selection.start <= end && selection.end >= *start
                    {
                        // The selection, one visual row at a time.
                        let from = position(line, selection.start.max(*start) - start);
                        let to = match selection.end > end {
                            true => point(line.width() + px(4.0), line.size(line_height).height - line_height),
                            false => position(line, selection.end - start),
                        };
                        let mut row_y = from.y;
                        while row_y <= to.y {
                            let left = if row_y == from.y { from.x } else { px(0.0) };
                            let right = if row_y == to.y { to.x } else { bounds.size.width };
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(origin.x + left, origin.y + row_y),
                                    size(right - left, line_height),
                                ),
                                selection_color,
                            ));
                            row_y += line_height;
                        }
                    }
                    let _ = line.paint(origin, line_height, gpui::TextAlign::Left, None, window, cx);

                    let holds_caret = match showing_placeholder {
                        true => *start == 0,
                        false => (*start..=end).contains(&cursor),
                    };
                    if holds_caret {
                        let at = match showing_placeholder {
                            true => point(px(0.0), px(0.0)),
                            false => position(line, cursor - start),
                        };
                        let caret = point(origin.x + at.x, origin.y + at.y);
                        let packed = ((f32::from(caret.x).to_bits() as u64) << 32)
                            | f32::from(caret.y + line_height).to_bits() as u64;
                        caret_seen.store(packed, Ordering::Relaxed);
                        if show_caret {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(caret.x - cursor_width() / 2.0, caret.y),
                                    size(cursor_width(), line_height),
                                ),
                                cursor_color,
                            ));
                        }
                    }
                }
            },
        )
        .size_full();
        gpui::div()
            .relative()
            .w_full()
            .child(
                gpui::div()
                    .text_size(font_size)
                    .line_height(line_height)
                    .text_color(gpui::transparent_black())
                    .child(sizer),
            )
            .child(gpui::div().absolute().top_0().left_0().size_full().child(canvas))
    }

    fn render_element(&self, input: Option<Interactive>, caret: bool) -> impl IntoElement {
        let text = self.text.clone();
        let tints = self.tints.clone();
        let marked = self.marked.clone();
        let placeholder = self.placeholder.clone();
        let cursor = self.cursor;
        let mark = self.mark;
        let font_size = self.style.font_size;
        let line_height = self.style.line_height;
        let text_color = self.style.text_color;
        let placeholder_color = self.style.placeholder_color;
        let cursor_color = self.style.cursor_color;
        let selection_color = self.style.selection_color;
        let align = self.align;
        let blink = self.blink.clone();
        let painted = self.painted.clone();
        let scroll_x = self.scroll_x.clone();
        let caret_seen = self.caret_px.clone();
        let snapshot = (self.text.len(), cursor, mark);

        canvas(
            move |bounds, window, _cx| {
                let text_style = window.text_style();
                let font = text_style.font();

                let (is_placeholder, display_text, color) = if text.is_empty() {
                    (true, placeholder.clone(), placeholder_color)
                } else {
                    (false, text.clone(), text_color)
                };

                let run = TextRun {
                    len: display_text.len(),
                    font,
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };

                let shaped = window.text_system().shape_line(
                    SharedString::from(display_text),
                    font_size,
                    &[run],
                    None,
                );

                // The text sits centered in a control a little taller than its line, so the
                // margin around it takes presses too.
                let hitbox = window.insert_hitbox(bounds.dilate(px(4.0)), HitboxBehavior::Normal);
                (bounds, shaped, is_placeholder, hitbox)
            },
            move |_, (bounds, shaped, is_placeholder, hitbox), window, cx| {
                // A field drawn as the input handler shows its caret only while focused, blinking
                // while idle; one drawn plainly is drawn by its host only while it is being edited.
                let show_caret = match &input {
                    None => caret,
                    Some(input) => {
                        let focused = input.focus.is_focused(window);
                        caret_visible(&blink, focused, snapshot, &input.edit, cx)
                    }
                };
                let y_offset = (bounds.size.height - line_height).max(px(0.0)) / 2.0;
                let base_y = bounds.origin.y + y_offset;

                let cursor_x = if is_placeholder {
                    px(0.0)
                } else {
                    shaped.x_for_index(cursor)
                };

                // The text scrolls only as far as the caret needs, and shows its start once
                // nothing is being edited.
                let visible_width = bounds.size.width;
                let editing = match &input {
                    None => caret,
                    Some(input) => input.focus.is_focused(window),
                };
                let scroll_offset = match editing && !is_placeholder {
                    true => scroll_to_caret(scroll_x.get(), cursor_x, shaped.width, visible_width),
                    false => px(0.0),
                };
                scroll_x.set(scroll_offset);

                // When right-aligned and the text fits, anchor it to the
                // right edge. If it overflows the field, fall back to the
                // left-anchored cursor-follow so the cursor stays visible.
                let align_offset = match align {
                    TextAlign::Left => px(0.0),
                    TextAlign::Right => (visible_width - shaped.width).max(px(0.0)),
                };

                let text_origin = point(bounds.origin.x + align_offset - scroll_offset, base_y);

                if let Some(input) = input {
                    let layout = Painted {
                        origin: text_origin,
                        line: shaped.clone(),
                        placeholder: is_placeholder,
                    };
                    *painted.lock().unwrap_or_else(|e| e.into_inner()) = Some(layout.clone());
                    (input.register)(bounds, window, cx);
                    let offset_at: Rc<dyn Fn(Point<Pixels>) -> usize> =
                        Rc::new(move |p| layout.offset_for_x(p.x));
                    window.set_cursor_style(gpui::CursorStyle::IBeam, &hitbox);
                    listen_for_mouse(input.focus, input.edit, hitbox, offset_at, window);
                }

                // The caret straddles the edge it is on, so the mask leaves it room.
                let mask = Bounds::new(
                    bounds.origin - point(cursor_width(), px(0.0)),
                    size(bounds.size.width + cursor_width() * 2.0, bounds.size.height),
                );
                window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
                    for (range, color) in tints.iter().filter(|_| !is_placeholder) {
                        let from = shaped.x_for_index(range.start);
                        let to = shaped.x_for_index(range.end);
                        let tint = gpui::Bounds::new(
                            point(text_origin.x + from - px(2.0), base_y + px(1.0)),
                            size(to - from + px(4.0), line_height - px(2.0)),
                        );
                        window.paint_quad(fill(tint, *color).corner_radii(px(3.0)));
                    }

                    if !is_placeholder && mark != cursor {
                        let sel_start = mark.min(cursor);
                        let sel_end = mark.max(cursor);
                        let sel_x_start = shaped.x_for_index(sel_start);
                        let sel_x_end = shaped.x_for_index(sel_end);

                        let sel_bounds = gpui::Bounds::new(
                            point(
                                bounds.origin.x + align_offset + sel_x_start - scroll_offset,
                                base_y,
                            ),
                            size(sel_x_end - sel_x_start, line_height),
                        );
                        window.paint_quad(fill(sel_bounds, selection_color));
                    }

                    let _ = shaped.paint(
                        text_origin,
                        line_height,
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );

                    if let Some(marked) = marked.filter(|_| !is_placeholder) {
                        let start = shaped.x_for_index(marked.start);
                        let end = shaped.x_for_index(marked.end);
                        let underline = gpui::Bounds::new(
                            point(text_origin.x + start, base_y + line_height - px(2.0)),
                            size(end - start, px(1.0)),
                        );
                        window.paint_quad(fill(underline, cursor_color));
                    }

                    // Where the caret is, blinking or not, for menus that open under it.
                    let caret_x = bounds.origin.x + align_offset + cursor_x - scroll_offset;
                    let packed = ((f32::from(caret_x).to_bits() as u64) << 32)
                        | f32::from(base_y + line_height).to_bits() as u64;
                    caret_seen.store(packed, Ordering::Relaxed);

                    if show_caret {
                        let cursor_screen_x = bounds.origin.x + align_offset + cursor_x
                            - scroll_offset
                            - cursor_width() / 2.0;
                        let cursor_bounds = gpui::Bounds::new(
                            point(cursor_screen_x, base_y),
                            size(cursor_width(), line_height),
                        );
                        window.paint_quad(fill(cursor_bounds, cursor_color));
                    }
                });
            },
        )
        .w_full()
        .h(line_height)
    }
}

/// How far to scroll a line `line` wide in a field `visible` wide, now scrolled by `from`, to show
/// the caret at `caret`: not at all while the caret is in view.
fn scroll_to_caret(from: Pixels, caret: Pixels, line: Pixels, visible: Pixels) -> Pixels {
    let max = (line - visible).max(px(0.0));
    // Scrolled to where the caret sits a little inside the edge it reached.
    let least = caret - visible + scroll_margin();
    let most = caret - scroll_margin();
    from.min(most).max(least).min(max).max(px(0.0))
}

/// Registers a field's input handler from its paint, with the field's bounds.
pub(crate) type RegisterInput = Box<dyn FnOnce(Bounds<Pixels>, &mut Window, &mut App)>;

/// What a field drawn with [`TextField::input_element`] needs to take input.
pub(crate) struct Interactive {
    pub(crate) focus: FocusHandle,
    pub(crate) register: RegisterInput,
    pub(crate) edit: EditField,
}

/// Whether the caret shows in this paint, and schedules the repaint for its next toggle.
///
/// The caret stays on for a blink interval after each edit, move or focus, then blinks, or stays
/// on under reduced motion.
pub(crate) fn caret_visible(
    blink: &Mutex<Blink>,
    focused: bool,
    snapshot: (usize, usize, usize),
    edit: &EditField,
    cx: &mut App,
) -> bool {
    let mut blink = blink.lock().unwrap_or_else(|e| e.into_inner());
    if !focused {
        *blink = Blink::default();
        return false;
    }
    let now = Instant::now();
    if blink.seen != Some(snapshot) || blink.since.is_none() {
        blink.seen = Some(snapshot);
        blink.since = Some(now);
    }
    if !crate::motion::enabled(cx) {
        return true;
    }
    let since = blink.since.unwrap_or(now);
    let phases = (now - since).as_millis() / BLINK_INTERVAL.as_millis();
    let next = since + BLINK_INTERVAL * (phases as u32 + 1);
    if blink.due != Some(next) {
        blink.due = Some(next);
        let edit = edit.clone();
        cx.spawn(async move |cx| {
            // A little late rather than early, so the repaint lands in the next phase.
            cx.background_executor()
                .timer(next - now + Duration::from_millis(5))
                .await;
            cx.update(|cx| edit(cx, &mut |_| true));
        })
        .detach();
    }
    phases.is_multiple_of(2)
}

/// Mouse presses and drags on a field place the cursor and select, through `edit`.
pub(crate) fn listen_for_mouse(
    focus: FocusHandle,
    edit: EditField,
    hitbox: gpui::Hitbox,
    offset_at: Rc<dyn Fn(Point<Pixels>) -> usize>,
    window: &mut Window,
) {
    let press_edit = edit.clone();
    let press_offset = offset_at.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble
            || event.button != MouseButton::Left
            || !hitbox.is_hovered(window)
        {
            return;
        }
        window.focus(&focus, cx);
        let offset = press_offset(event.position);
        press_edit(cx, &mut |field| {
            field.press(offset, event.click_count, event.modifiers.shift);
            true
        });
    });
    let move_edit = edit.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        let offset = offset_at(event.position);
        let held = event.pressed_button == Some(MouseButton::Left);
        move_edit(cx, &mut |field| match held {
            true => field.drag_to(offset),
            false => {
                field.release();
                false
            }
        });
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
        if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
            edit(cx, &mut |field| {
                field.release();
                false
            });
        }
    });
}

/// The platform text-input protocol, which counts in UTF-16 code units.
impl TextField {
    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..offset.min(self.text.len())]
            .chars()
            .map(char::len_utf16)
            .sum()
    }

    fn offset_from_utf16(&self, utf16: usize) -> usize {
        let mut units = 0;
        for (offset, ch) in self.text.char_indices() {
            if units >= utf16 {
                return offset;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    /// Text without newlines unless the field is multiline, as typing and pasting insert it.
    fn accepted(&self, text: &str) -> String {
        match self.multiline {
            true => text.to_string(),
            false => text.replace('\n', ""),
        }
    }

    /// The selection, in UTF-16 units.
    pub fn selected_text_range(&self) -> UTF16Selection {
        UTF16Selection {
            range: self.range_to_utf16(&self.selection_range()),
            reversed: self.cursor < self.mark,
        }
    }

    /// The text an input method is composing, in UTF-16 units.
    pub fn marked_text_range(&self) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    /// The text in `range_utf16`, clamped to the field.
    pub fn text_for_range(
        &self,
        range_utf16: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
    ) -> String {
        let range = self.range_from_utf16(&range_utf16);
        *adjusted = Some(self.range_to_utf16(&range));
        self.text[range].to_string()
    }

    /// Replace `range_utf16`, or the composition, or else the selection, with `text`, and end
    /// any composition.
    pub fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str) {
        let range = range_utf16
            .map(|range| self.range_from_utf16(&range))
            .or(self.marked.take())
            .unwrap_or_else(|| self.selection_range());
        let text = self.accepted(text);
        self.splice(range.clone(), &text);
        self.cursor = range.start + text.len();
        self.mark = self.cursor;
        self.marked = None;
    }

    /// Like [`replace_text_in_range`](Self::replace_text_in_range), but the new text stays
    /// marked as a composition, with `selected_utf16` (relative to it) selected.
    pub fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
    ) {
        let range = range_utf16
            .map(|range| self.range_from_utf16(&range))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection_range());
        let text = self.accepted(text);
        self.splice(range.clone(), &text);
        self.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
        let start_utf16 = self.offset_to_utf16(range.start);
        match selected_utf16 {
            Some(selected) => {
                self.mark = self.offset_from_utf16(start_utf16 + selected.start);
                self.cursor = self.offset_from_utf16(start_utf16 + selected.end);
            }
            None => {
                self.cursor = range.start + text.len();
                self.mark = self.cursor;
            }
        }
    }

    /// Commit the composition as ordinary text.
    pub fn unmark_text(&mut self) {
        self.marked = None;
    }
}

/// Connects a [`TextField`] inside a host view to the window's text input, so input methods
/// and, on the web, paste can edit it.
struct TextFieldInput<V: TextFieldHost> {
    view: WeakEntity<V>,
    /// Where the field was painted, which input methods place their candidate window by.
    bounds: Bounds<Pixels>,
}

/// A view that holds a [`TextField`] drawn with [`TextField::input_element`].
pub trait TextFieldHost: Sized + 'static {
    /// The field platform input edits now, if any.
    fn text_field(&mut self) -> Option<&mut TextField>;

    /// Called after platform input changed the field's text, as the host's own key handler
    /// would after a keystroke.
    fn text_field_changed(&mut self, _cx: &mut gpui::Context<Self>) {}
}

impl<V: TextFieldHost> TextFieldInput<V> {
    /// Run `f` on the host's field. When `edits`, tell the host its text changed.
    fn with_field<R>(
        &self,
        edits: bool,
        cx: &mut App,
        f: impl FnOnce(&mut TextField) -> R,
    ) -> Option<R> {
        self.view
            .update(cx, |view, cx| {
                let result = view.text_field().map(f);
                if edits && result.is_some() {
                    view.text_field_changed(cx);
                    cx.notify();
                }
                result
            })
            .ok()
            .flatten()
    }
}

impl<V: TextFieldHost> InputHandler for TextFieldInput<V> {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        self.with_field(false, cx, |field| field.selected_text_range())
    }

    fn marked_text_range(&mut self, _window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.with_field(false, cx, |field| field.marked_text_range())
            .flatten()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        self.with_field(false, cx, |field| {
            field.text_for_range(range_utf16, adjusted_range)
        })
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.with_field(true, cx, |field| {
            field.replace_text_in_range(replacement_range, text)
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.with_field(true, cx, |field| {
            field.replace_and_mark_text_in_range(range_utf16, new_text, new_selected_range)
        });
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut App) {
        self.with_field(true, cx, TextField::unmark_text);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        // The caret's last painted position stands in for the range: input methods only use it
        // to place their candidate window beside the text.
        let caret = self.with_field(false, cx, |field| field.caret_position())?;
        let line = self.bounds.size.height;
        Some(Bounds::new(
            point(caret.x, caret.y - line),
            size(px(1.0), line),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        self.with_field(false, cx, |field| {
            let painted = field.painted.lock().unwrap_or_else(|e| e.into_inner());
            let offset = painted.as_ref()?.offset_for_x(point.x);
            drop(painted);
            Some(field.offset_to_utf16(offset))
        })
        .flatten()
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    fn field(text: &str, cx: &App) -> TextField {
        let mut field = TextField::new("", cx);
        field.set_text(text);
        field
    }

    #[gpui::test]
    fn composition_replaces_itself_and_commits(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::install_themes(cx, Vec::new(), None);
            let mut field = field("ab", cx);
            field.cursor = 1;
            field.mark = 1;
            field.replace_and_mark_text_in_range(None, "k", Some(1..1));
            assert_eq!(field.text, "akb");
            assert_eq!(field.marked_text_range(), Some(1..2));
            field.replace_and_mark_text_in_range(None, "かな", Some(2..2));
            assert_eq!(field.text, "aかなb");
            assert_eq!(field.marked_text_range(), Some(1..3));
            field.replace_text_in_range(None, "仮名");
            assert_eq!(field.text, "a仮名b");
            assert_eq!(field.marked_text_range(), None);
            assert_eq!(field.selected_text_range().range, 3..3);
        });
    }

    #[gpui::test]
    fn ranges_count_utf16_units(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::install_themes(cx, Vec::new(), None);
            let mut field = field("a😀b", cx);
            let mut adjusted = None;
            assert_eq!(field.text_for_range(1..3, &mut adjusted), "😀");
            assert_eq!(adjusted, Some(1..3));
            field.replace_text_in_range(Some(3..4), "c\nd");
            assert_eq!(field.text, "a😀cd", "a single-line field drops newlines");
        });
    }

    #[test]
    fn a_long_line_scrolls_only_to_keep_the_caret_in_view() {
        let at = |from: f32, caret: f32| {
            f32::from(scroll_to_caret(px(from), px(caret), px(500.0), px(100.0)))
        };
        assert_eq!(at(0.0, 50.0), 0.0, "in view");
        assert_eq!(at(200.0, 250.0), 200.0, "in view, scrolled");
        assert!(at(0.0, 300.0) > 200.0, "past the right edge");
        assert!(at(200.0, 150.0) < 150.0, "past the left edge");
        assert_eq!(at(300.0, 0.0), 0.0, "the start shows whole");
        assert_eq!(
            f32::from(scroll_to_caret(px(30.0), px(40.0), px(50.0), px(100.0))),
            0.0,
            "a line that fits doesn't scroll"
        );
    }

    #[gpui::test]
    fn word_moves_skip_what_is_between_words(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::install_themes(cx, Vec::new(), None);
            let mut field = field("one, two_2  x", cx);
            field.cursor = field.text.len();
            assert_eq!(field.word_left(), 12);
            field.cursor = 12;
            assert_eq!(field.word_left(), 5);
            field.cursor = 3;
            assert_eq!(field.word_right(), 10);
        });
    }

    #[gpui::test]
    fn presses_select_by_character_word_and_line(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::install_themes(cx, Vec::new(), None);
            let mut field = field("let x_1 = a.b;", cx);
            assert_eq!(field.word_at(5), 4..7, "inside a word");
            assert_eq!(field.word_at(7), 7..8, "the character after decides");
            assert_eq!(
                field.word_at(11),
                11..12,
                "punctuation runs apart from words"
            );
            assert_eq!(field.word_at(10), 10..11);
            assert_eq!(
                field.word_at(14),
                13..14,
                "the end takes the character before"
            );

            field.press(5, 1, false);
            assert_eq!((field.mark, field.cursor), (5, 5));
            assert!(!field.drag_to(5), "no movement, no change");
            assert!(field.drag_to(1));
            assert_eq!((field.mark, field.cursor), (5, 1));
            field.release();
            field.press(9, 1, true);
            assert_eq!(
                (field.mark, field.cursor),
                (5, 9),
                "shift keeps the other end"
            );
            field.release();

            field.press(5, 2, false);
            assert_eq!(field.selected_text(), "x_1");
            field.drag_to(12);
            assert_eq!(
                field.selected_text(),
                "x_1 = a.b",
                "dragging extends by words"
            );
            field.drag_to(1);
            assert_eq!(field.selected_text(), "let x_1", "and keeps the first word");
            assert_eq!(field.cursor, 0);
            field.release();
            assert!(!field.drag_to(3), "nothing follows a release");

            field.press(2, 3, false);
            assert_eq!(field.selected_text(), field.text);

            let mut lines = TextField::new("", cx).multiline();
            lines.set_text("one\ntwo words\nthree");
            lines.press(6, 3, false);
            assert_eq!(lines.selected_text(), "two words");
            assert_eq!(lines.word_at(3), 3..3, "a newline is no word");
        });
    }

    struct Host {
        field: TextField,
        focus: FocusHandle,
    }

    impl TextFieldHost for Host {
        fn text_field(&mut self) -> Option<&mut TextField> {
            Some(&mut self.field)
        }
    }

    impl gpui::Render for Host {
        fn render(
            &mut self,
            _window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            use gpui::{InteractiveElement, ParentElement, div};
            div().p(px(20.0)).w(px(300.0)).child(
                div()
                    .debug_selector(|| "field".into())
                    .track_focus(&self.focus)
                    .child(
                        self.field
                            .input_element(&self.focus, cx.entity().downgrade()),
                    ),
            )
        }
    }

    #[gpui::test]
    fn the_mouse_places_the_cursor_and_selects(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, MouseButton, MouseDownEvent};
        cx.update(|cx| crate::set_theme(cx, Arc::new(crate::DARK.clone())));
        let (host, cx) = cx.add_window_view(|_, cx| {
            let mut field = TextField::new("", cx);
            field.set_text("hello wide world");
            Host {
                field,
                focus: cx.focus_handle(),
            }
        });
        let bounds = cx.debug_bounds("field").expect("the field is drawn");
        let at = |x: f32| point(bounds.origin.x + px(x), bounds.center().y);
        let state = |cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |host, _| {
                (host.field.mark, host.field.cursor, host.field.dragging())
            })
        };
        let none = Modifiers::default();

        cx.simulate_mouse_down(at(1.0), MouseButton::Left, none);
        assert_eq!(state(cx), (0, 0, true));
        assert!(
            cx.update(|window, cx| host.read(cx).focus.is_focused(window)),
            "a press focuses the field"
        );
        cx.simulate_mouse_move(at(1000.0), MouseButton::Left, none);
        cx.simulate_mouse_up(at(1000.0), MouseButton::Left, none);
        assert_eq!(
            state(cx),
            (0, 16, false),
            "a drag to the end selects everything"
        );

        cx.simulate_click(at(f32::from(bounds.size.width) - 2.0), none);
        assert_eq!(state(cx), (16, 16, false), "a click places the cursor");

        let middle = host.read_with(cx, |host, _| {
            let painted = host.field.painted.lock().unwrap();
            let painted = painted.as_ref().unwrap();
            painted.origin.x + painted.line.x_for_index(8)
        });
        cx.simulate_event(MouseDownEvent {
            position: point(middle, bounds.center().y),
            modifiers: none,
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_mouse_up(point(middle, bounds.center().y), MouseButton::Left, none);
        assert_eq!(state(cx), (6, 10, false), "a double-click selects the word");
    }
}
