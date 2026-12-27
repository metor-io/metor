//! A Markdown editor that shows its source styled in place: markers stay, dimmed, and the
//! content between them takes its formatting, as in Linear or Obsidian's live preview.
//!
//! [`Editor`] is a multiline [`TextField`] drawn through [`Highlight`]: each source line is laid
//! out at its own size, list and quote markers hang in a gutter, and code, quotes and rules get
//! their decorations. Idle, it draws the same layout without a caret, so starting or ending an
//! edit moves nothing. It keeps no undo history: a collaborative host keeps that with its
//! document, and takes the editor's changes with [`TextField::take_edits`].
//!
//! Three blocks are drawn richer than their source, which stays as typed:
//!
//! - **Fenced code** is colored by its language's grammar (feature `syntax`).
//! - **Tables** keep every pipe, but each cell sits at its column's x, a column as wide as its
//!   widest cell. When that is too wide, the wide columns share the room and their cells
//!   wrap. Tab moves between cells, and Enter in the last row adds one.
//! - **Mermaid diagrams** (feature `mermaid`) stand in for their fence while the caret is
//!   outside it, and show under their source while it is inside. A diagram is laid out again
//!   once its source rests, keeping its last good drawing, dimmed, while the source is broken.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui::{
    App, AvailableSpace, Bounds, Corners, CursorStyle, DispatchPhase, Element, ElementId,
    FocusHandle, Font, FontStyle, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, Pixels,
    Point, ShapedLine, SharedString, Size, StrikethroughStyle, Style, TextRun, TextSystem,
    UnderlineStyle, WeakEntity, Window, WindowTextSystem, WrappedLine, fill, point, px, relative,
    size,
};
use web_time::{Duration, Instant};

use crate::markdown::Highlight;
use crate::markdown::diagram::Diagram;
use crate::markdown::highlight::{Line, LineKind, Style as RunStyle};
use crate::row::PILL_RADIUS;
use crate::spell::{self, Check, Misspelling, SpellHandler, Speller, Spelling};
use crate::text_field::{Interactive, caret_visible, cursor_width, listen_for_mouse};
use crate::{BUNDLED_FAMILY, CONTROL_RADIUS, SyntaxColors, TextField, TextFieldHost, Theme, theme};

/// The font sizes an editor lays its lines out at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    /// Body text.
    pub text: Pixels,
    /// Headings, level 1 first.
    pub headings: [Pixels; 6],
}

impl Default for Scale {
    fn default() -> Self {
        let text = px(12.0);
        Self {
            text,
            headings: [px(18.0), px(16.0), px(14.0), text, text, text],
        }
    }
}

impl Scale {
    fn size(&self, kind: LineKind) -> Pixels {
        match kind {
            LineKind::Heading(level) => self.headings[(level.clamp(1, 6) - 1) as usize],
            _ => self.text,
        }
    }

    /// A line's height keeps body text's 20 for 12.
    fn line_height(size: Pixels) -> Pixels {
        px((f32::from(size) * 5.0 / 3.0).round())
    }
}

/// A collaborator's name flag: its height and text size.
const FLAG_HEIGHT: f32 = 14.0;
const FLAG_TEXT: f32 = 10.0;

/// How far a code block's text sits inside its background.
const CODE_INSET: f32 = 8.0;

/// The padding under a code block whose last line is `last`. A closing fence's backticks sit
/// at the top of their line, which leaves as much room under them as the inset does, so a
/// fenced block takes none.
fn code_bottom(last: &str) -> Pixels {
    let last = last.trim_start();
    match last.starts_with("```") || last.starts_with("~~~") {
        true => px(0.0),
        false => px(CODE_INSET),
    }
}
/// How many spaces one step of code indentation is.
const CODE_INDENT: usize = 4;
/// How far each quote level indents, with its bar at the left of the step.
const QUOTE_STEP: f32 = 10.0;
/// How far a diagram sits inside its card.
const DIAGRAM_INSET: f32 = 12.0;
/// The size of a diagram's error, under it.
const DIAGRAM_ERROR_TEXT: f32 = 11.0;
/// How long a diagram's source rests before the diagram is laid out again.
const DIAGRAM_REST: Duration = Duration::from_millis(250);
/// Tables longer than this keep their source's own spacing: every column's width depends on
/// every row.
const MAX_TABLE_ROWS: usize = 200;
/// The narrowest a wrapping table column gets, in ems. A table whose columns can't all be this
/// wide keeps its source's spacing.
const MIN_COLUMN_EMS: f32 = 4.0;

/// A collaborator's selection and caret, drawn in their color. Offsets are into the editor's
/// text; ones past its end are clamped.
#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    /// What they have selected; empty for a bare caret.
    pub range: Range<usize>,
    /// Their caret: one end of `range`.
    pub caret: usize,
    pub color: Hsla,
    /// Shown in a flag over the caret while `flag` is set.
    pub name: SharedString,
    /// Whether to show the name: a host sets it while they are typing.
    pub flag: bool,
}

/// A Markdown editor over a multiline [`TextField`]. See the module docs.
pub struct Editor {
    /// The text, selection and typing. A host's [`TextFieldHost::text_field`] returns it.
    pub field: TextField,
    /// Collaborators' selections, which the host keeps current.
    pub remote: Vec<Remote>,
    scale: Scale,
    /// The text last highlighted, and its highlight.
    cache: RefCell<Option<(String, Rc<Highlight>)>>,
    /// The last paint's layout, which Up and Down move through by visual line.
    laid: Rc<RefCell<Option<Rc<Layout>>>>,
    /// The x Up and Down keep to across lines of different lengths.
    goal_x: Option<Pixels>,
    /// Where the last paint put the editor's top left, in window coordinates.
    origin: Rc<Cell<Option<Point<Pixels>>>>,
    /// Claims clicked links before the browser opens them; see [`Self::on_link`].
    links: Option<LinkHandler>,
    /// The Mermaid diagrams last laid out, by their order in the text.
    diagrams: Rc<RefCell<Diagrams>>,
    /// Takes right-clicks on misspelled words; see [`Self::on_misspelling`].
    spelling: Option<SpellHandler>,
    /// Set when the text is code in this language rather than Markdown; see [`Self::code`].
    language: Option<SharedString>,
}

/// A host's handler for a clicked link's URL. Returns whether it handled the link; when it
/// didn't, the link opens as a URL.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut App) -> bool>;

impl Editor {
    /// An empty editor showing `placeholder`, recording its edits.
    pub fn new(placeholder: impl Into<String>, cx: &App) -> Self {
        Self {
            field: TextField::new(placeholder, cx).multiline().recording(),
            remote: Vec::new(),
            scale: Scale::default(),
            cache: RefCell::default(),
            laid: Rc::default(),
            goal_x: None,
            origin: Rc::default(),
            links: None,
            diagrams: Rc::default(),
            spelling: None,
            language: None,
        }
    }

    /// An empty editor for `language` code, such as `python`: the whole text is one code
    /// block, Enter keeps the indentation, and Tab indents by four spaces.
    pub fn code(
        language: impl Into<SharedString>,
        placeholder: impl Into<String>,
        cx: &App,
    ) -> Self {
        Self {
            language: Some(language.into()),
            ..Self::new(placeholder, cx)
        }
    }

    /// Hands right-clicks on misspelled words to `handler`, while [`Spelling`] is on.
    pub fn on_misspelling(&mut self, handler: SpellHandler) {
        self.spelling = Some(handler);
    }

    /// Lets `handler` claim clicked links first, such as a relative link the host opens
    /// itself.
    pub fn on_link(&mut self, handler: LinkHandler) {
        self.links = Some(handler);
    }

    /// Where `offset` was drawn by the last paint, in window coordinates: the top left of its
    /// line at its x. `None` before the first paint.
    pub fn point_of(&self, offset: usize) -> Option<Point<Pixels>> {
        let origin = self.origin.get()?;
        let at = self.point_in(offset)?;
        Some(point(origin.x + at.x, origin.y + at.y))
    }

    /// The same from the editor's own top left, which holds when the page scrolls.
    pub fn point_in(&self, offset: usize) -> Option<Point<Pixels>> {
        let laid = self.laid.borrow().clone()?;
        Some(laid.position(offset.min(self.field.text.len())).0)
    }

    /// The height of a line of body text or code.
    pub fn line_height(&self) -> Pixels {
        Scale::line_height(self.scale.text)
    }

    /// Lays lines out at `scale`'s sizes.
    pub fn with_scale(mut self, scale: Scale) -> Self {
        self.scale = scale;
        self
    }

    /// The highlight of the current text, computed once per change from the last one.
    pub fn highlight(&self) -> Rc<Highlight> {
        let mut cache = self.cache.borrow_mut();
        let highlight = match (cache.as_ref(), &self.language) {
            (Some((text, highlight)), _) if *text == self.field.text => return highlight.clone(),
            (_, Some(language)) => Highlight::code(language, &self.field.text),
            (Some((text, highlight)), None) => highlight.edited(text, &self.field.text),
            (None, None) => Highlight::new(&self.field.text),
        };
        let highlight = Rc::new(highlight);
        *cache = Some((self.field.text.clone(), highlight.clone()));
        highlight
    }

