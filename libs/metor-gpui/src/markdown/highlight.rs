//! Markdown source highlighting: the source stays as typed, with its markers dimmed and its
//! content styled, as [`Editor`](crate::editor::Editor) draws it.
//!
//! [`Highlight::new`] parses a whole text with pulldown-cmark. [`Highlight::edited`] parses again
//! only the blocks a change touches, which keeps typing in a long document cheap.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::Token;

/// How a source line is laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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
    /// A token of highlighted code, in a fenced block whose language has a grammar.
    pub token: Option<Token>,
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

/// A fenced code block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fence {
    /// The block's lines, fences included, without the last line ending.
    pub range: Range<usize>,
    /// The info string's first word, lowercased, such as `rust` or `mermaid`; empty when the
    /// fence names none.
    pub language: String,
    /// The code between the fences.
    pub code: Range<usize>,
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
    /// Fenced code blocks whose code is one contiguous run of source: not inside a list item
    /// or quote, whose markers interleave with it.
    pub fences: Vec<Fence>,
    /// Whether every block's styles depend only on its own lines, so [`Highlight::edited`]
    /// may parse a change's blocks alone: false when the text holds an HTML block or a link
    /// reference definition.
    local: bool,
}

const MARKER: u8 = 1;
const STRONG: u8 = 1 << 1;
const EMPHASIS: u8 = 1 << 2;
const STRIKE: u8 = 1 << 3;
const CODE: u8 = 1 << 4;
const LINK: u8 = 1 << 5;
const QUOTE: u8 = 1 << 6;

