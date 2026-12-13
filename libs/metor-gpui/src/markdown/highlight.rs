//! Markdown source highlighting: the source stays as typed, with its markers dimmed and its
//! content styled, as [`Editor`](crate::editor::Editor) draws it.
//!
//! Each change re-parses the whole text with pulldown-cmark. A description is small enough that
//! incremental parsing would buy nothing.

use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// How a source line is laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineKind {
    #[default]
    Text,
    /// A heading of level 1 to 6, setext underlines included.
    Heading(u8),
    /// A line of a fenced or indented code block, fences included.
    Code,
    Table,
    /// A thematic break.
    Rule,
}

/// One source line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    /// The line's bytes, without its line ending.
    pub range: Range<usize>,
    pub kind: LineKind,
    /// How many bytes at the start of the line are list or quote markers, drawn in a gutter so
    /// the content's wrapped lines hang beside them.
    pub gutter: usize,
    /// How many block quotes the line is inside.
    pub quote: u8,
}

/// How a run of source text is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    /// Syntax rather than content: drawn dimmed, at full width.
    pub marker: bool,
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    /// Inline code, drawn on a background.
    pub code: bool,
    /// A link, an autolink or a reference such as `#12` or `@login`.
    pub link: bool,
    /// Inside a block quote.
    pub quote: bool,
}

/// A styled run of source text. Runs are sorted and disjoint; text outside them is plain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub range: Range<usize>,
    pub style: Style,
}

/// A link that opens on a primary-modifier click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The link's source, markers included.
    pub range: Range<usize>,
    /// An `http`, `https` or `mailto` URL. Other schemes are styled but never open.
    pub url: String,
}

/// A task list item's checkbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The `[ ]` or `[x]`, brackets included.
    pub range: Range<usize>,
    pub checked: bool,
}

impl Task {
    /// The edit that toggles the box: the byte between the brackets and its replacement.
    pub fn toggle(&self) -> (Range<usize>, &'static str) {
        let inside = self.range.start + 1..self.range.end - 1;
        (inside, if self.checked { " " } else { "x" })
    }
}

/// A Markdown source's lines and styles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Highlight {
    pub lines: Vec<Line>,
    pub runs: Vec<Run>,
    pub links: Vec<Link>,
    pub tasks: Vec<Task>,
}

const MARKER: u8 = 1;
const STRONG: u8 = 1 << 1;
const EMPHASIS: u8 = 1 << 2;
const STRIKE: u8 = 1 << 3;
const CODE: u8 = 1 << 4;
const LINK: u8 = 1 << 5;
const QUOTE: u8 = 1 << 6;

impl Style {
    fn from_bits(bits: u8) -> Self {
        Self {
            marker: bits & MARKER != 0,
            strong: bits & STRONG != 0,
            emphasis: bits & EMPHASIS != 0,
            strike: bits & STRIKE != 0,
            code: bits & CODE != 0,
            link: bits & LINK != 0,
            quote: bits & QUOTE != 0,
        }
    }
}

/// An open container while parsing: what it is, where its source starts, and where its first
/// child starts, which is where a list item's content begins.
struct Open {
    tag: Tag<'static>,
    start: usize,
    first_child: Option<usize>,
}

/// A list item, applied once parsing ends so inner items override outer ones.
struct Item {
    depth: usize,
    range: Range<usize>,
    content: usize,
}