    /// Dispatches a key: Markdown's shortcuts and list editing first, then the field's keys.
    /// Returns whether the editor used it; ⌘Z, ⇧⌘Z and ⌘S are left to the host.
    pub fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut App) -> bool {
        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        let primary = crate::primary_modifier(mods);
        let vertical = !primary && !mods.alt && matches!(ks.key.as_str(), "up" | "down");
        if !vertical {
            self.goal_x = None;
        }
        let code = self.language.is_some();
        let used = match (primary, ks.key.as_str()) {
            (false, "enter") if code && !mods.shift && !mods.alt && !mods.control => {
                self.new_code_line();
                true
            }
            (false, "tab") if code && !mods.alt && !mods.control => {
                self.indent_code(!mods.shift);
                true
            }
            (true, "b" | "i" | "k") if code => false,
            (true, "b") if !mods.shift => {
                self.wrap("**");
                true
            }
            (true, "i") if !mods.shift => {
                self.wrap("_");
                true
            }
            (true, "k") if !mods.shift => {
                self.link();
                true
            }
            (false, "enter") if !mods.shift && !mods.alt && !mods.control => {
                self.add_table_row() || self.continue_block()
            }
            (false, "tab") if !mods.alt && !mods.control => {
                self.next_cell(!mods.shift) || self.indent(!mods.shift)
            }
            (false, "up") if vertical => self.move_vertically(false, mods.shift),
            (false, "down") if vertical => self.move_vertically(true, mods.shift),
            _ => false,
        };
        used || self.field.handle_key_down(event, cx)
    }

    /// Starts a line as indented as the one before the cursor, and one step deeper after a
    /// line that opens a block.
    fn new_code_line(&mut self) {
        let sel = self.field.selection_range();
        let text = &self.field.text;
        let start = text[..sel.start].rfind('\n').map_or(0, |i| i + 1);
        let before = &text[start..sel.start];
        let indent = before.bytes().take_while(|b| *b == b' ').count();
        let opens = before.trim_end().ends_with([':', '(', '[', '{']);
        let depth = indent + if opens { CODE_INDENT } else { 0 };
        self.field.replace(sel, &format!("\n{}", " ".repeat(depth)));
    }

    /// Indents or outdents every line the selection touches. With nothing selected, Tab
    /// inserts spaces up to the next step.
    fn indent_code(&mut self, deeper: bool) {
        let sel = self.field.selection_range();
        let text = &self.field.text;
        let first = text[..sel.start].rfind('\n').map_or(0, |i| i + 1);
        if deeper && sel.is_empty() {
            let column = text[first..sel.start].chars().count();
            let pad = CODE_INDENT - column % CODE_INDENT;
            self.field.replace(sel, &" ".repeat(pad));
            return;
        }
        let mut starts = vec![first];
        starts.extend(
            text[first..sel.end]
                .match_indices('\n')
                .map(|(i, _)| first + i + 1)
                .filter(|s| *s < sel.end),
        );
        for start in starts.into_iter().rev() {
            let rest = &self.field.text[start..];
            if deeper {
                if !rest.starts_with('\n') {
                    self.field.replace(start..start, &" ".repeat(CODE_INDENT));
                }
            } else {
                let spaces = rest
                    .bytes()
                    .take(CODE_INDENT)
                    .take_while(|b| *b == b' ')
                    .count();
                self.field.replace(start..start + spaces, "");
            }
        }
    }

    /// Wraps the selection in `marker`, or unwraps it when it is already wrapped. With nothing
    /// selected, inserts a pair to type between.
    fn wrap(&mut self, marker: &str) {
        let field = &mut self.field;
        let sel = field.selection_range();
        let m = marker.len();
        let text = &field.text;
        let wrapped = sel.start >= m
            && text[..sel.start].ends_with(marker)
            && text[sel.end..].starts_with(marker);
        if wrapped && !sel.is_empty() {
            field.replace(sel.end..sel.end + m, "");
            field.replace(sel.start - m..sel.start, "");
            (field.mark, field.cursor) = (sel.start - m, sel.end - m);
            return;
        }
        field.replace(sel.end..sel.end, marker);
        field.replace(sel.start..sel.start, marker);
        (field.mark, field.cursor) = (sel.start + m, sel.end + m);
    }

    /// Makes the selection a link and puts the cursor where the URL goes, or inserts an empty
    /// link with the cursor in its text.
    fn link(&mut self) {
        let field = &mut self.field;
        let sel = field.selection_range();
        field.replace(sel.end..sel.end, "]()");
        field.replace(sel.start..sel.start, "[");
        let at = match sel.is_empty() {
            true => sel.start + 1,
            false => sel.end + 3,
        };
        field.move_cursor(at, false);
    }

    /// The line around the cursor, without its line ending.
    fn current_line(&self) -> Range<usize> {
        let text = &self.field.text;
        let cursor = self.field.cursor;
        let start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
        let end = match text[start..end].ends_with('\r') {
            true => end - 1,
            false => end,
        };
        start..end
    }

    /// Enter in a list item or quote starts the next one; Enter in an empty one ends the list.
    fn continue_block(&mut self) -> bool {
        if self.field.has_selection() {
            return false;
        }
        let line = self.current_line();
        let Some(prefix) = Prefix::parse(&self.field.text[line.clone()]) else {
            return false;
        };
        let cursor = self.field.cursor;
        if cursor < line.start + prefix.len {
            return false;
        }
        if self.field.text[line.start + prefix.len..line.end]
            .trim()
            .is_empty()
        {
            self.field.replace(line, "");
            return true;
        }
        self.field
            .replace(cursor..cursor, &format!("\n{}", prefix.next));
        true
    }

    /// The table around the cursor: its lines' indices in the highlight.
    fn table_lines(&self) -> Option<(Rc<Highlight>, Range<usize>)> {
        let highlight = self.highlight();
        let lines = &highlight.lines;
        let ix = lines.partition_point(|l| l.range.end < self.field.cursor);
        if lines.get(ix)?.kind != LineKind::Table {
            return None;
        }
        let is_table = |i: &usize| lines[*i].kind == LineKind::Table;
        let first = (0..ix).rev().take_while(is_table).last().unwrap_or(ix);
        let end = (ix..lines.len()).take_while(is_table).last().unwrap_or(ix) + 1;
        Some((highlight, first..end))
    }

    /// Tab and ⇧Tab in a table move to the next or previous cell, skipping the delimiter row.
    /// Past either end of the table they are left to the host.
    fn next_cell(&mut self, forward: bool) -> bool {
        let Some((highlight, table)) = self.table_lines() else {
            return false;
        };
        let text = &self.field.text;
        let mut starts = Vec::new();
        for (n, line) in highlight.lines[table].iter().enumerate() {
            if n == 1 {
                continue;
            }
            let source = &text[line.range.clone()];
            for cell in table_cells(source) {
                let skip = usize::from(source[cell.clone()].starts_with(' ') && cell.len() > 1);
                starts.push(line.range.start + cell.start + skip);
            }
        }
        let cursor = self.field.cursor;
        let current = starts.iter().rev().find(|s| **s <= cursor).copied();
        let target = match forward {
            true => starts.iter().find(|s| **s > cursor).copied(),
            false => starts
                .iter()
                .rev()
                .find(|s| current.is_none_or(|c| **s < c))
                .copied(),
        };
        let Some(target) = target else {
            return false;
        };
        self.field.move_cursor(target, false);
        true
    }

    /// Enter in a table's last row starts a new row with as many cells; Enter in an empty last
    /// row removes it, ending the table.
    fn add_table_row(&mut self) -> bool {
        if self.field.has_selection() {
            return false;
        }
        let Some((highlight, table)) = self.table_lines() else {
            return false;
        };
        let line = highlight.lines[table.end - 1].range.clone();
        if !line.contains(&self.field.cursor) && line.end != self.field.cursor {
            return false;
        }
        let source = &self.field.text[line.clone()];
        if table.len() > 2 && source.chars().all(|c| c == '|' || c.is_whitespace()) {
            self.field.replace(line, "");
            return true;
        }
        let cells = table_cells(source).len().max(1);
        self.field
            .replace(line.end..line.end, &format!("\n|{}", "  |".repeat(cells)));
        self.field.move_cursor(line.end + 3, false);
        true
    }

    /// Tab and ⇧Tab indent and outdent the list lines the selection touches by two spaces.
    /// Outside lists Tab is left to the host.
    fn indent(&mut self, deeper: bool) -> bool {
        let text = &self.field.text;
        let sel = self.field.selection_range();
        let first = text[..sel.start].rfind('\n').map_or(0, |i| i + 1);
        let starts: Vec<usize> = std::iter::once(first)
            .chain(
                text[first..sel.end]
                    .match_indices('\n')
                    .map(|(i, _)| first + i + 1)
                    .filter(|s| *s < sel.end || sel.is_empty()),
            )
            .collect();
        let is_list = |start: usize| {
            let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
            Prefix::parse(&text[start..end]).is_some_and(|p| p.list)
        };
        if !starts.iter().all(|s| is_list(*s)) {
            return false;
        }
        for start in starts.into_iter().rev() {
            match deeper {
                true => self.field.replace(start..start, "  "),
                false => {
                    let spaces = self.field.text[start..]
                        .bytes()
                        .take(2)
                        .take_while(|b| *b == b' ')
                        .count();
                    self.field.replace(start..start + spaces, "");
                }
            }
        }
        true
    }

    /// Moves the cursor one visual line, keeping its x, through the last paint's layout.
    fn move_vertically(&mut self, down: bool, extend: bool) -> bool {
        let Some(laid) = self.laid.borrow().clone() else {
            return false;
        };
        let (at, line_height) = laid.position(self.field.cursor);
        let x = *self.goal_x.get_or_insert(at.x);
        let y = match down {
            true => at.y + line_height + px(1.0),
            false => at.y - px(1.0),
        };
        let at_y = |y: Pixels| match (y < px(0.0), y >= laid.height) {
            (true, _) => 0,
            (_, true) => self.field.text.len(),
            _ => laid.offset_at(point(x, y)),
        };
        let mut offset = at_y(y);
        if offset == self.field.cursor {
            // In a table row taller than the cell the caret is in, step past the row.
            let row = laid.row_of(self.field.cursor);
            offset = at_y(match down {
                true => row.top + row.height,
                false => row.top - px(1.0),
            });
        }
        self.field.move_cursor(offset, extend);
        true
    }

    /// What a layout is computed from. `caret` is where the local caret is, which opens the
    /// diagram block around it; `None` when nobody here is editing.
    fn inputs(&self, caret: Option<usize>) -> Rc<Inputs> {
        Rc::new(Inputs {
            text: self.field.text.clone(),
            placeholder: self.field.placeholder.clone(),
            highlight: self.highlight(),
            scale: self.scale,
            remote: self.remote.clone(),
            caret,
        })
    }

    /// The editor laid out and drawn without a caret or input: what a description shows when
    /// nobody is editing it.
    pub fn static_element(&self) -> impl IntoElement {
        EditorElement {
            inputs: self.inputs(None),
            font: None,
            laid: self.laid.clone(),
            origin: self.origin.clone(),
            links: self.links.clone(),
            diagrams: self.diagrams.clone(),
            spelling: self.spelling.clone(),
            mode: Mode::Static,
        }
    }

    /// [`static_element`](Self::static_element) that reports presses with the offset under the
    /// pointer, so the host can start editing there. ⌘-clicking a link opens it instead.
    pub fn idle_element(
        &self,
        on_press: impl Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        EditorElement {
            inputs: self.inputs(None),
            font: None,
            laid: self.laid.clone(),
            origin: self.origin.clone(),
            links: self.links.clone(),
            diagrams: self.diagrams.clone(),
            spelling: self.spelling.clone(),
            mode: Mode::Idle(Rc::new(on_press)),
        }
    }

    /// The editor as the window's input handler while `focus` is focused, as
    /// [`TextField::input_element`] draws a field.
    pub fn input_element<V: TextFieldHost>(
        &self,
        focus: &FocusHandle,
        view: WeakEntity<V>,
    ) -> impl IntoElement {
        let field = &self.field;
        EditorElement {
            inputs: self.inputs(Some(field.cursor)),
            font: None,
            laid: self.laid.clone(),
            origin: self.origin.clone(),
            links: self.links.clone(),
            diagrams: self.diagrams.clone(),
            spelling: self.spelling.clone(),
            mode: Mode::Input(Box::new(Live {
                interactive: field.interactive(focus, view),
                cursor: field.cursor,
                mark: field.mark,
                marked: field.marked.clone(),
                blink: field.blink.clone(),
                caret_px: field.caret_px.clone(),
            })),
        }
    }
}

/// A list or quote marker at a line's start, and what Enter continues it with.
#[derive(Debug, PartialEq, Eq)]
struct Prefix {
    /// Bytes of indentation and marker, the space after it included.
    len: usize,
    /// The next line's marker: the same bullet, the next number, an empty box or a quote.
    next: String,
    /// A list item rather than a quote.
    list: bool,
}

impl Prefix {
    fn parse(line: &str) -> Option<Self> {
        let indent = line.bytes().take_while(|b| *b == b' ').count();
        let rest = &line[indent..];
        let pad = " ".repeat(indent);
        if rest.starts_with("> ") {
            return Some(Self {
                len: indent + 2,
                next: format!("{pad}> "),
                list: false,
            });
        }
        let (marker, next) = match rest.as_bytes().first()? {
            b'-' | b'*' | b'+' if rest[1..].starts_with(' ') => {
                (rest[..2].to_string(), rest[..2].to_string())
            }
            b'0'..=b'9' => {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                let delim = rest[digits..].chars().next()?;
                if digits > 9 || !matches!(delim, '.' | ')') || !rest[digits + 1..].starts_with(' ')
                {
                    return None;
                }
                let n: u64 = rest[..digits].parse().ok()?;
                (rest[..digits + 2].to_string(), format!("{}{delim} ", n + 1))
            }
            _ => return None,
        };
        let after = &rest[marker.len()..];
        let task = ["[ ] ", "[x] ", "[X] "]
            .iter()
            .find(|t| after.starts_with(**t));
        Some(Self {
            len: indent + marker.len() + task.map_or(0, |t| t.len()),
            next: format!("{pad}{next}{}", if task.is_some() { "[ ] " } else { "" }),
            list: true,
        })
    }
}

/// What a layout is computed from.
struct Inputs {
    text: String,
    placeholder: String,
    highlight: Rc<Highlight>,
    scale: Scale,
    remote: Vec<Remote>,
    /// The local caret while editing: the diagram block around it shows its source.
    caret: Option<usize>,
}

/// The theme's colors for the parts of a document.
struct Colors {
    text: Hsla,
    marker: Hsla,
    quote: Hsla,
    link: Hsla,
    code: Hsla,
    rule: Hsla,
    syntax: SyntaxColors,
    /// What misspellings are checked with, while spell checking is on.
    spell: Option<Check>,
}

impl Colors {
    fn new(cx: &App) -> Self {
        let theme = theme(cx);
        Self {
            text: theme.text_primary,
            marker: theme.text_tertiary,
            quote: theme.text_secondary,
            link: theme.state_color(crate::StateTone::Active),
            code: theme.bg_secondary,
            rule: theme.border_primary,
            syntax: theme.syntax_colors(),
            spell: Spelling::current(cx),
        }
    }
}

/// One source line laid out. Positions are relative to the editor's top left.
struct Row {
    /// The line's bytes, without its line ending.
    range: Range<usize>,
    /// Where the gutter ends and the wrapped content starts.
    split: usize,
    top: Pixels,
    /// The shape's height, or zero for a line a diagram stands in for.
    height: Pixels,
    shape: Rc<Shape>,
}

