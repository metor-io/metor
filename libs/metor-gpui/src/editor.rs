//! A Markdown editor that shows its source styled in place: markers stay, dimmed, and the
//! content between them takes its formatting, as in Linear or Obsidian's live preview.
//!
//! [`Editor`] is a multiline [`TextField`] drawn through [`Highlight`]: each source line is laid
//! out at its own size, list and quote markers hang in a gutter, and code, quotes and rules get
//! their decorations. Idle, it draws the same layout without a caret, so starting or ending an
//! edit moves nothing. It keeps no undo history: a collaborative host keeps that with its
//! document, and takes the editor's changes with [`TextField::take_edits`].

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use gpui::{
    App, AvailableSpace, Bounds, Corners, CursorStyle, DispatchPhase, Element, ElementId,
    FocusHandle, Font, FontStyle, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, Pixels,
    Point, ShapedLine, SharedString, Size, StrikethroughStyle, Style, TextRun, WeakEntity, Window,
    WrappedLine, fill, point, px, relative, size,
};

use crate::markdown::Highlight;
use crate::markdown::highlight::{LineKind, Style as RunStyle};
use crate::row::PILL_RADIUS;
use crate::text_field::{Interactive, caret_visible, cursor_width, listen_for_mouse};
use crate::{BUNDLED_FAMILY, CONTROL_RADIUS, TextField, TextFieldHost, theme};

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
/// How far each quote level indents, with its bar at the left of the step.
const QUOTE_STEP: f32 = 10.0;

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
}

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
        }
    }

    /// Lays lines out at `scale`'s sizes.
    pub fn with_scale(mut self, scale: Scale) -> Self {
        self.scale = scale;
        self
    }

    /// The highlight of the current text, computed once per change.
    pub fn highlight(&self) -> Rc<Highlight> {
        let mut cache = self.cache.borrow_mut();
        if let Some((text, highlight)) = cache.as_ref()
            && *text == self.field.text
        {
            return highlight.clone();
        }
        let highlight = Rc::new(Highlight::new(&self.field.text));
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
        let used = match (primary, ks.key.as_str()) {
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
            (false, "enter") if !mods.shift && !mods.alt && !mods.control => self.continue_block(),
            (false, "tab") if !mods.alt && !mods.control => self.indent(!mods.shift),
            (false, "up") if vertical => self.move_vertically(false, mods.shift),
            (false, "down") if vertical => self.move_vertically(true, mods.shift),
            _ => false,
        };
        used || self.field.handle_key_down(event, cx)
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
        let offset = match (y < px(0.0), y >= laid.height) {
            (true, _) => 0,
            (_, true) => self.field.text.len(),
            _ => laid.offset_at(point(x, y)),
        };
        self.field.move_cursor(offset, extend);
        true
    }

    fn inputs(&self) -> Rc<Inputs> {
        Rc::new(Inputs {
            text: self.field.text.clone(),
            placeholder: self.field.placeholder.clone(),
            highlight: self.highlight(),
            scale: self.scale,
            remote: self.remote.clone(),
        })
    }

    /// The editor laid out and drawn without a caret or input: what a description shows when
    /// nobody is editing it.
    pub fn static_element(&self) -> impl IntoElement {
        EditorElement {
            inputs: self.inputs(),
            font: None,
            laid: self.laid.clone(),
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
            inputs: self.inputs(),
            font: None,
            laid: self.laid.clone(),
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
            inputs: self.inputs(),
            font: None,
            laid: self.laid.clone(),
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
}

/// The theme's colors for the parts of a document.
struct Colors {
    text: Hsla,
    marker: Hsla,
    quote: Hsla,
    link: Hsla,
    code: Hsla,
    rule: Hsla,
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
        }
    }
}

/// One source line laid out. Positions are relative to the editor's top left.
struct Row {
    /// The line's bytes, without its line ending.
    range: Range<usize>,
    /// Where the gutter ends and the wrapped content starts.
    split: usize,
    kind: LineKind,
    quote: u8,
    top: Pixels,
    line_height: Pixels,
    height: Pixels,
    /// Where the gutter starts: past quote bars and inside a code background.
    inset: Pixels,
    gutter: ShapedLine,
    body: WrappedLine,
    /// Where the content starts.
    body_x: Pixels,
}