impl Highlight {
    /// Highlights `text`, parsed as GitHub parses it: tables, strikethrough and task lists.
    pub fn new(text: &str) -> Self {
        let mut lines = Self::split_lines(text);
        // Every byte is a marker until an event shows it is content.
        let mut bits = vec![MARKER; text.len()];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' || b == b'\r' {
                bits[i] = 0;
            }
        }
        let mut links = Vec::new();
        let mut tasks = Vec::new();
        let mut items = Vec::new();
        let mut stack: Vec<Open> = Vec::new();
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
            if let Some(open) = stack.last_mut()
                && open.first_child.is_none()
            {
                open.first_child = Some(range.start);
            }
            match event {
                Event::Start(tag) => stack.push(Open {
                    tag: tag.into_static(),
                    start: range.start,
                    first_child: None,
                }),
                Event::End(end) => {
                    let Some(open) = stack.pop() else { continue };
                    let span = open.start..range.end.max(open.start);
                    let depth = stack.len();
                    Self::close(
                        text, &open, end, span, depth, &mut bits, &mut lines, &mut links,
                        &mut items,
                    );
                }
                Event::Text(_) => {
                    clear(&mut bits, range.clone(), MARKER);
                    let inside_link = stack
                        .iter()
                        .any(|o| matches!(o.tag, Tag::Link { .. } | Tag::Image { .. }));
                    let inside_code = stack.iter().any(|o| matches!(o.tag, Tag::CodeBlock(_)));
                    if !inside_link && !inside_code {
                        Self::references(text, range, &mut bits, &mut links);
                    }
                }
                Event::Code(_) => {
                    let ticks = text[range.clone()]
                        .bytes()
                        .take_while(|b| *b == b'`')
                        .count();
                    let inner = range.start + ticks
                        ..range.end.saturating_sub(ticks).max(range.start + ticks);
                    clear(&mut bits, inner.clone(), MARKER);
                    set(&mut bits, inner, CODE);
                }
                Event::TaskListMarker(checked) => {
                    if let Some(open) = text[range.clone()].find('[') {
                        let start = range.start + open;
                        tasks.push(Task {
                            range: start..(start + 3).min(text.len()),
                            checked,
                        });
                    }
                }
                Event::Rule => {
                    for line in Self::lines_over(&lines, range) {
                        lines[line].kind = LineKind::Rule;
                    }
                }
                _ => {}
            }
        }
        items.sort_by_key(|item| item.depth);
        for item in &items {
            let home = Self::lines_over(&lines, item.content..item.content).start;
            let column = item
                .content
                .saturating_sub(lines.get(home).map_or(0, |l| l.range.start));
            for ix in Self::lines_over(&lines, item.range.clone()) {
                let line = &lines[ix];
                let gutter =
                    match line.range.contains(&item.content) || line.range.end == item.content {
                        true => column,
                        false => text[line.range.clone()]
                            .bytes()
                            .take(column)
                            .take_while(|b| *b == b' ' || *b == b'>')
                            .count(),
                    };
                lines[ix].gutter = lines[ix].gutter.max(gutter.min(line.range.len()));
            }
        }
        for line in lines.iter_mut().filter(|l| l.quote > 0 && l.gutter == 0) {
            line.gutter = text[line.range.clone()]
                .bytes()
                .take_while(|b| *b == b'>' || *b == b' ')
                .count();
        }
        links.sort_by_key(|l: &Link| l.range.start);
        Self {
            lines,
            runs: runs(&bits),
            links,
            tasks,
        }
    }

    /// The lines of `text`, each without its `\n` or `\r\n`.
    fn split_lines(text: &str) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut start = 0;
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                let end = if i > start && text.as_bytes()[i - 1] == b'\r' {
                    i - 1
                } else {
                    i
                };
                lines.push(Line {
                    range: start..end,
                    ..Line::default()
                });
                start = i + 1;
            }
        }
        lines.push(Line {
            range: start..text.len(),
            ..Line::default()
        });
        lines
    }

    /// The indices of the lines `range` touches.
    fn lines_over(lines: &[Line], range: Range<usize>) -> Range<usize> {
        let first = lines.partition_point(|l| l.range.end < range.start);
        let last = lines.partition_point(|l| l.range.start < range.end.max(range.start + 1));
        first..last.max(first)
    }

    #[allow(clippy::too_many_arguments)]
    fn close(
        text: &str,
        open: &Open,
        end: TagEnd,
        span: Range<usize>,
        depth: usize,
        bits: &mut [u8],
        lines: &mut [Line],
        links: &mut Vec<Link>,
        items: &mut Vec<Item>,
    ) {
        match (&open.tag, end) {
            (Tag::Strong, _) => set(bits, span, STRONG),
            (Tag::Emphasis, _) => set(bits, span, EMPHASIS),
            (Tag::Strikethrough, _) => set(bits, span, STRIKE),
            (Tag::Link { dest_url, .. }, _) => {
                set(bits, span.clone(), LINK);
                if safe_link(dest_url) {
                    links.push(Link {
                        range: span,
                        url: dest_url.to_string(),
                    });
                }
            }
            // An image shows its source, dimmed whole: nothing is fetched.
            (Tag::Image { .. }, _) => set(bits, span, MARKER),
            (Tag::Heading { level, .. }, _) => {
                let level = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                for ix in Self::lines_over(lines, trim_end(text, span)) {
                    lines[ix].kind = LineKind::Heading(level);
                }
            }
            (Tag::CodeBlock(_), _) => {
                for ix in Self::lines_over(lines, trim_end(text, span)) {
                    lines[ix].kind = LineKind::Code;
                }
            }
            (Tag::Table(_), _) => {
                for ix in Self::lines_over(lines, trim_end(text, span)) {
                    lines[ix].kind = LineKind::Table;
                }
            }
            (Tag::BlockQuote(_), _) => {
                let span = trim_end(text, span);
                set(bits, span.clone(), QUOTE);
                for ix in Self::lines_over(lines, span) {
                    lines[ix].quote += 1;
                }
            }
            (Tag::Item, _) => items.push(Item {
                depth,
                range: trim_end(text, span),
                content: open.first_child.unwrap_or(open.start),
            }),
            _ => {}
        }
    }

    /// Styles bare `http(s)://` URLs, `#12`, `owner/repo#12` and `@login` in a text event as
    /// links. URLs open; references are only colored, since they would need the host to resolve.
    fn references(text: &str, range: Range<usize>, bits: &mut [u8], links: &mut Vec<Link>) {
        let source = &text[range.clone()];
        let at = |i: usize| range.start + i;
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '/';
        let mut skip = 0;
        for (i, c) in source.char_indices() {
            if i < skip {
                continue;
            }
            let before = source[..i].chars().next_back();
            if before.is_some_and(|b| b.is_alphanumeric() || b == '_') {
                continue;
            }
            let rest = &source[i..];
            if rest.starts_with("https://") || rest.starts_with("http://") {
                let len = rest
                    .find(|c: char| c.is_whitespace() || c == '<' || c == '>')
                    .unwrap_or(rest.len());
                let len = rest[..len]
                    .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', '"'])
                    .len();
                set(bits, at(i)..at(i + len), LINK);
                links.push(Link {
                    range: at(i)..at(i + len),
                    url: rest[..len].to_string(),
                });
                skip = i + len;
                continue;
            }
            let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            match c {
                '#' => {
                    let n = digits(&rest[1..]);
                    if n > 0 {
                        set(bits, at(i)..at(i + 1 + n), LINK);
                        skip = i + 1 + n;
                    }
                }
                '@' => {
                    let n = rest[1..]
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
                        .count();
                    if n > 0 {
                        set(bits, at(i)..at(i + 1 + n), LINK);
                        skip = i + 1 + n;
                    }
                }
                c if word(c) => {
                    // `owner/repo#12`.
                    let name = rest.find(|c: char| !word(c)).unwrap_or(rest.len());
                    let slug = &rest[..name];
                    if slug.matches('/').count() == 1
                        && !slug.starts_with('/')
                        && !slug.ends_with('/')
                        && rest[name..].starts_with('#')
                    {
                        let n = digits(&rest[name + 1..]);
                        if n > 0 {
                            set(bits, at(i)..at(i + name + 1 + n), LINK);
                            skip = i + name + 1 + n;
                            continue;
                        }
                    }
                    skip = i + name;
                }
                _ => {}
            }
        }
    }

    /// The line holding byte `offset`.
    pub fn line_at(&self, offset: usize) -> Option<&Line> {
        let ix = self.lines.partition_point(|l| l.range.end < offset);
        self.lines.get(ix)
    }

    /// The link whose source holds `offset`.
    pub fn link_at(&self, offset: usize) -> Option<&Link> {
        self.links
            .iter()
            .find(|l| l.range.start <= offset && offset < l.range.end)
    }

    /// The task checkbox whose brackets hold `offset`, the closing bracket's far side included,
    /// so a click on either half of the box finds it.
    pub fn task_at(&self, offset: usize) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|t| t.range.start <= offset && offset <= t.range.end)
    }
}