/// A table's columns, measured over all its rows.
#[derive(Debug, PartialEq)]
struct Columns {
    /// Where each column's cells start.
    xs: Vec<Pixels>,
    /// Each column's width: its widest cell's, or less when the table is wider than the
    /// editor and its cells wrap.
    widths: Vec<Pixels>,
    /// Each column's alignment, from the delimiter row.
    aligns: Vec<Align>,
    /// Each column's widest cell, which `widths` is under when the column wraps.
    natural: Vec<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

impl Align {
    /// A delimiter row cell's alignment: `:-:` centers and `-:` aligns right.
    fn of(cell: &str) -> Self {
        let cell = cell.trim();
        match (cell.starts_with(':'), cell.ends_with(':') && cell.len() > 1) {
            (true, true) => Self::Center,
            (false, true) => Self::Right,
            _ => Self::Left,
        }
    }
}

impl Columns {
    /// The columns of a table's `lines`, or `None` when it keeps its source's spacing: inside
    /// a list or quote, longer than [`MAX_TABLE_ROWS`], or too wide for `width` even with
    /// every column wrapped to [`MIN_COLUMN_EMS`].
    fn measure(
        inputs: &Inputs,
        lines: &[Line],
        base: &Font,
        colors: &Colors,
        width: Pixels,
        text_system: &WindowTextSystem,
    ) -> Option<Self> {
        if lines.len() > MAX_TABLE_ROWS || lines.iter().any(|l| l.gutter > 0 || l.quote > 0) {
            return None;
        }
        let size = inputs.scale.text;
        let mut widths: Vec<Pixels> = Vec::new();
        let mut aligns: Vec<Align> = Vec::new();
        let mut pipe = px(0.0);
        for (n, line) in lines.iter().enumerate() {
            let source = &inputs.text[line.range.clone()];
            for (k, segment) in table_segments(source).into_iter().enumerate() {
                let range = line.range.start + segment.start..line.range.start + segment.end;
                let w = shape_cell(inputs, range.clone(), size, base, colors, text_system).width;
                if k % 2 == 1 {
                    pipe = pipe.max(w);
                    continue;
                }
                let column = k / 2;
                if widths.len() <= column {
                    widths.resize(column + 1, px(0.0));
                    aligns.resize(column + 1, Align::Left);
                }
                widths[column] = widths[column].max(w);
                if n == 1 {
                    aligns[column] = Align::of(&inputs.text[range]);
                }
            }
        }
        let pipes = pipe * widths.len().saturating_sub(1) as f32;
        let room = width - pipes;
        let natural = widths.clone();
        if widths.iter().copied().sum::<Pixels>() > room {
            widths = Self::share(&widths, room, size * MIN_COLUMN_EMS)?;
        }
        let mut xs = Vec::with_capacity(widths.len());
        let mut x = px(0.0);
        for w in &widths {
            xs.push(x);
            x += *w + pipe;
        }
        Some(Self {
            xs,
            widths,
            aligns,
            natural,
        })
    }

    /// Widths for columns whose natural widths are `natural`, summing to `room`: a column
    /// narrower than an even share keeps its width, and the wider ones split what is left.
    /// `None` when that share is under `min`.
    fn share(natural: &[Pixels], room: Pixels, min: Pixels) -> Option<Vec<Pixels>> {
        let mut order: Vec<usize> = (0..natural.len()).collect();
        order.sort_by(|a, b| f32::from(natural[*a]).total_cmp(&f32::from(natural[*b])));
        let mut widths = natural.to_vec();
        let mut left = room;
        for (k, &column) in order.iter().enumerate() {
            let share = left / (order.len() - k) as f32;
            if natural[column] <= share {
                left -= natural[column];
                continue;
            }
            if share < min {
                return None;
            }
            for &wide in &order[k..] {
                widths[wide] = share.floor();
            }
            break;
        }
        Some(widths)
    }

    /// The columns as a row's key: a row's shape depends on them.
    fn key(&self, delimiter: bool) -> Vec<u32> {
        let bits = |p: &Pixels| f32::from(*p).to_bits();
        let aligns = self.aligns.iter().map(|a| *a as u32);
        std::iter::once(u32::from(delimiter))
            .chain(self.xs.iter().map(bits))
            .chain(self.widths.iter().map(bits))
            .chain(self.natural.iter().map(bits))
            .chain(aligns)
            .collect()
    }
}

/// A table line's cells and the pipes between them, alternating and starting with a cell, as
/// byte ranges relative to the line. A pipe escaped or inside inline code splits nothing.
fn table_segments(line: &str) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut ticks = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'`' => {
                let n = bytes[i..].iter().take_while(|b| **b == b'`').count();
                ticks = match ticks {
                    0 => n,
                    t if t == n => 0,
                    t => t,
                };
                i += n;
                continue;
            }
            b'|' if ticks == 0 => {
                out.push(start..i);
                out.push(i..i + 1);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(start..bytes.len());
    out
}

/// A table line's cells, without the empty ones outside a leading or trailing pipe.
fn table_cells(line: &str) -> Vec<Range<usize>> {
    let segments = table_segments(line);
    let count = segments.len();
    segments
        .into_iter()
        .enumerate()
        .filter(|(k, s)| k % 2 == 0 && !((*k == 0 || *k == count - 1) && s.is_empty()))
        .map(|(_, s)| s)
        .collect()
}

/// Shapes one table cell or pipe on one line, to measure it.
fn shape_cell(
    inputs: &Inputs,
    range: Range<usize>,
    size: Pixels,
    base: &Font,
    colors: &Colors,
    text_system: &WindowTextSystem,
) -> ShapedLine {
    let runs = text_runs(inputs, range.clone(), LineKind::Table, base, colors);
    text_system.shape_line(
        SharedString::from(inputs.text[range].to_string()),
        size,
        &runs,
        None,
    )
}

/// A table row's cell or pipe, placed at its column and wrapped to its width.
struct TableCell {
    /// Its bytes, relative to the line's start.
    range: Range<usize>,
    x: Pixels,
    /// Its column's width, or a pipe's own.
    width: Pixels,
    pipe: bool,
    /// The bytes of the cell's leading whitespace, which `line` leaves out.
    lead: usize,
    /// The leading whitespace's width: where `line` starts, on each of its visual lines.
    pad: Pixels,
    /// The cell past its leading whitespace.
    line: WrappedLine,
}

impl TableCell {
    /// How many visual lines the cell takes.
    fn lines(&self) -> usize {
        self.line.wrap_boundaries().len() + 1
    }

    /// Where index `index` of the cell is drawn, relative to the cell.
    fn position(&self, index: usize, line_height: Pixels) -> Point<Pixels> {
        if index < self.lead {
            return point(self.pad * (index as f32 / self.lead as f32), px(0.0));
        }
        let at = self
            .line
            .position_for_index(index - self.lead, line_height)
            .unwrap_or_else(|| point(self.line.width(), line_height * (self.lines() - 1) as f32));
        point(self.pad + at.x, at.y)
    }

    /// The index in the cell drawn nearest `local`, relative to the cell.
    fn index_at(&self, local: Point<Pixels>, line_height: Pixels) -> usize {
        if self.lead > 0 && local.y < line_height && local.x < self.pad {
            return ((local.x / self.pad).max(0.0) * self.lead as f32).round() as usize;
        }
        let local = point(local.x - self.pad, local.y);
        self.lead + self.content_index_at(local, line_height)
    }

    /// Where index `index` of [`Self::line`] is drawn, relative to it.
    fn content_position(&self, index: usize, line_height: Pixels) -> Point<Pixels> {
        self.line
            .position_for_index(index, line_height)
            .unwrap_or_else(|| point(self.line.width(), line_height * (self.lines() - 1) as f32))
    }

    /// The index in [`Self::line`] drawn nearest `local`, relative to it, on the visual line
    /// `local` is on or the cell's last. Measured with the same positions the caret is drawn
    /// at, so a click lands where a caret shows, even past glyphs a shaper leaves out, such as
    /// a trailing space's.
    fn content_index_at(&self, local: Point<Pixels>, line_height: Pixels) -> usize {
        let last = self.lines() - 1;
        let line = ((local.y / line_height).max(0.0) as usize).min(last);
        let y = line_height * line as f32;
        // A wrapped line starts at its boundary's glyph, which `position_for_index` places at
        // the end of the line before.
        let start = match line {
            0 => 0,
            _ => {
                let b = self.line.wrap_boundaries()[line - 1];
                self.line.runs()[b.run_ix].glyphs[b.glyph_ix].index
            }
        };
        let text = &self.line.text;
        let candidates = text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .map(|i| (i, self.content_position(i, line_height)))
            .filter(|(_, at)| at.y == y)
            .chain(std::iter::once((start, point(px(0.0), y))));
        candidates
            .min_by(|(_, a), (_, b)| {
                let d = |p: &Point<Pixels>| f32::from((p.x - local.x).abs());
                d(a).total_cmp(&d(b))
            })
            .map_or(start, |(i, _)| i)
    }
}

/// What a line's shapes depend on besides the layout's [`Env`]: a later layout reuses the
/// shapes of a line whose key is unchanged.
#[derive(PartialEq, Eq, Hash)]
struct RowKey {
    text: SharedString,
    kind: LineKind,
    quote: u8,
    gutter: usize,
    /// The highlight's runs over the line, relative to its start.
    styles: Vec<(usize, usize, RunStyle)>,
    /// A table row's columns ([`Columns::key`]); empty for other lines.
    columns: Vec<u32>,
}

impl RowKey {
    fn new(inputs: &Inputs, line: &Line, columns: Vec<u32>) -> Self {
        Self {
            text: SharedString::from(inputs.text[line.range.clone()].to_string()),
            kind: line.kind,
            quote: line.quote,
            gutter: line.gutter,
            styles: Self::styles(inputs, line).collect(),
            columns,
        }
    }

    /// The highlight's runs over `line`, relative to its start.
    fn styles(inputs: &Inputs, line: &Line) -> impl Iterator<Item = (usize, usize, RunStyle)> {
        let runs = &inputs.highlight.runs;
        let range = line.range.clone();
        let first = runs.partition_point(|r| r.range.end <= range.start);
        runs[first..]
            .iter()
            .take_while(move |r| r.range.start < range.end)
            .map(move |r| {
                (
                    r.range.start.max(range.start) - range.start,
                    r.range.end.min(range.end) - range.start,
                    r.style,
                )
            })
    }

    /// Whether `line` has this key, compared without building its key.
    fn matches(&self, inputs: &Inputs, line: &Line, columns: &[u32]) -> bool {
        self.columns == columns
            && self.kind == line.kind
            && self.quote == line.quote
            && self.gutter == line.gutter
            && *self.text == inputs.text[line.range.clone()]
            && self.styles.iter().copied().eq(Self::styles(inputs, line))
    }
}

/// A line's shaped gutter and body, shared by every layout that reuses them.
struct Shape {
    key: RowKey,
    kind: LineKind,
    quote: u8,
    line_height: Pixels,
    height: Pixels,
    /// Where the gutter starts: past quote bars and inside a code background.
    inset: Pixels,
    gutter: ShapedLine,
    body: WrappedLine,
    /// Where the content starts.
    body_x: Pixels,
    /// A table row's cells and pipes at their columns, drawn instead of the gutter and body.
    cells: Option<Vec<TableCell>>,
    /// Misspelled words, relative to the line's start.
    misspelled: Vec<Range<usize>>,
}

impl Row {
    /// Where `offset` sits in this row, relative to the row's top left of the editor.
    fn position(&self, offset: usize) -> Point<Pixels> {
        let shape = &self.shape;
        let offset = offset.clamp(self.range.start, self.range.end);
        if let Some(cells) = &shape.cells {
            let index = offset - self.range.start;
            let cell = cells
                .iter()
                .find(|c| c.range.start <= index && index <= c.range.end)
                .or(cells.last());
            return cell.map_or(point(px(0.0), px(0.0)), |c| {
                let at = c.position(index - c.range.start, shape.line_height);
                point(c.x + at.x, at.y)
            });
        }
        if offset < self.split {
            return point(
                shape.inset + shape.gutter.x_for_index(offset - self.range.start),
                px(0.0),
            );
        }
        let index = offset - self.split;
        let at = shape
            .body
            .position_for_index(index, shape.line_height)
            .unwrap_or_else(|| point(shape.body.width(), shape.height - shape.line_height));
        point(shape.body_x + at.x, at.y)
    }

    /// The offset closest to `local`, relative to the row's top left.
    fn offset_at(&self, local: Point<Pixels>) -> usize {
        let shape = &self.shape;
        if let Some(cells) = &shape.cells {
            let Some(cell) = cells
                .iter()
                .rev()
                .find(|c| c.x <= local.x)
                .or(cells.first())
            else {
                return self.range.start;
            };
            let index = cell.index_at(point(local.x - cell.x, local.y), shape.line_height);
            return self.range.start + (cell.range.start + index).min(cell.range.end);
        }
        if local.x < shape.body_x && local.y < shape.line_height && self.split > self.range.start {
            let index = shape.gutter.closest_index_for_x(local.x - shape.inset);
            return self.range.start + index.min(self.split - self.range.start);
        }
        let local = point((local.x - shape.body_x).max(px(0.0)), local.y.max(px(0.0)));
        let index = shape
            .body
            .closest_index_for_position(local, shape.line_height)
            .unwrap_or_else(|end| end);
        (self.split + index).min(self.range.end)
    }
}

/// Everything a layout depends on besides its text: a layout reuses another's shapes only
/// when these match.
#[derive(Clone, PartialEq)]
struct Env {
    base: Font,
    text: Hsla,
    marker: Hsla,
    quote: Hsla,
    link: Hsla,
    syntax: SyntaxColors,
    spell: Option<Check>,
    width: Pixels,
    scale: Scale,
}

/// The editor's text laid out at a width.
struct Layout {
    /// What it was laid out from, so a second request for the same frame reuses it whole.
    inputs: Rc<Inputs>,
    env: Env,
    rows: Vec<Row>,
    /// Mermaid diagrams, each in place of its source or under it.
    blocks: Vec<Block>,
    width: Pixels,
    height: Pixels,
    /// The placeholder is shown: every offset is 0.
    placeholder: bool,
    /// A diagram waits to be laid out again, so the editor paints again next frame.
    animating: bool,
}

/// What laying out diagrams needs from the app, and the editor's diagrams.
struct DiagramEnv<'a> {
    theme: Arc<Theme>,
    text_system: Arc<TextSystem>,
    diagrams: &'a RefCell<Diagrams>,
}