impl Style {
    fn from_bits(bits: u8, token: Option<Token>) -> Self {
        Self {
            token,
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
/// A code block being parsed.
struct Code {
    start: usize,
    language: Option<String>,
    /// Where its code starts and ends, while its text events follow on from each other.
    text: Option<Range<usize>>,
    contiguous: bool,
}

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
        let mut fences = Vec::new();
        let mut tokens: Vec<Option<Token>> = Vec::new();
        let mut code: Option<Code> = None;
        let mut items = Vec::new();
        let mut stack: Vec<Open> = Vec::new();
        let mut html = false;
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
            if let Some(open) = stack.last_mut()
                && open.first_child.is_none()
            {
                open.first_child = Some(range.start);
            }
            match event {
                Event::Start(tag) => {
                    html |= matches!(tag, Tag::HtmlBlock);
                    if let Tag::CodeBlock(kind) = &tag {
                        code = Some(Code {
                            start: range.start,
                            language: match kind {
                                CodeBlockKind::Fenced(info) => Some(
                                    info.split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                                        .next()
                                        .unwrap_or_default()
                                        .to_ascii_lowercase(),
                                ),
                                CodeBlockKind::Indented => None,
                            },
                            text: None,
                            contiguous: true,
                        });
                    }
                    stack.push(Open {
                        tag: tag.into_static(),
                        start: range.start,
                        first_child: None,
                    })
                }
                Event::End(end) => {
                    if matches!(end, TagEnd::CodeBlock)
                        && let Some(Code {
                            start,
                            language: Some(language),
                            text: block,
                            contiguous: true,
                        }) = code.take()
                    {
                        let block = block.unwrap_or(range.end..range.end);
                        Self::fence(
                            text,
                            start..range.end,
                            language,
                            block,
                            &mut fences,
                            &mut tokens,
                        );
                    }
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
                    if let Some(code) = &mut code {
                        match &mut code.text {
                            None => code.text = Some(range.clone()),
                            Some(block) if block.end == range.start => block.end = range.end,
                            Some(_) => code.contiguous = false,
                        }
                    }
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
        let definitions = lines.iter().any(|l| {
            let line = text[l.range.clone()].trim_start();
            line.starts_with('[') && line.contains("]:")
        });
        Self {
            lines,
            runs: runs(&bits, &tokens),
            links,
            tasks,
            fences,
            local: !html && !definitions,
        }
    }

    /// Highlights `text` as one block of `language` code with no fences, for an editor that
    /// holds code rather than a document.
    pub fn code(language: &str, text: &str) -> Self {
        let mut lines = Self::split_lines(text);
        for line in &mut lines {
            line.kind = LineKind::Code;
        }
        let runs = Token::spans(language, text)
            .iter()
            .map(|(range, token)| Run {
                range: range.clone(),
                style: Style {
                    token: Some(*token),
                    ..Style::default()
                },
            })
            .collect();
        Self {
            lines,
            runs,
            ..Self::default()
        }
    }

    /// Records a fenced block and its code's tokens, growing `tokens` to the text's length
    /// the first time a block has any.
    fn fence(
        text: &str,
        span: Range<usize>,
        language: String,
        code: Range<usize>,
        fences: &mut Vec<Fence>,
        tokens: &mut Vec<Option<Token>>,
    ) {
        if !language.is_empty() && !code.is_empty() {
            for (range, token) in Token::spans(&language, &text[code.clone()]).iter() {
                if tokens.is_empty() {
                    tokens.resize(text.len(), None);
                }
                for t in &mut tokens[code.start + range.start..code.start + range.end] {
                    *t = Some(*token);
                }
            }
        }
        fences.push(Fence {
            range: trim_end(text, span),
            language,
            code,
        });
    }

    /// The highlight of `new`, where `self` is the highlight of `old`. Only the blocks the
    /// change touches are parsed again: from the blank line before it to the blank line after
    /// it, each where the next line starts a block afresh.
    ///
    /// A change that could reach past its blocks is parsed whole: one to a line with a fence,
    /// HTML or a link reference definition, or any change to a document holding an HTML block
    /// or a definition, since those can span blank lines or apply anywhere.
    pub fn edited(&self, old: &str, new: &str) -> Self {
        if !self.local || self.lines.is_empty() {
            return Self::new(new);
        }
        let (old_b, new_b) = (old.as_bytes(), new.as_bytes());
        let mut prefix = old_b.iter().zip(new_b).take_while(|(a, b)| a == b).count();
        while !new.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let most = old.len().min(new.len()) - prefix;
        let mut suffix = old_b
            .iter()
            .rev()
            .zip(new_b.iter().rev())
            .take(most)
            .take_while(|(a, b)| a == b)
            .count();
        while !new.is_char_boundary(new.len() - suffix) || !old.is_char_boundary(old.len() - suffix)
        {
            suffix -= 1;
        }
        let old_end = old.len() - suffix;
        let new_end = new.len() - suffix;
        let whole_lines = |text: &str, range: Range<usize>| {
            let start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
            let end = text[range.end..]
                .find('\n')
                .map_or(text.len(), |i| range.end + i);
            start..end
        };
        let reaches = |text: &str| {
            text.contains("```")
                || text.contains("~~~")
                || text.contains('<')
                || text.contains("]:")
        };
        if reaches(&old[whole_lines(old, prefix..old_end)])
            || reaches(&new[whole_lines(new, prefix..new_end)])
        {
            return Self::new(new);
        }

        let lines = &self.lines;
        let blank = |ix: usize| old[lines[ix].range.clone()].trim().is_empty();
        let code = |ix: usize| lines[ix].kind == LineKind::Code;
        // A line that starts a block afresh after a blank line: not indented, which would
        // continue a list item or start indented code, and not a list marker, since a list
        // continues across blank lines to its next item.
        let starts_block = |text: &str, at: usize| {
            text[at..].chars().next().is_some_and(|c| {
                !c.is_whitespace() && !matches!(c, '-' | '*' | '+') && !c.is_ascii_digit()
            })
        };
        // The first line: one after a blank line that isn't code, starting a block.
        let mut first = lines.partition_point(|l| l.range.end < prefix);
        while first > 0
            && !(blank(first - 1)
                && !code(first - 1)
                && !code(first)
                && starts_block(new, lines[first].range.start))
        {
            first -= 1;
        }
        // The last line: a blank one past the change, before a line that starts a block.
        let mut last = lines.partition_point(|l| l.range.end < old_end) + 1;
        while last < lines.len()
            && !(blank(last)
                && !code(last)
                && last + 1 < lines.len()
                && !code(last + 1)
                && starts_block(old, lines[last + 1].range.start))
        {
            last += 1;
        }
        let a = lines[first].range.start;
        let (old_z, rest) = match lines.get(last) {
            Some(line) => (line.range.end, last + 1),
            None => (old.len(), lines.len()),
        };
        let new_z = old_z + new.len() - old.len();
        if self.runs.iter().any(|r| {
            (r.range.start < a && r.range.end > a) || (r.range.start < old_z && r.range.end > old_z)
        }) {
            return Self::new(new);
        }
        let span = Self::new(&new[a..new_z]);
        if !span.local {
            return Self::new(new);
        }

        let moved = |range: &Range<usize>, by: usize, back: usize| {
            range.start + by - back..range.end + by - back
        };
        let (grow, shrink) = match new.len() >= old.len() {
            true => (new.len() - old.len(), 0),
            false => (0, old.len() - new.len()),
        };
        let mut out = Self {
            lines: Vec::with_capacity(lines.len() + span.lines.len()),
            runs: Vec::with_capacity(self.runs.len() + span.runs.len()),
            links: Vec::new(),
            tasks: Vec::new(),
            fences: Vec::new(),
            local: true,
        };
        out.lines.extend_from_slice(&lines[..first]);
        out.lines.extend(span.lines.into_iter().map(|l| Line {
            range: moved(&l.range, a, 0),
            ..l
        }));
        out.lines.extend(lines[rest..].iter().map(|l| Line {
            range: moved(&l.range, grow, shrink),
            ..l.clone()
        }));

        let before = self.runs.partition_point(|r| r.range.end <= a);
        let after = self.runs.partition_point(|r| r.range.start < old_z);
        let runs = self.runs[..before]
            .iter()
            .cloned()
            .chain(span.runs.into_iter().map(|r| Run {
                range: moved(&r.range, a, 0),
                ..r
            }))
            .chain(self.runs[after..].iter().map(|r| Run {
                range: moved(&r.range, grow, shrink),
                ..r.clone()
            }));
        for run in runs {
            match out.runs.last_mut() {
                Some(prev) if prev.range.end == run.range.start && prev.style == run.style => {
                    prev.range.end = run.range.end;
                }
                _ => out.runs.push(run),
            }
        }

        let before = self.links.partition_point(|l| l.range.start < a);
        let after = self.links.partition_point(|l| l.range.start < old_z);
        out.links.extend_from_slice(&self.links[..before]);
        out.links.extend(span.links.into_iter().map(|l| Link {
            range: moved(&l.range, a, 0),
            ..l
        }));
        out.links.extend(self.links[after..].iter().map(|l| Link {
            range: moved(&l.range, grow, shrink),
            ..l.clone()
        }));

        let before = self.tasks.partition_point(|t| t.range.start < a);
        let after = self.tasks.partition_point(|t| t.range.start < old_z);
        out.tasks.extend_from_slice(&self.tasks[..before]);
        out.tasks.extend(span.tasks.into_iter().map(|t| Task {
            range: moved(&t.range, a, 0),
            ..t
        }));
        out.tasks.extend(self.tasks[after..].iter().map(|t| Task {
            range: moved(&t.range, grow, shrink),
            ..t.clone()
        }));

        let before = self.fences.partition_point(|f| f.range.start < a);
        let after = self.fences.partition_point(|f| f.range.start < old_z);
        out.fences.extend_from_slice(&self.fences[..before]);
        out.fences.extend(span.fences.into_iter().map(|f| Fence {
            range: moved(&f.range, a, 0),
            code: moved(&f.code, a, 0),
            ..f
        }));
        out.fences
            .extend(self.fences[after..].iter().map(|f| Fence {
                range: moved(&f.range, grow, shrink),
                code: moved(&f.code, grow, shrink),
                ..f.clone()
            }));
        out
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

/// The per-byte styles and tokens as runs, leaving out plain text. `tokens` is empty when no
/// code was highlighted.
fn runs(bits: &[u8], tokens: &[Option<Token>]) -> Vec<Run> {
    let token = |i: usize| tokens.get(i).copied().flatten();
    let mut runs = Vec::new();
    let mut start = 0;
    while start < bits.len() {
        let value = (bits[start], token(start));
        let end = start
            + (start..bits.len())
                .take_while(|&i| (bits[i], token(i)) == value)
                .count();
        if value != (0, None) {
            runs.push(Run {
                range: start..end,
                style: Style::from_bits(value.0, value.1),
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

    /// Random edits to real Markdown: the incremental highlight always equals a full parse.
    #[test]
    fn edits_match_a_full_parse() {
        let start = String::from(
            "# Title\n\nA paragraph with **bold**, *em*, `code` and a [link](https://a.b).\n\
             Its second line, #12 and @who.\n\n- one\n- two\n  - nested [ ] not a task\n\n\
             1. first\n2. second\n\n> quoted\n> still\n\n```rust\nfn x() {}\n\nlet y;\n```\n\n\
             | a | b |\n| - | - |\n| 1 | 2 |\n\n- [ ] task\n- [x] done\n\n    indented code\n\n\
             Setext\n---\n\n***\n\nLast ~~line~~.\n",
        )
        .repeat(4);
        let mut text = start.clone();
        let pieces = [
            "a", " ", "\n", "\n\n", "- ", "* ", "1. ", "> ", "#", "## ", "**", "*", "`", "``", "[",
            "](", ")", "~~", "|", "    ", "- [ ] ", "x", "é", "---", "\t",
        ];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut highlight = Highlight::new(&text);
        for step in 0..6000 {
            let boundary = |text: &str, mut at: usize| {
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                at
            };
            let at = boundary(&text, next(text.len() + 1));
            let mut edited = text.clone();
            if next(3) == 0 && at < text.len() {
                let end = boundary(&text, (at + 1 + next(4)).min(text.len()));
                edited.replace_range(at..end.max(at), "");
            } else {
                edited.insert_str(at, pieces[next(pieces.len())]);
            }
            let fast = highlight.edited(&text, &edited);
            let full = Highlight::new(&edited);
            assert_eq!(fast, full, "step {step}: {text:?} -> {edited:?}");
            text = edited;
            highlight = fast;
            // Keep about a document's worth of text.
            if text.len() < start.len() / 2 || text.len() > start.len() * 2 {
                text = start.clone();
                highlight = Highlight::new(&text);
            }
        }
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
    fn fences_record_their_language_and_code() {
        let text = "```Rust ignore\nfn x() {}\n```\n\n```mermaid\nflowchart LR\n```\n\n- ```sh\n  ls\n  pwd\n  ```\n\n    indented\n";
        let h = Highlight::new(text);
        let fences: Vec<(&str, &str, &str)> = h
            .fences
            .iter()
            .map(|f| {
                (
                    f.language.as_str(),
                    &text[f.code.clone()],
                    &text[f.range.clone()],
                )
            })
            .collect();
        assert_eq!(
            fences,
            [
                ("rust", "fn x() {}\n", "```Rust ignore\nfn x() {}\n```"),
                ("mermaid", "flowchart LR\n", "```mermaid\nflowchart LR\n```"),
            ],
            "a fence in a list item interleaves with its indentation, and indented code has no fence"
        );
        let tokens = h.runs.iter().filter(|r| r.style.token.is_some()).count();
        assert_eq!(tokens > 0, cfg!(feature = "syntax"), "{:?}", h.runs);
        if cfg!(feature = "syntax") {
            let keyword = h
                .runs
                .iter()
                .find(|r| r.style.token == Some(Token::Keyword));
            assert_eq!(keyword.map(|r| &text[r.range.clone()]), Some("fn"));
        }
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