impl Row {
    /// Where `offset` sits in this row, relative to the row's top left of the editor.
    fn position(&self, offset: usize) -> Point<Pixels> {
        let offset = offset.clamp(self.range.start, self.range.end);
        if offset < self.split {
            return point(
                self.inset + self.gutter.x_for_index(offset - self.range.start),
                px(0.0),
            );
        }
        let index = offset - self.split;
        let at = self
            .body
            .position_for_index(index, self.line_height)
            .unwrap_or_else(|| point(self.body.width(), self.height - self.line_height));
        point(self.body_x + at.x, at.y)
    }

    /// The offset closest to `local`, relative to the row's top left.
    fn offset_at(&self, local: Point<Pixels>) -> usize {
        if local.x < self.body_x && local.y < self.line_height && self.split > self.range.start {
            let index = self.gutter.closest_index_for_x(local.x - self.inset);
            return self.range.start + index.min(self.split - self.range.start);
        }
        let local = point((local.x - self.body_x).max(px(0.0)), local.y.max(px(0.0)));
        let index = self
            .body
            .closest_index_for_position(local, self.line_height)
            .unwrap_or_else(|end| end);
        (self.split + index).min(self.range.end)
    }
}

/// The editor's text laid out at a width.
struct Layout {
    rows: Vec<Row>,
    width: Pixels,
    height: Pixels,
    /// The placeholder is shown: every offset is 0.
    placeholder: bool,
}

impl Layout {
    /// `base` is the font the element's text style gives, read while that style applies:
    /// layout's measure callback runs outside it, where only gpui's default font is set.
    fn new(inputs: &Inputs, base: &Font, width: Pixels, window: &mut Window, cx: &App) -> Self {
        let colors = Colors::new(cx);
        let base = base.clone();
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
            let body = shape(window, &inputs.placeholder, size, &[run], width);
            let height = body.size(line_height).height.max(line_height);
            rows.push(Row {
                range: 0..0,
                split: 0,
                kind: LineKind::Text,
                quote: 0,
                top,
                line_height,
                height,
                inset: px(0.0),
                gutter: window
                    .text_system()
                    .shape_line(SharedString::default(), size, &[], None),
                body,
                body_x: px(0.0),
            });
            return Self {
                rows,
                width,
                height,
                placeholder,
            };
        }
        for line in &inputs.highlight.lines {
            let size = inputs.scale.size(line.kind);
            let line_height = Scale::line_height(size);
            let inset = match line.kind {
                LineKind::Code => px(CODE_INSET),
                _ => px(QUOTE_STEP * line.quote as f32),
            };
            let split = line.range.start + line.gutter;
            let runs = |range: Range<usize>| text_runs(inputs, range, line.kind, &base, &colors);
            let gutter = window.text_system().shape_line(
                SharedString::from(inputs.text[line.range.start..split].to_string()),
                size,
                &runs(line.range.start..split),
                None,
            );
            let body_x = inset + gutter.width;
            let body_text = &inputs.text[split..line.range.end];
            let body = shape(
                window,
                body_text,
                size,
                &runs(split..line.range.end),
                (width - body_x).max(px(1.0)),
            );
            let height = body.size(line_height).height.max(line_height);
            rows.push(Row {
                range: line.range.clone(),
                split,
                kind: line.kind,
                quote: line.quote,
                top,
                line_height,
                height,
                inset,
                gutter,
                body,
                body_x,
            });
            top += height;
        }
        Self {
            rows,
            width,
            height: top,
            placeholder,
        }
    }

    /// The row holding `offset`: the last that starts at or before it.
    fn row_of(&self, offset: usize) -> &Row {
        let ix = self.rows.partition_point(|r| r.range.start <= offset);
        &self.rows[ix.saturating_sub(1)]
    }

    /// Where `offset` sits, and its line's height.
    fn position(&self, offset: usize) -> (Point<Pixels>, Pixels) {
        let row = self.row_of(offset);
        if self.placeholder {
            return (point(px(0.0), row.top), row.line_height);
        }
        let at = row.position(offset);
        (point(at.x, row.top + at.y), row.line_height)
    }

    /// The offset closest to `p`, relative to the editor's top left.
    fn offset_at(&self, p: Point<Pixels>) -> usize {
        if self.placeholder {
            return 0;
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
        for row in &self.rows {
            if row.range.end < range.start || row.range.start > range.end {
                continue;
            }
            if row.range.start == range.end && range.end != row.range.end {
                continue;
            }
            let from = row.position(range.start.max(row.range.start));
            let past_end = range.end > row.range.end;
            let to = row.position(range.end.min(row.range.end));
            let mut y = from.y;
            while y <= to.y {
                let left = if y == from.y { from.x } else { row.body_x };
                let right = match (y == to.y, past_end && to_edge) {
                    (true, false) => to.x,
                    (true, true) => to.x + px(4.0),
                    (false, true) => self.width,
                    (false, false) => row.body_x + row.body.width(),
                };
                if right > left {
                    rects.push(Bounds::new(
                        point(left, row.top + y),
                        size(right - left, row.line_height),
                    ));
                }
                y += row.line_height;
            }
        }
        rects
    }
}