/// An editor's diagrams by their order in the text. Each is laid out again only once its source
/// has rested for [`DIAGRAM_REST`], and keeps showing its last good drawing meanwhile.
#[derive(Default)]
struct Diagrams {
    /// The theme and font the slots were laid out in.
    key: String,
    slots: Vec<Slot>,
}

struct Slot {
    /// The source last seen, and when it changed.
    source: String,
    changed: Instant,
    /// The source last laid out.
    rendered: Option<String>,
    /// The last diagram that laid out.
    diagram: Option<Rc<Diagram>>,
    /// Why `rendered` didn't lay out.
    error: Option<String>,
}

/// What a diagram block shows.
#[derive(Clone)]
struct View {
    diagram: Option<Rc<Diagram>>,
    error: Option<String>,
    /// The drawing is older than the source: dimmed.
    stale: bool,
    /// The source hasn't been laid out yet.
    pending: bool,
}

impl Diagrams {
    /// What the `ordinal`th diagram, whose source is `source`, shows now.
    fn view(
        &mut self,
        ordinal: usize,
        source: &str,
        env: &DiagramEnv,
        font: &Font,
        now: Instant,
    ) -> View {
        let key = format!("{}\u{0}{}", env.theme.name, font.family);
        if self.key != key {
            self.key = key;
            self.slots.clear();
        }
        // A diagram already laid out from this source, as after one above it was added.
        let known = self
            .slots
            .iter()
            .find(|s| s.rendered.as_deref() == Some(source) && s.error.is_none())
            .and_then(|s| s.diagram.clone());
        if self.slots.len() <= ordinal {
            self.slots.resize_with(ordinal + 1, || Slot {
                source: String::new(),
                changed: now,
                rendered: None,
                diagram: None,
                error: None,
            });
        }
        let slot = &mut self.slots[ordinal];
        if slot.source != source {
            slot.source = source.to_owned();
            slot.changed = now;
        }
        if let Some(diagram) = known {
            slot.rendered = Some(source.to_owned());
            slot.diagram = Some(diagram);
            slot.error = None;
        }
        let fresh = slot.rendered.as_deref() == Some(source);
        let first = slot.diagram.is_none() && slot.error.is_none();
        if !fresh && (first || now.duration_since(slot.changed) >= DIAGRAM_REST) {
            match Diagram::render(source, &env.theme, font, &env.text_system) {
                Ok(diagram) => {
                    slot.diagram = Some(Rc::new(diagram));
                    slot.error = None;
                }
                Err(error) => slot.error = Some(error),
            }
            slot.rendered = Some(source.to_owned());
        }
        let pending = slot.rendered.as_deref() != Some(source);
        View {
            diagram: slot.diagram.clone(),
            error: slot.error.clone(),
            stale: pending || slot.error.is_some(),
            pending,
        }
    }
}

/// A diagram block: in place of its fence's lines when `open` is false, else under them.
struct Block {
    /// The fence's source, fences included.
    fence: Range<usize>,
    top: Pixels,
    height: Pixels,
    open: bool,
    /// How much the diagram is scaled down to fit the width.
    scale: f32,
    view: View,
}

impl Block {
    fn new(fence: Range<usize>, open: bool, view: View, width: Pixels) -> Self {
        let inset = px(DIAGRAM_INSET);
        let (scale, mut height) = match &view.diagram {
            Some(d) => {
                let room = f32::from((width - inset * 2.0).max(px(1.0)));
                let scale = (room / f32::from(d.size.width).max(1.0)).min(1.0);
                (scale, d.size.height * scale + inset * 2.0)
            }
            None => (1.0, inset * 2.0),
        };
        if view.error.is_some() {
            height += Scale::line_height(px(DIAGRAM_ERROR_TEXT));
        }
        Self {
            fence,
            top: px(0.0),
            height,
            open,
            scale,
            view,
        }
    }
}

impl Layout {
    /// The layout of `inputs`: the one in `cell` if it was laid out from the same inputs in
    /// the same environment, else a new one, which reuses the unchanged lines of the one in
    /// `cell` and replaces it.
    ///
    /// `base` is the font the element's text style gives, read while that style applies:
    /// layout's measure callback runs outside it, where only gpui's default font is set.
    fn cached(
        cell: &RefCell<Option<Rc<Layout>>>,
        inputs: &Rc<Inputs>,
        base: &Font,
        colors: &Colors,
        width: Pixels,
        text_system: &WindowTextSystem,
        diagrams: Option<&DiagramEnv>,
    ) -> Rc<Layout> {
        let env = Env {
            base: base.clone(),
            text: colors.text,
            marker: colors.marker,
            quote: colors.quote,
            link: colors.link,
            syntax: colors.syntax,
            spell: colors.spell.clone(),
            width,
            scale: inputs.scale,
        };
        let prev = cell.borrow().clone();
        if let Some(prev) = &prev
            && Rc::ptr_eq(&prev.inputs, inputs)
            && prev.env == env
        {
            return prev.clone();
        }
        let laid = Rc::new(Self::new(
            inputs,
            env,
            colors,
            prev.as_deref(),
            text_system,
            diagrams,
        ));
        *cell.borrow_mut() = Some(laid.clone());
        laid
    }