/// Whether a link may open: web and mail links only, so no `javascript:` or `data:` URL runs.
fn safe_link(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
}

/// `range` without the line endings at its end, which a block's source includes.
fn trim_end(text: &str, range: Range<usize>) -> Range<usize> {
    let end = range.start + text[range.clone()].trim_end_matches(['\n', '\r']).len();
    range.start..end
}

fn set(bits: &mut [u8], range: Range<usize>, bit: u8) {
    let end = range.end.min(bits.len());
    for b in &mut bits[range.start.min(end)..end] {
        *b |= bit;
    }
}

fn clear(bits: &mut [u8], range: Range<usize>, bit: u8) {
    let end = range.end.min(bits.len());
    for b in &mut bits[range.start.min(end)..end] {
        *b &= !bit;
    }
}

/// The per-byte styles as runs, leaving out plain text.
fn runs(bits: &[u8]) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut start = 0;
    while start < bits.len() {
        let value = bits[start];
        let end = start + bits[start..].iter().take_while(|b| **b == value).count();
        if value != 0 {
            runs.push(Run {
                range: start..end,
                style: Style::from_bits(value),
            });
        }
        start = end;
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The source under each run with the given style, for readable assertions.
    fn under(text: &str, h: &Highlight, pick: impl Fn(&Style) -> bool) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut last_end = usize::MAX;
        for run in h.runs.iter().filter(|r| pick(&r.style)) {
            match out.last_mut() {
                Some(s) if run.range.start == last_end => s.push_str(&text[run.range.clone()]),
                _ => out.push(text[run.range.clone()].to_string()),
            }
            last_end = run.range.end;
        }
        out
    }

    #[test]
    fn markers_are_dimmed_and_content_is_styled() {
        let text = "## Title\n\nSome **bold** and _it_ and ~~gone~~ and `code`.";
        let h = Highlight::new(text);
        assert_eq!(h.lines[0].kind, LineKind::Heading(2));
        assert_eq!(h.lines[1].kind, LineKind::Text);
        assert_eq!(
            under(text, &h, |s| s.marker),
            ["## ", "**", "**", "_", "_", "~~", "~~", "`", "`"]
        );
        assert_eq!(under(text, &h, |s| s.strong && !s.marker), ["bold"]);
        assert_eq!(under(text, &h, |s| s.emphasis && !s.marker), ["it"]);
        assert_eq!(under(text, &h, |s| s.strike && !s.marker), ["gone"]);
        assert_eq!(under(text, &h, |s| s.code), ["code"]);
    }

    #[test]
    fn lists_hang_their_markers_and_tasks_toggle() {
        let text = "- one\n  two\n- [ ] task\n\n10. ten";
        let h = Highlight::new(text);
        let gutters: Vec<usize> = h.lines.iter().map(|l| l.gutter).collect();
        assert_eq!(gutters, [2, 2, 2, 0, 4]);
        assert_eq!(h.tasks.len(), 1);
        assert_eq!(&text[h.tasks[0].range.clone()], "[ ]");
        assert_eq!(
            h.task_at(h.tasks[0].range.start + 1).map(|t| t.checked),
            Some(false)
        );
        let (range, with) = h.tasks[0].toggle();
        assert_eq!((&text[range], with), (" ", "x"));
    }

    #[test]
    fn links_open_only_when_safe() {
        let text =
            "[a](https://x.io) [b](javascript:alert(1)) see https://y.io/z. #12 @ana o/r#3 a#1";
        let h = Highlight::new(text);
        let urls: Vec<&str> = h.links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(urls, ["https://x.io", "https://y.io/z"]);
        let linked = under(text, &h, |s| s.link && !s.marker);
        assert!(linked.contains(&"#12".to_string()), "{linked:?}");
        assert!(linked.contains(&"@ana".to_string()));
        assert!(linked.contains(&"o/r#3".to_string()));
        assert!(
            !linked.iter().any(|l| l.contains("a#1")),
            "a reference starts a word"
        );
    }

    #[test]
    fn blocks_take_their_lines() {
        let text = "> quoted\n> more\n\n```rust\nlet x;\n```\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n---\r\nend";
        let h = Highlight::new(text);
        let kinds: Vec<LineKind> = h.lines.iter().map(|l| l.kind).collect();
        use LineKind::*;
        assert_eq!(
            kinds,
            [
                Text, Text, Text, Code, Code, Code, Text, Table, Table, Table, Text, Rule, Text
            ]
        );
        assert_eq!((h.lines[0].quote, h.lines[0].gutter), (1, 2));
        assert_eq!((h.lines[1].quote, h.lines[1].gutter), (1, 2));
        assert_eq!(
            &text[h.lines[11].range.clone()],
            "---",
            "a line ending's \\r is left out"
        );
        assert_eq!(
            under(text, &h, |s| s.marker && !s.quote)
                .first()
                .map(String::as_str),
            Some("```rust")
        );
    }

    #[test]
    fn images_and_html_stay_dimmed() {
        let text = "![alt](u.png) <b>x</b>";
        let h = Highlight::new(text);
        assert_eq!(
            under(text, &h, |s| s.marker),
            ["![alt](u.png)", "<b>", "</b>"]
        );
    }
}