/// Shapes one line of text, wrapped at `width`.
fn shape(
    window: &mut Window,
    text: &str,
    size: Pixels,
    runs: &[TextRun],
    width: Pixels,
) -> WrappedLine {
    window
        .text_system()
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
        if matches!(kind, LineKind::Code | LineKind::Table) || style.code {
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
        let font = window.text_style().font();
        self.font = Some(font.clone());
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(width) => width,
                _ => px(10_000.0),
            });
            let laid = Layout::new(&inputs, &font, width, window, cx);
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
        let laid = Rc::new(Layout::new(
            &self.inputs,
            &font,
            bounds.size.width,
            window,
            cx,
        ));
        *self.laid.borrow_mut() = Some(laid.clone());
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
        let at = |p: Point<Pixels>| point(origin.x + p.x, origin.y + p.y);
        let mode = std::mem::replace(&mut self.mode, Mode::Static);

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
            listen_for_links(link_at.clone(), plain, hitbox.clone(), window);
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

        // Code blocks' backgrounds, one per run of code lines, and quote bars.
        let mut ix = 0;
        while ix < laid.rows.len() {
            let row = &laid.rows[ix];
            if row.kind == LineKind::Code {
                let first = row.top;
                while ix + 1 < laid.rows.len() && laid.rows[ix + 1].kind == LineKind::Code {
                    ix += 1;
                }
                let last = &laid.rows[ix];
                window.paint_quad(
                    fill(
                        Bounds::new(
                            at(point(px(0.0), first)),
                            size(laid.width, last.top + last.height - first),
                        ),
                        colors.code,
                    )
                    .corner_radii(Corners::all(px(CONTROL_RADIUS))),
                );
            }
            ix += 1;
        }
        for row in &laid.rows {
            for level in 0..row.quote {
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

        // Inline code backgrounds.
        for run in self.inputs.highlight.runs.iter().filter(|r| r.style.code) {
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

        for row in &laid.rows {
            let top = at(point(row.inset, row.top));
            let _ = row.gutter.paint(
                top,
                row.line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            let body = at(point(row.body_x, row.top));
            let _ = row.body.paint(
                body,
                row.line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            if row.kind == LineKind::Rule {
                let from = row.body_x + row.body.width() + px(8.0);
                if from < laid.width {
                    window.paint_quad(fill(
                        Bounds::new(
                            at(point(from, row.top + row.line_height / 2.0)),
                            size(laid.width - from, px(1.0)),
                        ),
                        colors.rule,
                    ));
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
            cx.open_url(&url);
            cx.stop_propagation();
        }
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