    fn new(
        inputs: &Rc<Inputs>,
        env: Env,
        colors: &Colors,
        prev: Option<&Layout>,
        text_system: &WindowTextSystem,
        diagrams: Option<&DiagramEnv>,
    ) -> Self {
        let base = env.base.clone();
        let width = env.width;
        let placeholder = inputs.text.is_empty();
        let mut rows = Vec::with_capacity(inputs.highlight.lines.len());
        let mut top = px(0.0);
        if placeholder {
            let size = inputs.scale.text;
            let line_height = Scale::line_height(size);
            let run = TextRun {
                len: inputs.placeholder.len(),
                font: base.clone(),
                color: colors.marker,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let body = shape(text_system, &inputs.placeholder, size, &[run], width);
            let height = body.size(line_height).height.max(line_height);
            rows.push(Row {
                range: 0..0,
                split: 0,
                top,
                shape: Rc::new(Shape {
                    key: RowKey {
                        text: SharedString::default(),
                        kind: LineKind::Text,
                        quote: 0,
                        gutter: 0,
                        styles: Vec::new(),
                        columns: Vec::new(),
                    },
                    kind: LineKind::Text,
                    quote: 0,
                    line_height,
                    height,
                    inset: px(0.0),
                    gutter: text_system.shape_line(SharedString::default(), size, &[], None),
                    body,
                    body_x: px(0.0),
                    cells: None,
                    misspelled: Vec::new(),
                }),
                height,
            });
            return Self {
                inputs: inputs.clone(),
                env,
                rows,
                blocks: Vec::new(),
                width,
                height,
                placeholder,
                animating: false,
            };
        }
        // The previous layout's rows, when it was laid out the same way. A line is matched
        // first with the row at its index and the row as far from the end, which covers the
        // lines before and after an edit, and only then looked up by key.
        let prev = prev
            .filter(|prev| prev.env == env && !prev.placeholder)
            .map_or(&[][..], |prev| &prev.rows[..]);
        let lines = &inputs.highlight.lines;
        let count = lines.len();
        let mut by_key: Option<HashMap<&RowKey, &Rc<Shape>>> = None;
        let (mut planned, animating) = Self::plan_blocks(inputs, diagrams, &base, width);
        planned.reverse();
        let mut blocks: Vec<Block> = Vec::new();
        // The lines a closed block stands in for, and a block that goes under its lines.
        let mut hidden = 0..0;
        let mut under: Option<(usize, Block)> = None;
        let mut table: Option<(Range<usize>, Option<Rc<Columns>>)> = None;
        for (ix, line) in lines.iter().enumerate() {
            if planned.last().is_some_and(|(l, _)| l.start == ix) {
                let (block_lines, mut block) = planned.pop().expect("checked above");
                match block.open {
                    true => under = Some((block_lines.end, block)),
                    false => {
                        block.top = top;
                        top += block.height;
                        hidden = block_lines;
                        blocks.push(block);
                    }
                }
            }
            let columns = match line.kind {
                LineKind::Table => {
                    if !table.as_ref().is_some_and(|(r, _)| r.contains(&ix)) {
                        let end = ix
                            + lines[ix..]
                                .iter()
                                .take_while(|l| l.kind == LineKind::Table)
                                .count();
                        let columns = Columns::measure(
                            inputs,
                            &lines[ix..end],
                            &base,
                            colors,
                            width,
                            text_system,
                        );
                        table = Some((ix..end, columns.map(Rc::new)));
                    }
                    table.as_ref().and_then(|(rows, columns)| {
                        columns.clone().map(|c| (c, ix - rows.start == 1))
                    })
                }
                _ => None,
            };
            let key_columns = columns.as_ref().map_or(Vec::new(), |(c, d)| c.key(*d));
            let split = line.range.start + line.gutter;
            let from_end = (prev.len() + ix).checked_sub(count);
            let near = [Some(ix), from_end]
                .into_iter()
                .flatten()
                .filter_map(|ix| prev.get(ix))
                .find(|row| row.shape.key.matches(inputs, line, &key_columns));
            let shape = match near {
                Some(row) => row.shape.clone(),
                None => {
                    let key = RowKey::new(inputs, line, key_columns);
                    let by_key = by_key.get_or_insert_with(|| {
                        prev.iter().map(|r| (&r.shape.key, &r.shape)).collect()
                    });
                    match by_key.get(&key) {
                        Some(&shape) => shape.clone(),
                        None => Rc::new(Shape::new(
                            inputs,
                            line,
                            key,
                            &base,
                            colors,
                            width,
                            text_system,
                            columns.as_ref().map(|(c, d)| (&**c, *d)),
                        )),
                    }
                }
            };
            let shown = !hidden.contains(&ix);
            let height = if shown { shape.height } else { px(0.0) };
            // A code block is padded above and below as on its sides.
            let code = shown && line.kind == LineKind::Code;
            let code_at = |ix: usize| {
                lines.get(ix).is_some_and(|l| l.kind == LineKind::Code) && !hidden.contains(&ix)
            };
            if code && (ix == 0 || !code_at(ix - 1)) {
                top += px(CODE_INSET);
            }
            let row_top = match shown {
                true => top,
                false => blocks.last().map_or(top, |b| b.top),
            };
            rows.push(Row {
                range: line.range.clone(),
                split,
                top: row_top,
                height,
                shape,
            });
            top += height;
            if code && !code_at(ix + 1) {
                top += code_bottom(&inputs.text[line.range.clone()]);
            }
            if under.as_ref().is_some_and(|(end, _)| *end == ix + 1) {
                let (_, mut block) = under.take().expect("checked above");
                block.top = top;
                top += block.height;
                blocks.push(block);
            }
        }
        Self {
            inputs: inputs.clone(),
            env,
            rows,
            blocks,
            width,
            height: top,
            placeholder,
            animating,
        }
    }

    /// The diagram blocks to lay out, each with the indices of its fence's lines, and whether
    /// one waits to be laid out again.
    fn plan_blocks(
        inputs: &Inputs,
        diagrams: Option<&DiagramEnv>,
        base: &Font,
        width: Pixels,
    ) -> (Vec<(Range<usize>, Block)>, bool) {
        let Some(env) = diagrams.filter(|_| Diagram::ENABLED) else {
            return (Vec::new(), false);
        };
        let lines = &inputs.highlight.lines;
        let now = Instant::now();
        let mut state = env.diagrams.borrow_mut();
        let mut animating = false;
        let mut out = Vec::new();
        let fences = inputs
            .highlight
            .fences
            .iter()
            .filter(|f| f.language == "mermaid");
        for (ordinal, fence) in fences.enumerate() {
            let source = &inputs.text[fence.code.clone()];
            let view = state.view(ordinal, source, env, base, now);
            animating |= view.pending;
            if view.diagram.is_none() && view.error.is_none() {
                continue;
            }
            let first = lines.partition_point(|l| l.range.end < fence.range.start);
            let end = lines
                .partition_point(|l| l.range.start < fence.range.end.max(fence.range.start + 1));
            let caret_in = inputs
                .caret
                .is_some_and(|c| fence.range.start <= c && c <= fence.range.end);
            let open = caret_in || view.diagram.is_none();
            out.push((
                first..end.max(first + 1),
                Block::new(fence.range.clone(), open, view, width),
            ));
        }
        (out, animating)
    }

    /// The rows that intersect `top..bottom`, relative to the editor's top.
    fn rows_between(&self, top: Pixels, bottom: Pixels) -> Range<usize> {
        let from = self.rows.partition_point(|r| r.top + r.height <= top);
        let to = self.rows.partition_point(|r| r.top < bottom);
        from..to.max(from)
    }

    /// The row holding `offset`: the last that starts at or before it.
    fn row_of(&self, offset: usize) -> &Row {
        let ix = self.rows.partition_point(|r| r.range.start <= offset);
        &self.rows[ix.saturating_sub(1)]
    }

    /// The misspelled word at `offset`, ends included.
    fn misspelling_at(&self, offset: usize) -> Option<Range<usize>> {
        if self.placeholder {
            return None;
        }
        let row = self.row_of(offset);
        let at = offset.checked_sub(row.range.start)?;
        row.shape
            .misspelled
            .iter()
            .find(|r| r.start <= at && at <= r.end)
            .map(|r| row.range.start + r.start..row.range.start + r.end)
    }

    /// Where `offset` sits, and its line's height.
    fn position(&self, offset: usize) -> (Point<Pixels>, Pixels) {
        let row = self.row_of(offset);
        if self.placeholder {
            return (point(px(0.0), row.top), row.shape.line_height);
        }
        let at = row.position(offset);
        (point(at.x, row.top + at.y), row.shape.line_height)
    }

    /// The offset closest to `p`, relative to the editor's top left.
    fn offset_at(&self, p: Point<Pixels>) -> usize {
        if self.placeholder {
            return 0;
        }
        // A diagram: in place of its source, its start; under its source, its end.
        if let Some(block) = self
            .blocks
            .iter()
            .find(|b| b.top <= p.y && p.y < b.top + b.height)
        {
            return match block.open {
                true => block.fence.end,
                false => block.fence.start,
            };
        }
        let ix = self
            .rows
            .partition_point(|r| r.top <= p.y)
            .saturating_sub(1);
        let row = &self.rows[ix];
        row.offset_at(point(p.x, p.y - row.top))
    }

    /// Rectangles covering `range`, one per visual line, relative to the editor's top left.
    /// With `to_edge`, lines the range runs past end at the editor's right edge, as a
    /// selection does; without, they end at the text, as an inline code background does.
    fn rects(&self, range: Range<usize>, to_edge: bool) -> Vec<Bounds<Pixels>> {
        let mut rects = Vec::new();
        if range.is_empty() || self.placeholder {
            return rects;
        }
        let first = self.rows.partition_point(|r| r.range.end < range.start);
        for row in &self.rows[first..] {
            if row.range.start > range.end {
                break;
            }
            if row.height == px(0.0) {
                continue;
            }
            if row.range.start == range.end && range.end != row.range.end {
                continue;
            }
            if let Some(cells) = &row.shape.cells {
                let line_height = row.shape.line_height;
                for cell in cells {
                    let start = row.range.start + cell.range.start;
                    let end = row.range.start + cell.range.end;
                    let (from, to) = (range.start.max(start), range.end.min(end));
                    if from > to || (from == to && !(to_edge && range.end > end)) {
                        continue;
                    }
                    let a = cell.position(from - start, line_height);
                    let b = cell.position(to - start, line_height);
                    let mut y = a.y;
                    while y <= b.y {
                        let left = if y == a.y { a.x } else { px(0.0) };
                        let right = match (y == b.y, to_edge && range.end > to) {
                            (true, false) => b.x,
                            _ => cell.width.max(b.x),
                        };
                        if right > left {
                            rects.push(Bounds::new(
                                point(cell.x + left, row.top + y),
                                size(right - left, line_height),
                            ));
                        }
                        y += line_height;
                    }
                }
                continue;
            }
            let from = row.position(range.start.max(row.range.start));
            let past_end = range.end > row.range.end;
            let to = row.position(range.end.min(row.range.end));
            let mut y = from.y;
            while y <= to.y {
                let left = if y == from.y {
                    from.x
                } else {
                    row.shape.body_x
                };
                let right = match (y == to.y, past_end && to_edge) {
                    (true, false) => to.x,
                    (true, true) => to.x + px(4.0),
                    (false, true) => self.width,
                    (false, false) => row.shape.body_x + row.shape.body.width(),
                };
                if right > left {
                    rects.push(Bounds::new(
                        point(left, row.top + y),
                        size(right - left, row.shape.line_height),
                    ));
                }
                y += row.shape.line_height;
            }
        }
        rects
    }
}

impl Shape {
    /// Shapes `line`, whose key is `key`.
    #[allow(clippy::too_many_arguments)]
    fn new(
        inputs: &Inputs,
        line: &Line,
        key: RowKey,
        base: &Font,
        colors: &Colors,
        width: Pixels,
        text_system: &WindowTextSystem,
        columns: Option<(&Columns, bool)>,
    ) -> Self {
        let size = inputs.scale.size(line.kind);
        let line_height = Scale::line_height(size);
        let misspelled = colors.spell.as_ref().map_or_else(Vec::new, |check| {
            Self::misspelled(inputs, line, &check.speller.borrow())
        });
        if let Some((columns, delimiter)) = columns {
            let source = &inputs.text[line.range.clone()];
            let cells: Vec<TableCell> = table_segments(source)
                .into_iter()
                .enumerate()
                .map(|(k, range)| {
                    let at = line.range.start + range.start..line.range.start + range.end;
                    let pipe = k % 2 == 1;
                    let column = k / 2;
                    let (start, width) = (columns.xs[column], columns.widths[column]);
                    // The leading whitespace pads every visual line of the cell, and a wrapping
                    // cell keeps as much clear before the next pipe.
                    let text = &inputs.text[at.clone()];
                    let lead = if pipe {
                        0
                    } else {
                        text.len() - text.trim_start().len()
                    };
                    let pad = match lead {
                        0 => px(0.0),
                        _ => {
                            shape_cell(
                                inputs,
                                at.start..at.start + lead,
                                size,
                                base,
                                colors,
                                text_system,
                            )
                            .width
                        }
                    };
                    let wrap = match !pipe && width < columns.natural[column] {
                        true => (width - pad * 2.0).max(px(1.0)),
                        false => Pixels::MAX,
                    };
                    let body = at.start + lead..at.end;
                    let runs = text_runs(inputs, body.clone(), LineKind::Table, base, colors);
                    let shaped = shape(text_system, &inputs.text[body], size, &runs, wrap);
                    // A wrapped cell fills its column, so only a cell on one line aligns.
                    let room = match shaped.wrap_boundaries().is_empty() {
                        true => (width - pad - shaped.unwrapped_layout.width).max(px(0.0)),
                        false => px(0.0),
                    };
                    let x = match (pipe, columns.aligns[column]) {
                        (true, _) => start + width,
                        (_, _) if delimiter => start,
                        (_, Align::Left) => start,
                        (_, Align::Center) => start + room / 2.0,
                        (_, Align::Right) => start + room,
                    };
                    TableCell {
                        range,
                        x,
                        width: match pipe {
                            true => shaped.unwrapped_layout.width,
                            false => width,
                        },
                        pipe,
                        lead,
                        pad,
                        line: shaped,
                    }
                })
                .collect();
            let lines = cells.iter().map(TableCell::lines).max().unwrap_or(1);
            return Self {
                key,
                kind: line.kind,
                quote: line.quote,
                line_height,
                height: line_height * lines as f32,
                inset: px(0.0),
                gutter: text_system.shape_line(SharedString::default(), size, &[], None),
                body: WrappedLine::default(),
                body_x: px(0.0),
                cells: Some(cells),
                misspelled,
            };
        }
        let inset = match line.kind {
            LineKind::Code => px(CODE_INSET),
            _ => px(QUOTE_STEP * line.quote as f32),
        };
        let split = line.range.start + line.gutter;
        let runs = |range: Range<usize>| text_runs(inputs, range, line.kind, base, colors);
        let gutter = text_system.shape_line(
            SharedString::from(inputs.text[line.range.start..split].to_string()),
            size,
            &runs(line.range.start..split),
            None,
        );
        let body_x = inset + gutter.width;
        let body = shape(
            text_system,
            &inputs.text[split..line.range.end],
            size,
            &runs(split..line.range.end),
            // Code wraps short of the right edge by its left inset.
            (width
                - body_x
                - if line.kind == LineKind::Code {
                    inset
                } else {
                    px(0.0)
                })
            .max(px(1.0)),
        );
        let height = body.size(line_height).height.max(line_height);
        Self {
            key,
            kind: line.kind,
            quote: line.quote,
            line_height,
            height,
            inset,
            gutter,
            body,
            body_x,
            cells: None,
            misspelled,
        }
    }

    /// The misspelled words of `line`'s prose, relative to its start. Code, links, markers
    /// and a list's or quote's gutter aren't prose.
    fn misspelled(inputs: &Inputs, line: &Line, speller: &Speller) -> Vec<Range<usize>> {
        if matches!(line.kind, LineKind::Code | LineKind::Rule) {
            return Vec::new();
        }
        let range = line.range.clone();
        let mut prose = vec![true; range.len()];
        prose[..line.gutter.min(range.len())].fill(false);
        let runs = &inputs.highlight.runs;
        let first = runs.partition_point(|r| r.range.end <= range.start);
        for run in runs[first..]
            .iter()
            .take_while(|r| r.range.start < range.end)
        {
            let style = run.style;
            if style.marker || style.code || style.link || style.token.is_some() {
                let from = run.range.start.max(range.start) - range.start;
                let to = run.range.end.min(range.end) - range.start;
                prose[from..to].fill(false);
            }
        }
        let text = &inputs.text[range];
        spell::words(text, |i| prose[i])
            .into_iter()
            .filter(|word| !speller.check(&text[word.clone()]))
            .collect()
    }
}

/// Shapes one line of text, wrapped at `width`.
fn shape(
    text_system: &WindowTextSystem,
    text: &str,
    size: Pixels,
    runs: &[TextRun],
    width: Pixels,
) -> WrappedLine {
    text_system
        .shape_text(
            SharedString::from(text.to_string()),
            size,
            runs,
            Some(width),
            None,
        )
        .ok()
        .and_then(|mut lines| lines.pop())
        .unwrap_or_default()
}

/// The text runs that draw `range` of the source, covering it whole.
fn text_runs(
    inputs: &Inputs,
    range: Range<usize>,
    kind: LineKind,
    base: &Font,
    colors: &Colors,
) -> Vec<TextRun> {
    let runs = &inputs.highlight.runs;
    let mut out = Vec::new();
    let mut at = range.start;
    let mut push = |len: usize, style: RunStyle| {
        if len == 0 {
            return;
        }
        let mut font = base.clone();
        if kind == LineKind::Code || style.code {
            font.family = SharedString::new_static(BUNDLED_FAMILY);
        }
        font.weight = match (kind, style.strong) {
            (_, true) => FontWeight::BOLD,
            (LineKind::Heading(_), false) => FontWeight::SEMIBOLD,
            _ => font.weight,
        };
        if style.emphasis {
            font.style = FontStyle::Italic;
        }
        let color = match () {
            _ if style.marker => colors.marker,
            _ if let Some(token) = style.token => colors.syntax.color(token),
            _ if style.link => colors.link,
            _ if style.quote => colors.quote,
            _ => colors.text,
        };
        out.push(TextRun {
            len,
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: style.strike.then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(color),
            }),
        });
    };
    let first = runs.partition_point(|r| r.range.end <= range.start);
    for run in runs[first..]
        .iter()
        .take_while(|r| r.range.start < range.end)
    {
        let start = run.range.start.max(at);
        push(start - at, RunStyle::default());
        let end = run.range.end.min(range.end);
        push(end - start, run.style);
        at = end;
    }
    push(range.end.saturating_sub(at), RunStyle::default());
    out
}

type PressFn = Rc<dyn Fn(usize, &MouseDownEvent, &mut Window, &mut App)>;

/// How an editor element takes input.
enum Mode {
    Static,
    Idle(PressFn),
    Input(Box<Live>),
}

/// What an editor drawn as the input handler paints its selection and caret from.
struct Live {
    interactive: Interactive,
    cursor: usize,
    mark: usize,
    marked: Option<Range<usize>>,
    blink: std::sync::Arc<std::sync::Mutex<crate::text_field::Blink>>,
    caret_px: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

struct EditorElement {
    inputs: Rc<Inputs>,
    /// The font from the element's text style, read in `request_layout`.
    font: Option<Font>,
    laid: Rc<RefCell<Option<Rc<Layout>>>>,
    origin: Rc<Cell<Option<Point<Pixels>>>>,
    links: Option<LinkHandler>,
    diagrams: Rc<RefCell<Diagrams>>,
    spelling: Option<SpellHandler>,
    mode: Mode,
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = (Rc<Layout>, Option<Hitbox>);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        let inputs = self.inputs.clone();
        let cell = self.laid.clone();
        let diagrams = self.diagrams.clone();
        let font = window.text_style().font();
        self.font = Some(font.clone());
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(width) => width,
                _ => px(10_000.0),
            });
            let env = DiagramEnv {
                theme: theme(cx),
                text_system: cx.text_system().clone(),
                diagrams: &diagrams,
            };
            let laid = Layout::cached(
                &cell,
                &inputs,
                &font,
                &Colors::new(cx),
                width,
                window.text_system(),
                Some(&env),
            );
            Size::new(width, laid.height)
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> (Rc<Layout>, Option<Hitbox>) {
        let font = self
            .font
            .clone()
            .unwrap_or_else(|| window.text_style().font());
        let env = DiagramEnv {
            theme: theme(cx),
            text_system: cx.text_system().clone(),
            diagrams: &self.diagrams,
        };
        let laid = Layout::cached(
            &self.laid,
            &self.inputs,
            &font,
            &Colors::new(cx),
            bounds.size.width,
            window.text_system(),
            Some(&env),
        );
        let hitbox = match self.mode {
            Mode::Static => None,
            _ => Some(window.insert_hitbox(bounds, HitboxBehavior::Normal)),
        };
        (laid, hitbox)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        (laid, hitbox): &mut (Rc<Layout>, Option<Hitbox>),
        window: &mut Window,
        cx: &mut App,
    ) {
        let colors = Colors::new(cx);
        let theme = theme(cx);
        let origin = bounds.origin;
        self.origin.set(Some(origin));
        let at = |p: Point<Pixels>| point(origin.x + p.x, origin.y + p.y);
        let mode = std::mem::replace(&mut self.mode, Mode::Static);
        // Only the rows the content mask shows are drawn: most of a long document is off
        // screen.
        let mask = window.content_mask().bounds;
        let visible = laid.rows_between(
            mask.origin.y - origin.y,
            mask.origin.y + mask.size.height - origin.y,
        );
        let shown = &laid.rows[visible.clone()];

        if let Some(hitbox) = hitbox.clone() {
            // Idle, a plain click opens a link; editing, a plain click places the caret, so
            // a link takes the primary modifier.
            let plain = matches!(mode, Mode::Idle(_));
            let link_at = {
                let (laid, highlight) = (laid.clone(), self.inputs.highlight.clone());
                Rc::new(move |p: Point<Pixels>| {
                    let offset = laid.offset_at(point(p.x - origin.x, p.y - origin.y));
                    highlight.link_at(offset).map(|l| l.url.clone())
                })
            };
            let over_link = |window: &Window, link_at: &dyn Fn(Point<Pixels>) -> Option<String>| {
                hitbox.is_hovered(window)
                    && (plain || crate::primary_modifier(&window.modifiers()))
                    && link_at(window.mouse_position()).is_some()
            };
            let hand = over_link(window, &*link_at);
            window.set_cursor_style(
                if hand {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                },
                &hitbox,
            );
            // Repaint when the pointer crosses a link's edge, so the cursor follows.
            {
                let link_at = link_at.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |_: &gpui::MouseMoveEvent, phase, window, _| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let now = hitbox.is_hovered(window)
                        && (plain || crate::primary_modifier(&window.modifiers()))
                        && link_at(window.mouse_position()).is_some();
                    if now != hand {
                        window.refresh();
                    }
                });
            }
            listen_for_links(
                link_at.clone(),
                plain,
                hitbox.clone(),
                self.links.clone(),
                window,
            );
            if let (Some(handler), Some(check)) = (self.spelling.clone(), colors.spell.clone())
                && !matches!(mode, Mode::Static)
            {
                listen_for_misspellings(
                    laid.clone(),
                    origin,
                    hitbox.clone(),
                    check,
                    handler,
                    window,
                );
            }
            match &mode {
                Mode::Idle(on_press) => {
                    let (laid, on_press) = (laid.clone(), on_press.clone());
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble
                            || event.button != MouseButton::Left
                            || !hitbox.is_hovered(window)
                            || crate::primary_modifier(&event.modifiers)
                            || link_at(event.position).is_some()
                        {
                            return;
                        }
                        let p = event.position;
                        on_press(
                            laid.offset_at(point(p.x - origin.x, p.y - origin.y)),
                            event,
                            window,
                            cx,
                        );
                    });
                }
                Mode::Input(live) => {
                    let offset_laid = laid.clone();
                    let offset_at: Rc<dyn Fn(Point<Pixels>) -> usize> = Rc::new(move |p| {
                        offset_laid.offset_at(point(p.x - origin.x, p.y - origin.y))
                    });
                    listen_for_tasks(
                        laid.clone(),
                        self.inputs.highlight.clone(),
                        origin,
                        hitbox.clone(),
                        live.interactive.edit.clone(),
                        window,
                    );
                    listen_for_mouse(
                        live.interactive.focus.clone(),
                        live.interactive.edit.clone(),
                        hitbox,
                        offset_at,
                        window,
                    );
                }
                Mode::Static => {}
            }
        }

        // Code blocks' backgrounds, one per run of code lines, and quote bars. A block that
        // starts above the window is drawn from its start.
        let is_code = |ix: usize| {
            let row = &laid.rows[ix];
            row.shape.kind == LineKind::Code && row.height > px(0.0)
        };
        let mut ix = visible.start;
        while ix > 0 && ix < laid.rows.len() && is_code(ix) && is_code(ix - 1) {
            ix -= 1;
        }
        while ix < visible.end {
            if is_code(ix) {
                let first = laid.rows[ix].top;
                while ix + 1 < laid.rows.len() && is_code(ix + 1) {
                    ix += 1;
                }
                let last = &laid.rows[ix];
                window.paint_quad(
                    fill(
                        Bounds::new(
                            at(point(px(0.0), first - px(CODE_INSET))),
                            size(
                                laid.width,
                                last.top + last.height - first
                                    + px(CODE_INSET)
                                    + code_bottom(&laid.inputs.text[last.range.clone()]),
                            ),
                        ),
                        colors.code,
                    )
                    .corner_radii(Corners::all(px(CONTROL_RADIUS))),
                );
            }
            ix += 1;
        }
        // Diagram blocks: a card, the diagram centered on it, and any error under it.
        let font = self
            .font
            .clone()
            .unwrap_or_else(|| window.text_style().font());
        let (mask_top, mask_bottom) = (
            mask.origin.y - origin.y,
            mask.origin.y + mask.size.height - origin.y,
        );
        for block in laid
            .blocks
            .iter()
            .filter(|b| b.top < mask_bottom && b.top + b.height > mask_top)
        {
            window.paint_quad(
                fill(
                    Bounds::new(
                        at(point(px(0.0), block.top)),
                        size(laid.width, block.height),
                    ),
                    colors.code,
                )
                .corner_radii(Corners::all(px(CONTROL_RADIUS))),
            );
            let inset = px(DIAGRAM_INSET);
            let mut y = block.top + inset;
            if let Some(diagram) = &block.view.diagram {
                let drawn = diagram.size.width * block.scale;
                let x = ((laid.width - drawn) / 2.0).max(inset);
                let alpha = if block.view.stale { 0.5 } else { 1.0 };
                diagram.paint(at(point(x, y)), block.scale, alpha, &font, window, cx);
                y += diagram.size.height * block.scale;
            }
            if let Some(error) = &block.view.error {
                let run = TextRun {
                    len: error.len(),
                    font: font.clone(),
                    color: theme.error_accent,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    SharedString::from(error.clone()),
                    px(DIAGRAM_ERROR_TEXT),
                    &[run],
                    None,
                );
                let _ = line.paint(
                    at(point(inset, y)),
                    Scale::line_height(px(DIAGRAM_ERROR_TEXT)),
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
        if laid.animating {
            window.request_animation_frame();
        }

        for row in shown {
            for level in 0..row.shape.quote {
                window.paint_quad(
                    fill(
                        Bounds::new(
                            at(point(px(QUOTE_STEP * level as f32), row.top)),
                            size(px(2.0), row.height),
                        ),
                        colors.rule,
                    )
                    .corner_radii(Corners::all(px(1.0))),
                );
            }
        }

        // Inline code backgrounds, for the runs in the rows shown.
        let runs = &self.inputs.highlight.runs;
        let span = match (shown.first(), shown.last()) {
            (Some(first), Some(last)) => first.range.start..last.range.end,
            _ => 0..0,
        };
        let first_run = runs.partition_point(|r| r.range.end <= span.start);
        for run in runs[first_run..]
            .iter()
            .take_while(|r| r.range.start < span.end)
            .filter(|r| r.style.code)
        {
            for rect in laid.rects(run.range.clone(), false) {
                let rect = Bounds::new(at(rect.origin), rect.size).dilate(px(1.0));
                window.paint_quad(
                    fill(rect, colors.code).corner_radii(Corners::all(px(PILL_RADIUS))),
                );
            }
        }

        // Collaborators' selections, under the text as the local one is.
        let clamp = |offset: usize| {
            let text = &self.inputs.text;
            let mut offset = offset.min(text.len());
            while !text.is_char_boundary(offset) {
                offset -= 1;
            }
            offset
        };
        for remote in &self.inputs.remote {
            let range = clamp(remote.range.start)..clamp(remote.range.end);
            if range.is_empty() {
                continue;
            }
            for rect in laid.rects(range, true) {
                window.paint_quad(fill(
                    Bounds::new(at(rect.origin), rect.size),
                    remote.color.opacity(0.25),
                ));
            }
        }

        if let Mode::Input(live) = &mode
            && live.cursor != live.mark
        {
            let selection = live.mark.min(live.cursor)..live.mark.max(live.cursor);
            for rect in laid.rects(selection, true) {
                window.paint_quad(fill(
                    Bounds::new(at(rect.origin), rect.size),
                    theme.text_selection,
                ));
            }
        }

        for row in shown.iter().filter(|r| r.height > px(0.0)) {
            if let Some(cells) = &row.shape.cells {
                let line_height = row.shape.line_height;
                let lines = (row.height / line_height).round() as usize;
                for cell in cells {
                    // A pipe repeats down a row its neighbours wrap, so columns stay ruled.
                    let copies = if cell.pipe { lines.max(1) } else { 1 };
                    for copy in 0..copies {
                        let _ = cell.line.paint(
                            at(point(
                                cell.x + cell.pad,
                                row.top + line_height * copy as f32,
                            )),
                            line_height,
                            gpui::TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
                continue;
            }
            let top = at(point(row.shape.inset, row.top));
            let _ = row.shape.gutter.paint(
                top,
                row.shape.line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            let body = at(point(row.shape.body_x, row.top));
            let _ = row.shape.body.paint(
                body,
                row.shape.line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            if row.shape.kind == LineKind::Rule {
                let from = row.shape.body_x + row.shape.body.width() + px(8.0);
                if from < laid.width {
                    window.paint_quad(fill(
                        Bounds::new(
                            at(point(from, row.top + row.shape.line_height / 2.0)),
                            size(laid.width - from, px(1.0)),
                        ),
                        colors.rule,
                    ));
                }
            }
        }

        // Misspellings, except the word being typed.
        let caret = match &mode {
            Mode::Input(live) => Some(live.cursor),
            _ => None,
        };
        for row in shown.iter().filter(|r| r.height > px(0.0)) {
            for word in &row.shape.misspelled {
                let word = row.range.start + word.start..row.range.start + word.end;
                if caret.is_some_and(|c| word.start <= c && c <= word.end) {
                    continue;
                }
                for rect in laid.rects(word, false) {
                    window.paint_underline(
                        at(point(
                            rect.origin.x,
                            rect.origin.y + rect.size.height - px(4.0),
                        )),
                        rect.size.width,
                        &UnderlineStyle {
                            thickness: px(1.0),
                            color: Some(theme.error_accent),
                            wavy: true,
                        },
                    );
                }
            }
        }

        // Collaborators' carets, and the names of those typing.
        let font = self
            .font
            .clone()
            .unwrap_or_else(|| window.text_style().font());
        for remote in &self.inputs.remote {
            let (caret, line_height) = laid.position(clamp(remote.caret));
            let caret = at(caret);
            window.paint_quad(fill(
                Bounds::new(
                    point(caret.x - px(1.0), caret.y),
                    size(px(2.0), line_height),
                ),
                remote.color,
            ));
            if !remote.flag {
                continue;
            }
            let run = TextRun {
                len: remote.name.len(),
                font: font.clone(),
                color: theme.bg_primary,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let name =
                window
                    .text_system()
                    .shape_line(remote.name.clone(), px(FLAG_TEXT), &[run], None);
            let flag = Bounds::new(
                point(caret.x - px(1.0), caret.y - px(FLAG_HEIGHT)),
                size(name.width + px(8.0), px(FLAG_HEIGHT)),
            );
            window.paint_quad(fill(flag, remote.color).corner_radii(Corners::all(px(PILL_RADIUS))));
            let _ = name.paint(
                point(flag.origin.x + px(4.0), flag.origin.y),
                px(FLAG_HEIGHT),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        let Mode::Input(live) = mode else {
            return;
        };
        if let Some(marked) = live.marked.clone() {
            for rect in laid.rects(marked, false) {
                let line = Bounds::new(
                    at(point(
                        rect.origin.x,
                        rect.origin.y + rect.size.height - px(2.0),
                    )),
                    size(rect.size.width, px(1.0)),
                );
                window.paint_quad(fill(line, colors.text));
            }
        }
        let focused = live.interactive.focus.is_focused(window);
        let snapshot = (self.inputs.text.len(), live.cursor, live.mark);
        let show = caret_visible(&live.blink, focused, snapshot, &live.interactive.edit, cx);
        (live.interactive.register)(bounds, window, cx);
        let (caret, line_height) = laid.position(live.cursor);
        let caret = at(caret);
        let packed = ((f32::from(caret.x).to_bits() as u64) << 32)
            | f32::from(caret.y + line_height).to_bits() as u64;
        live.caret_px.store(packed, Ordering::Relaxed);
        if show {
            window.paint_quad(fill(
                Bounds::new(
                    point(caret.x - cursor_width() / 2.0, caret.y),
                    size(cursor_width(), line_height),
                ),
                colors.text,
            ));
        }
    }
}

/// Opens the link under a click: any click when `plain`, otherwise one with the primary
/// modifier.
fn listen_for_links(
    link_at: Rc<dyn Fn(Point<Pixels>) -> Option<String>>,
    plain: bool,
    hitbox: Hitbox,
    links: Option<LinkHandler>,
    window: &mut Window,
) {
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble
            || event.button != MouseButton::Left
            || !hitbox.is_hovered(window)
            || !(plain || crate::primary_modifier(&event.modifiers))
        {
            return;
        }
        if let Some(url) = link_at(event.position) {
            if !links.as_ref().is_some_and(|claim| claim(&url, window, cx)) {
                cx.open_url(&url);
            }
            cx.stop_propagation();
        }
    });
}

/// A right-click on a misspelled word goes to the host's handler, with suggestions.
fn listen_for_misspellings(
    laid: Rc<Layout>,
    origin: Point<Pixels>,
    hitbox: Hitbox,
    check: Check,
    handler: SpellHandler,
    window: &mut Window,
) {
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble
            || event.button != MouseButton::Right
            || !hitbox.is_hovered(window)
        {
            return;
        }
        let p = point(event.position.x - origin.x, event.position.y - origin.y);
        let Some(range) = laid.misspelling_at(laid.offset_at(p)) else {
            return;
        };
        let word = laid.inputs.text[range.clone()].to_owned();
        let suggestions = check.speller.borrow().suggest(&word);
        let misspelling = Misspelling {
            range,
            word,
            suggestions,
        };
        handler(misspelling, event.position, window, cx);
        cx.stop_propagation();
    });
}

/// A click on a task's box toggles it, as an edit.
fn listen_for_tasks(
    laid: Rc<Layout>,
    highlight: Rc<Highlight>,
    origin: Point<Pixels>,
    hitbox: Hitbox,
    edit: crate::text_field::EditField,
    window: &mut Window,
) {
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble
            || event.button != MouseButton::Left
            || event.click_count != 1
            || event.modifiers.shift
            || !hitbox.is_hovered(window)
        {
            return;
        }
        let offset = laid.offset_at(point(
            event.position.x - origin.x,
            event.position.y - origin.y,
        ));
        if let Some(task) = highlight.task_at(offset) {
            let (range, with) = task.toggle();
            edit(cx, &mut |field| {
                field.replace(range.clone(), with);
                true
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_continue_lists_and_quotes() {
        let p = |s: &str| Prefix::parse(s).map(|p| (p.len, p.next, p.list));
        assert_eq!(p("- a"), Some((2, "- ".into(), true)));
        assert_eq!(p("  * [x] done"), Some((8, "  * [ ] ".into(), true)));
        assert_eq!(p("9. nine"), Some((3, "10. ".into(), true)));
        assert_eq!(p("3) x"), Some((3, "4) ".into(), true)));
        assert_eq!(p("> q"), Some((2, "> ".into(), false)));
        assert_eq!(p("-a"), None);
        assert_eq!(p("2023. was"), Some((6, "2024. ".into(), true)));
        assert_eq!(p("plain"), None);
    }

    /// The editor's per-keystroke cost on long documents (plan 14 §5 of Circular).
    ///
    /// Run with `cargo test -p metor-gpui --release --lib editor_scale -- --ignored
    /// --nocapture`. Set `METOR_EDITOR_CORPUS` to a Markdown file to measure real text; it is
    /// repeated or cut to each size. Without it, a synthetic document is used.
    #[test]
    #[ignore]
    fn editor_scale() {
        use std::time::{Duration, Instant};

        let corpus = std::env::var("METOR_EDITOR_CORPUS")
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_else(|| {
                let mut s = String::new();
                for i in 0..200 {
                    s.push_str(&format!(
                        "## Section {i}\n\nSome **bold** text, some *emphasis*, `code` and a \
                         [link](https://example.com/{i}). A sentence long enough to wrap at \
                         the editor's width, so layout has real work to do on each line.\n\n\
                         - a list item\n- another, with `code`\n  - nested\n\n> a quote\n\n\
                         ```rust\nfn main() {{ println!(\"{i}\"); }}\n```\n\n"
                    ));
                }
                s
            });
        let text_system = bench_text_system();
        let base = gpui::font(crate::BUNDLED_FAMILY);
        let colors = test_colors();
        let width = px(760.0);
        let inputs = |text: &str| {
            Rc::new(Inputs {
                text: text.to_string(),
                placeholder: String::new(),
                highlight: Rc::new(Highlight::new(text)),
                scale: Scale::default(),
                remote: Vec::new(),
                caret: None,
            })
        };
        let time = |runs: u32, mut f: Box<dyn FnMut() + '_>| {
            let start = Instant::now();
            for _ in 0..runs {
                f();
            }
            start.elapsed() / runs
        };
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;

        eprintln!(
            "{:>6} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}",
            "KB", "lines", "parse", "cold", "warm", "key", "enter"
        );
        for kb in [10usize, 50, 100, 200, 500] {
            let mut text = String::new();
            while text.len() < kb * 1024 {
                text.push_str(&corpus);
            }
            let mut cut = kb * 1024;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            let lines = text.lines().count();
            let parse = time(5, Box::new(|| drop(Highlight::new(&text))));
            let first = inputs(&text);
            // Cold: every line shaped, as on the first frame.
            let cold = time(
                3,
                Box::new(|| {
                    let ts = gpui::WindowTextSystem::new(text_system.clone());
                    let cell = RefCell::new(None);
                    drop(Layout::cached(
                        &cell, &first, &base, &colors, width, &ts, None,
                    ));
                }),
            );
            // Warm: the same text in new inputs, as the next frame renders it.
            let ts = gpui::WindowTextSystem::new(text_system.clone());
            let cell = RefCell::new(None);
            drop(Layout::cached(
                &cell, &first, &base, &colors, width, &ts, None,
            ));
            let warm = time(
                5,
                Box::new(|| {
                    let again = Rc::new(Inputs {
                        text: text.clone(),
                        placeholder: String::new(),
                        highlight: first.highlight.clone(),
                        scale: Scale::default(),
                        remote: Vec::new(),
                        caret: None,
                    });
                    drop(Layout::cached(
                        &cell, &again, &base, &colors, width, &ts, None,
                    ));
                }),
            );
            // A keystroke in the middle: parse, then lay out twice (measure and prepaint),
            // with every other line served from the cache.
            let mid = {
                let mut at = text.len() / 2;
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                at
            };
            let mut prev = first.clone();
            let mut n = 0;
            let key = time(
                10,
                Box::new(|| {
                    let mut edited = prev.text.clone();
                    edited.insert(mid + n, 'x');
                    n += 1;
                    let next = Rc::new(Inputs {
                        highlight: Rc::new(prev.highlight.edited(&prev.text, &edited)),
                        text: edited,
                        placeholder: String::new(),
                        scale: Scale::default(),
                        remote: Vec::new(),
                        caret: None,
                    });
                    drop(Layout::cached(
                        &cell, &next, &base, &colors, width, &ts, None,
                    ));
                    drop(Layout::cached(
                        &cell, &next, &base, &colors, width, &ts, None,
                    ));
                    prev = next;
                }),
            );
            let mut prev = first.clone();
            let mut n = 0;
            let enter = time(
                10,
                Box::new(|| {
                    let mut edited = prev.text.clone();
                    edited.insert(mid + n, '\n');
                    n += 1;
                    let next = Rc::new(Inputs {
                        highlight: Rc::new(prev.highlight.edited(&prev.text, &edited)),
                        text: edited,
                        placeholder: String::new(),
                        scale: Scale::default(),
                        remote: Vec::new(),
                        caret: None,
                    });
                    drop(Layout::cached(
                        &cell, &next, &base, &colors, width, &ts, None,
                    ));
                    drop(Layout::cached(
                        &cell, &next, &base, &colors, width, &ts, None,
                    ));
                    prev = next;
                }),
            );
            eprintln!(
                "{kb:>6} {lines:>6} {:>8.2}ms {:>8.2}ms {:>8.2}ms {:>8.2}ms {:>8.2}ms",
                ms(parse),
                ms(cold),
                ms(warm),
                ms(key),
                ms(enter)
            );
        }
    }

    fn editor(text: &str, cursor: usize, cx: &mut App) -> Editor {
        crate::install_themes(cx, Vec::new(), None);
        let mut editor = Editor::new("", cx);
        editor.field.set_text(text);
        editor.field.cursor = cursor;
        editor.field.mark = cursor;
        editor
    }

    #[gpui::test]
    fn enter_continues_and_ends_lists(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut e = editor("- one", 5, cx);
            assert!(e.continue_block());
            assert_eq!(e.field.text, "- one\n- ");
            assert!(e.continue_block(), "Enter in an empty item ends the list");
            assert_eq!(e.field.text, "- one\n");
            assert_eq!(e.field.cursor, 6);
            let edits = e.field.take_edits();
            assert_eq!(edits.len(), 2, "each change is recorded");
            let mut plain = editor("text", 4, cx);
            assert!(!plain.continue_block());
        });
    }

    #[gpui::test]
    fn shortcuts_wrap_and_unwrap(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut e = editor("a word b", 2, cx);
            e.field.cursor = 6;
            e.wrap("**");
            assert_eq!(e.field.text, "a **word** b");
            assert_eq!((e.field.mark, e.field.cursor), (4, 8));
            e.wrap("**");
            assert_eq!(e.field.text, "a word b");
            let mut l = editor("see", 0, cx);
            l.field.cursor = 3;
            l.link();
            assert_eq!(l.field.text, "[see]()");
            assert_eq!(l.field.cursor, 6);
        });
    }

    #[gpui::test]
    fn tab_indents_list_lines_only(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut e = editor("- a\n- b", 0, cx);
            e.field.cursor = 7;
            assert!(e.indent(true));
            assert_eq!(e.field.text, "  - a\n  - b");
            assert!(e.indent(false));
            assert_eq!(e.field.text, "- a\n- b");
            let mut p = editor("text", 0, cx);
            assert!(!p.indent(true));
        });
    }

    #[gpui::test]
    fn code_keeps_its_indentation(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::set_theme(cx, std::sync::Arc::new(crate::DARK.clone()));
            let mut e = Editor::code("python", "", cx);
            e.field.set_text("def f():");
            e.field.move_cursor(8, false);
            e.new_code_line();
            assert_eq!(e.field.text, "def f():\n    ");
            e.field.replace(13..13, "a = 1");
            e.field.move_cursor(18, false);
            e.new_code_line();
            assert_eq!(e.field.text, "def f():\n    a = 1\n    ");
            e.indent_code(false);
            assert_eq!(e.field.text, "def f():\n    a = 1\n");

            e.field.set_text("a\n\nb\nc");
            (e.field.mark, e.field.cursor) = (0, 5);
            e.indent_code(true);
            assert_eq!(
                e.field.text, "    a\n\n    b\nc",
                "whole lines, not blank ones"
            );
        });
    }

    #[gpui::test]
    fn code_is_not_read_as_markdown(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::set_theme(cx, std::sync::Arc::new(crate::DARK.clone()));
            let mut e = Editor::code("python", "", cx);
            e.field.set_text("# not a heading\n- 1");
            let highlight = e.highlight();
            assert!(highlight.lines.iter().all(|l| l.kind == LineKind::Code));
            assert!(highlight.runs.iter().all(|r| !r.style.marker));
        });
    }

    /// A text system that shapes without a display, with the bundled font.
    fn bench_text_system() -> Arc<TextSystem> {
        let text_system = Arc::new(gpui::TextSystem::new(gpui_platform::bench_text_system()));
        text_system
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/IoskeleyMonoNerdFont-Regular.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/IoskeleyMonoNerdFont-Bold.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/IoskeleyMonoNerdFont-Italic.ttf"
                )),
            ])
            .unwrap();
        text_system
    }

    fn test_colors() -> Colors {
        Colors {
            text: gpui::black(),
            marker: gpui::black(),
            quote: gpui::black(),
            link: gpui::black(),
            code: gpui::black(),
            rule: gpui::black(),
            syntax: crate::DARK.syntax_colors(),
            spell: None,
        }
    }

    /// `text` laid out at 760 wide, with diagrams when `diagrams` is given.
    fn lay_out(text: &str, caret: Option<usize>, diagrams: Option<&RefCell<Diagrams>>) -> Layout {
        lay_out_at(text, caret, diagrams, px(760.0), None)
    }

    fn lay_out_at(
        text: &str,
        caret: Option<usize>,
        diagrams: Option<&RefCell<Diagrams>>,
        width: Pixels,
        spell: Option<Check>,
    ) -> Layout {
        let shared = bench_text_system();
        let text_system = WindowTextSystem::new(shared.clone());
        let colors = Colors {
            spell,
            ..test_colors()
        };
        let base = gpui::font(crate::BUNDLED_FAMILY);
        let inputs = Rc::new(Inputs {
            text: text.to_string(),
            placeholder: String::new(),
            highlight: Rc::new(Highlight::new(text)),
            scale: Scale::default(),
            remote: Vec::new(),
            caret,
        });
        let env = Env {
            base: base.clone(),
            text: colors.text,
            marker: colors.marker,
            quote: colors.quote,
            link: colors.link,
            syntax: colors.syntax,
            spell: colors.spell.clone(),
            width,
            scale: Scale::default(),
        };
        let diagram_env = diagrams.map(|diagrams| DiagramEnv {
            theme: Arc::new(crate::DARK.clone()),
            text_system: shared,
            diagrams,
        });
        Layout::new(
            &inputs,
            env,
            &colors,
            None,
            &text_system,
            diagram_env.as_ref(),
        )
    }

    #[test]
    fn table_segments_skip_escaped_and_code_pipes() {
        let line = r"| a \| b | `x|y` | c |";
        let parts: Vec<&str> = table_segments(line).into_iter().map(|r| &line[r]).collect();
        assert_eq!(
            parts,
            ["", "|", r" a \| b ", "|", " `x|y` ", "|", " c ", "|", ""]
        );
        let cells: Vec<&str> = table_cells(line).into_iter().map(|r| &line[r]).collect();
        assert_eq!(
            cells,
            [r" a \| b ", " `x|y` ", " c "],
            "edge cells outside the pipes drop"
        );
        assert_eq!(
            table_cells("a | b").len(),
            2,
            "pipes at the edges are optional"
        );
    }

    #[test]
    fn table_columns_line_up_and_offsets_round_trip() {
        let text = "| a | bbbbbbbb |\n| - | --: |\n| cccccccc | d |\n\nafter";
        let laid = lay_out(text, None, None);
        let pipes = |row: &Row| -> Vec<Pixels> {
            let cells = row
                .shape
                .cells
                .as_ref()
                .expect("a table row is laid out in columns");
            cells
                .iter()
                .enumerate()
                .filter(|(k, _)| k % 2 == 1)
                .map(|(_, c)| c.x)
                .collect()
        };
        let first = pipes(&laid.rows[0]);
        assert_eq!(first.len(), 3);
        for row in &laid.rows[1..3] {
            assert_eq!(
                pipes(row),
                first,
                "every row's pipes sit at the same columns"
            );
        }
        assert!(
            laid.rows.last().unwrap().shape.cells.is_none(),
            "a paragraph isn't a table"
        );
        // The right-aligned column puts `d` against the pipe after it.
        let d = text.find('d').unwrap();
        let at = laid.position(d).0;
        let pipe_after = first[2];
        assert!(
            pipe_after - at.x < px(20.0) && at.x < pipe_after,
            "{at:?} {pipe_after:?}"
        );
        // A click where an offset is drawn puts the caret there again.
        for offset in 0..text.find("after").unwrap() {
            if !text.is_char_boundary(offset) || text.as_bytes().get(offset) == Some(&b'\n') {
                continue;
            }
            let (p, line_height) = laid.position(offset);
            let back = laid.offset_at(point(p.x + px(0.5), p.y + line_height / 2.0));
            assert_eq!(
                laid.position(back).0,
                p,
                "offset {offset} came back as {back}"
            );
        }
    }

    #[cfg(feature = "spell")]
    #[test]
    fn misspellings_are_found_in_prose_only() {
        let text = "Teh title\n\nA mispeled word, `mispeled` code and [mispeled](https://x.y).\n\n```\nmispeled\n```\n- mispeled item";
        let check = Check {
            speller: Rc::new(RefCell::new(Speller::english())),
            generation: 0,
        };
        let laid = lay_out_at(text, None, None, px(760.0), Some(check));
        let found: Vec<&str> = laid
            .rows
            .iter()
            .flat_map(|row| {
                row.shape
                    .misspelled
                    .iter()
                    .map(|r| &text[row.range.start + r.start..row.range.start + r.end])
            })
            .collect();
        assert_eq!(
            found,
            ["Teh", "mispeled", "mispeled"],
            "the heading, the prose and the list item"
        );
        let at = text.find("mispeled").unwrap();
        assert_eq!(laid.misspelling_at(at + 3), Some(at..at + 8));
        assert_eq!(laid.misspelling_at(text.find("word").unwrap()), None);
    }

    #[test]
    fn narrow_columns_keep_their_width_and_wide_ones_share() {
        let w = |v: &[f32]| v.iter().map(|x| px(*x)).collect::<Vec<_>>();
        let shared = Columns::share(&w(&[10.0, 300.0, 40.0, 500.0]), px(400.0), px(48.0));
        assert_eq!(shared, Some(w(&[10.0, 175.0, 40.0, 175.0])));
        assert_eq!(
            Columns::share(&w(&[300.0, 300.0]), px(80.0), px(48.0)),
            None,
            "too narrow to wrap"
        );
    }

    #[test]
    fn wide_tables_wrap_inside_their_columns() {
        let text = "| System | Frame | Linux |\n| --- | --- | --- |\n| `cpu` | `FrameMap<u16, CoreStats>` plus totals and a good deal more prose | `/proc/stat` |\n| `mem` | fixed | `/proc/meminfo` |";
        let width = px(400.0);
        let laid = lay_out_at(text, None, None, width, None);
        let rows = &laid.rows;
        let line_height = rows[0].shape.line_height;
        let pipes = |row: &Row| -> Vec<Pixels> {
            let cells = row
                .shape
                .cells
                .as_ref()
                .expect("a wide table still lays out in columns");
            cells.iter().filter(|c| c.pipe).map(|c| c.x).collect()
        };
        for row in &rows[1..] {
            assert_eq!(
                pipes(row),
                pipes(&rows[0]),
                "every row's pipes sit at the same columns"
            );
        }
        let cells = rows[2].shape.cells.as_ref().unwrap();
        assert!(
            cells
                .iter()
                .all(|c| c.x + c.pad + c.line.width() <= width + px(1.0)),
            "nothing runs past the edge"
        );
        let wrapped = cells.iter().find(|c| c.lines() > 1).expect("a cell wraps");
        assert!(
            wrapped.pad > px(0.0),
            "a wrapped cell's lines start past the pipe"
        );
        let second = wrapped.position(wrapped.lead + wrapped.line.len(), line_height);
        assert!(second.x > wrapped.pad && second.y > px(0.0));
        assert!(rows[2].height > line_height, "the long row wraps");
        assert_eq!(rows[3].height, line_height, "a short row doesn't");
        assert_eq!(rows[3].top, rows[2].top + rows[2].height);
        for offset in 0..text.len() {
            if !text.is_char_boundary(offset) || text.as_bytes().get(offset) == Some(&b'\n') {
                continue;
            }
            let (p, line_height) = laid.position(offset);
            let back = laid.offset_at(point(p.x + px(0.5), p.y + line_height / 2.0));
            assert_eq!(
                laid.position(back).0,
                p,
                "offset {offset} came back as {back}"
            );
        }
    }

    #[gpui::test]
    fn tab_and_enter_move_through_and_grow_tables(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::install_themes(cx, Vec::new(), None);
            let mut editor = Editor::new("", cx);
            editor.field.set_text("| a | b |\n| - | - |\n| c | d |");
            editor.field.move_cursor(2, false);
            assert!(editor.next_cell(true));
            assert_eq!(editor.field.cursor, 6, "to b");
            assert!(editor.next_cell(true));
            assert_eq!(
                &editor.field.text[editor.field.cursor..][..1],
                "c",
                "past the delimiter row"
            );
            assert!(editor.next_cell(false));
            assert_eq!(editor.field.cursor, 6, "back to b");
            let end = editor.field.text.len();
            editor.field.move_cursor(end, false);
            assert!(
                !editor.next_cell(true),
                "past the last cell, Tab is the host's"
            );
            assert!(editor.add_table_row());
            assert_eq!(
                editor.field.text,
                "| a | b |\n| - | - |\n| c | d |\n|  |  |"
            );
            assert_eq!(editor.field.cursor, end + 3, "in the new row's first cell");
            assert!(
                editor.add_table_row(),
                "Enter in an empty last row ends the table"
            );
            assert_eq!(editor.field.text, "| a | b |\n| - | - |\n| c | d |\n");
            editor.field.move_cursor(2, false);
            assert!(!editor.add_table_row(), "only the last row grows the table");
        });
    }

    #[cfg(feature = "mermaid")]
    #[test]
    fn diagrams_stand_in_for_their_source_until_the_caret_enters() {
        let text = "before\n\n```mermaid\nflowchart LR\nA[Start] --> B[Done]\n```\n\nafter";
        let fence = text.find("```").unwrap();
        let diagrams = RefCell::default();

        let closed = lay_out(text, None, Some(&diagrams));
        assert_eq!(closed.blocks.len(), 1);
        let block = &closed.blocks[0];
        assert!(
            !block.open && block.view.diagram.is_some(),
            "{:?}",
            block.view.error
        );
        let hidden: Vec<usize> = closed
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.height == px(0.0))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(hidden, [2, 3, 4, 5], "the fence's lines take no room");
        assert_eq!(closed.rows[2].top, block.top);
        assert_eq!(
            closed.rows[6].top,
            block.top + block.height,
            "the next line follows the diagram"
        );
        assert_eq!(
            closed.offset_at(point(px(40.0), block.top + px(5.0))),
            fence,
            "a click opens the source"
        );

        let open = lay_out(text, Some(fence + 4), Some(&diagrams));
        let block = &open.blocks[0];
        assert!(block.open);
        assert!(
            open.rows.iter().all(|r| r.height > px(0.0)),
            "the source shows"
        );
        assert_eq!(
            block.top,
            open.rows[5].top + open.rows[5].height,
            "the diagram sits under its closing fence"
        );

        // A broken diagram keeps the last good drawing, dimmed, with the error, once its source
        // has rested.
        let broken = text.replace("-->", "--> -->");
        let laid = lay_out(&broken, None, Some(&diagrams));
        assert!(
            laid.animating && laid.blocks[0].view.stale,
            "waits for the source to rest"
        );
        std::thread::sleep(DIAGRAM_REST);
        let laid = lay_out(&broken, None, Some(&diagrams));
        let view = &laid.blocks[0].view;
        assert!(
            view.diagram.is_some() && view.error.is_some() && view.stale,
            "{:?}",
            view.error
        );
        assert!(!laid.animating);
    }

    #[test]
    fn remote_edits_move_the_selection() {
        let edit = crate::text_field::Edit {
            range: 2..4,
            text: "xyz".into(),
        };
        assert_eq!(edit.shift(1), 1);
        assert_eq!(
            edit.shift(3),
            5,
            "inside the replaced range moves to its end"
        );
        assert_eq!(edit.shift(6), 7);
    }
}
