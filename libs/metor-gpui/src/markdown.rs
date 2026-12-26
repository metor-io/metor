//! Markdown: CommonMark, with GitHub's tables, strikethrough and task lists, parsed once with
//! pulldown-cmark and drawn as metor-gpui elements.
//!
//! What a document can do is kept small, since its author may not be the reader:
//!
//! - Raw HTML is shown as text, and an image as its alt text, so nothing is fetched.
//! - Only `http`, `https` and `mailto` links open, in a new tab; others are plain text.
//! - Containers nest at most [`MAX_DEPTH`] deep; deeper ones are flattened into their parent.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Div, ElementId, FontStyle, FontWeight, HighlightStyle, InteractiveText, IntoElement,
    SharedString, StrikethroughStyle, StyledText, UnderlineStyle, div, prelude::*, px,
};
use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};

use crate::{BUNDLED_FAMILY, CONTROL_RADIUS, SelectableText, theme};

pub mod diagram;
/// How deep block quotes and lists nest before deeper ones are flattened.
pub mod highlight;
pub mod syntax;

pub use highlight::Highlight;

pub const MAX_DEPTH: usize = 12;

/// A parsed document, cheap to clone. Parse it once and keep it, rather than on every frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Markdown {
    blocks: Rc<[Block]>,
}

/// One block of a document.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Paragraph(Inline),
    /// A heading of level 1 to 6.
    Heading(u8, Inline),
    /// A fenced or indented code block, without its last newline.
    Code {
        /// The fence's language, lowercased, such as `rust`; empty when it names none.
        language: String,
        code: String,
    },
    Quote(Vec<Block>),
    List {
        /// The first number of an ordered list; `None` for bullets.
        start: Option<u64>,
        items: Vec<Item>,
    },
    Table {
        aligns: Vec<Alignment>,
        head: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
    Rule,
}

/// One list item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// A task list item's checkbox: `Some(true)` when checked.
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

/// A run of text with its styled ranges and links. Ranges are byte ranges of `text`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inline {
    pub text: String,
    pub spans: Vec<(Range<usize>, Span)>,
    /// Links that open: only `http`, `https` and `mailto` URLs.
    pub links: Vec<(Range<usize>, String)>,
}

/// How a range of inline text is styled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Strong,
    Emphasis,
    Strike,
    Code,
    Link,
}

/// Whether a link may open: web and mail links only, so no `javascript:` or `data:` URL runs.
fn safe_link(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// A container being filled while parsing.
enum Frame {
    Blocks(Vec<Block>),
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Item(Item),
}

/// What the inline text being built becomes when it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InlineKind {
    Paragraph,
    Heading(u8),
    Cell,
    /// Text directly in a tight list item, without a paragraph around it.
    Loose,
}

#[derive(Default)]
struct TableBuild {
    aligns: Vec<Alignment>,
    head: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    row: Vec<Inline>,
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    /// Per open quote, list and item: whether it pushed a frame, or was flattened.
    opened: Vec<bool>,
    inline: Option<(InlineKind, Inline)>,
    /// Open inline styles, with where they started; links carry their URL.
    open_spans: Vec<(Span, usize, Option<String>)>,
    /// The code block being read: its language and text.
    code: Option<(String, String)>,
    table: Option<TableBuild>,
}

impl Builder {
    fn depth(&self) -> usize {
        self.opened.iter().filter(|o| **o).count()
    }

    fn push_block(&mut self, block: Block) {
        match self.stack.last_mut() {
            Some(Frame::Blocks(b) | Frame::Quote(b)) => b.push(block),
            Some(Frame::Item(item)) => item.blocks.push(block),
            // A block straight in a list can't happen; keep it in a new item rather than lose it.
            Some(Frame::List { items, .. }) => items.push(Item {
                task: None,
                blocks: vec![block],
            }),
            None => self.stack.push(Frame::Blocks(vec![block])),
        }
    }

    fn inline_mut(&mut self) -> &mut Inline {
        &mut self
            .inline
            .get_or_insert_with(|| (InlineKind::Loose, Inline::default()))
            .1
    }

    /// Ends text left outside a paragraph, as a tight list item's is.
    fn flush_loose(&mut self) {
        if matches!(self.inline, Some((InlineKind::Loose, _))) {
            self.end_inline();
        }
    }

    fn end_inline(&mut self) {
        let Some((kind, mut inline)) = self.inline.take() else {
            return;
        };
        // Styles left open by a broken document end with the text.
        let end = inline.text.len();
        for (span, start, url) in self.open_spans.drain(..).rev() {
            close_span(&mut inline, span, start..end, url);
        }
        match kind {
            InlineKind::Paragraph | InlineKind::Loose => self.push_block(Block::Paragraph(inline)),
            InlineKind::Heading(level) => self.push_block(Block::Heading(level, inline)),
            InlineKind::Cell => {
                if let Some(table) = &mut self.table {
                    table.row.push(inline);
                }
            }
        }
    }

    fn text(&mut self, text: &str) {
        if let Some((_, code)) = &mut self.code {
            code.push_str(text);
            return;
        }
        self.inline_mut().text.push_str(text);
    }

    fn open_container(&mut self, frame: Frame) {
        self.flush_loose();
        let push = self.depth() < MAX_DEPTH;
        self.opened.push(push);
        if push {
            self.stack.push(frame);
        }
    }

    fn close_container(&mut self) {
        self.flush_loose();
        if !self.opened.pop().unwrap_or(false) {
            return;
        }
        let Some(frame) = self.stack.pop() else {
            return;
        };
        match frame {
            Frame::Quote(blocks) => self.push_block(Block::Quote(blocks)),
            Frame::List { start, items } => self.push_block(Block::List { start, items }),
            Frame::Item(item) => match self.stack.last_mut() {
                Some(Frame::List { items, .. }) => items.push(item),
                _ => {
                    for block in item.blocks {
                        self.push_block(block);
                    }
                }
            },
            Frame::Blocks(blocks) => {
                for block in blocks {
                    self.push_block(block);
                }
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => self.text(&t),
            Event::Code(t) => {
                let inline = self.inline_mut();
                // A no-break space each side pads the code's box (D230).
                let start = inline.text.len();
                inline.text.push('\u{a0}');
                inline.text.push_str(&t);
                inline.text.push('\u{a0}');
                let end = inline.text.len();
                inline.spans.push((start..end, Span::Code));
            }
            // Raw HTML is shown as written.
            Event::Html(t) | Event::InlineHtml(t) => self.text(&t),
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.text("\n"),
            Event::Rule => {
                self.flush_loose();
                self.push_block(Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                if let Some(Frame::Item(item)) = self.stack.last_mut() {
                    item.task = Some(checked);
                }
            }
            Event::FootnoteReference(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                self.text(&t)
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                self.flush_loose();
                self.inline = Some((InlineKind::Paragraph, Inline::default()));
            }
            Tag::Heading { level, .. } => {
                self.flush_loose();
                self.inline = Some((InlineKind::Heading(level as u8), Inline::default()));
            }
            Tag::CodeBlock(kind) => {
                self.flush_loose();
                let language = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase(),
                    pulldown_cmark::CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((language, String::new()));
            }
            Tag::HtmlBlock => self.flush_loose(),
            Tag::BlockQuote(_) => self.open_container(Frame::Quote(Vec::new())),
            Tag::List(start) => self.open_container(Frame::List {
                start,
                items: Vec::new(),
            }),
            Tag::Item => self.open_container(Frame::Item(Item::default())),
            Tag::Table(aligns) => {
                self.flush_loose();
                self.table = Some(TableBuild {
                    aligns,
                    ..TableBuild::default()
                });
            }
            Tag::TableHead | Tag::TableRow => {}
            Tag::TableCell => self.inline = Some((InlineKind::Cell, Inline::default())),
            Tag::Emphasis => self.open_span(Span::Emphasis, None),
            Tag::Strong => self.open_span(Span::Strong, None),
            Tag::Strikethrough => self.open_span(Span::Strike, None),
            Tag::Link { dest_url, .. } => self.open_span(Span::Link, Some(dest_url.into_string())),
            // An image shows its alt text, which arrives as text; the image isn't fetched.
            Tag::Image { .. } => {}
            _ => {}
        }
    }

    fn open_span(&mut self, span: Span, url: Option<String>) {
        let start = self.inline_mut().text.len();
        self.open_spans.push((span, start, url));
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.end_inline(),
            TagEnd::CodeBlock => {
                if let Some((language, mut code)) = self.code.take() {
                    if code.ends_with('\n') {
                        code.pop();
                    }
                    self.push_block(Block::Code { language, code });
                }
            }
            TagEnd::HtmlBlock => self.flush_loose(),
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item => self.close_container(),
            TagEnd::TableCell => self.end_inline(),
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.head = std::mem::take(&mut t.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.push_block(Block::Table {
                        aligns: t.aligns,
                        head: t.head,
                        rows: t.rows,
                    });
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                let Some((span, start, url)) = self.open_spans.pop() else {
                    return;
                };
                let inline = self.inline_mut();
                let end = inline.text.len();
                close_span(inline, span, start..end, url);
            }
            _ => {}
        }
    }
}

/// Records a span that ended, and its link when it is one that may open.
fn close_span(inline: &mut Inline, span: Span, range: Range<usize>, url: Option<String>) {
    if range.is_empty() {
        return;
    }
    match (span, url) {
        (Span::Link, Some(url)) if safe_link(&url) => {
            inline.spans.push((range.clone(), Span::Link));
            inline.links.push((range, url));
        }
        (Span::Link, _) => {}
        (span, _) => inline.spans.push((range, span)),
    }
}

impl Markdown {
    /// Parses `source` as CommonMark with tables, strikethrough and task lists.
    pub fn parse(source: &str) -> Self {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut b = Builder {
            stack: vec![Frame::Blocks(Vec::new())],
            ..Builder::default()
        };
        for event in Parser::new_ext(source, options) {
            b.event(event);
        }
        b.end_inline();
        while b.stack.len() > 1 {
            b.opened.push(true);
            b.close_container();
        }
        let blocks = match b.stack.pop() {
            Some(Frame::Blocks(blocks)) => blocks,
            _ => Vec::new(),
        };
        Self {
            blocks: blocks.into(),
        }
    }

    /// The document's blocks.
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Whether the document has nothing to show.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The document as elements. `id` must be unique in the window; the text in it takes its
    /// size and color from the parent.
    pub fn render(&self, id: impl Into<SharedString>, cx: &App) -> Div {
        let mut r = Render {
            id: id.into(),
            next: 0,
        };
        r.blocks(&self.blocks, cx)
    }
}

/// Draws blocks, numbering the elements that need ids.
struct Render {
    id: SharedString,
    next: u64,
}

impl Render {
    fn next_id(&mut self) -> ElementId {
        self.next += 1;
        ElementId::NamedInteger(self.id.clone(), self.next)
    }

    fn blocks(&mut self, blocks: &[Block], cx: &App) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .min_w_0()
            .children(blocks.iter().map(|b| self.block(b, cx)))
    }

    fn block(&mut self, block: &Block, cx: &App) -> Div {
        let theme = theme(cx);
        match block {
            Block::Paragraph(inline) => div().child(self.inline(inline, cx)),
            Block::Heading(level, inline) => div()
                .text_size(px(match level {
                    1 => 18.0,
                    2 => 16.0,
                    3 => 14.0,
                    _ => 13.0,
                }))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(self.inline(inline, cx)),
            Block::Code { language, code } => {
                let syntax = theme.syntax_colors();
                let highlights = crate::Token::spans(language, code)
                    .iter()
                    .map(|(range, token)| {
                        let style = HighlightStyle {
                            color: Some(syntax.color(*token)),
                            ..HighlightStyle::default()
                        };
                        (range.clone(), style)
                    })
                    .collect::<Vec<_>>();
                div()
                    .p(px(8.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_primary)
                    .font_family(BUNDLED_FAMILY)
                    .text_size(px(12.0))
                    .child(
                        SelectableText::new(self.next_id(), code.clone())
                            .with_highlights(highlights),
                    )
            }
            Block::Quote(blocks) => div()
                .pl(px(10.0))
                .border_l_2()
                .border_color(theme.border_primary)
                .text_color(theme.text_secondary)
                .child(self.blocks(blocks, cx)),
            Block::List { start, items } => {
                let mut list = div().flex().flex_col().gap(px(4.0));
                for (ix, item) in items.iter().enumerate() {
                    let marker = match (item.task, start) {
                        (Some(true), _) => "☑".to_string(),
                        (Some(false), _) => "☐".to_string(),
                        (None, Some(n)) => format!("{}.", n + ix as u64),
                        (None, None) => "•".to_string(),
                    };
                    list = list.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_none()
                                    .min_w(px(14.0))
                                    .text_color(theme.text_tertiary)
                                    .child(marker),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.blocks(&item.blocks, cx)),
                            ),
                    );
                }
                list
            }
            Block::Table { aligns, head, rows } => {
                let mut table = div()
                    .flex()
                    .flex_col()
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .overflow_hidden();
                let row = |r: &mut Self, cells: &[Inline], header: bool, cx: &App| {
                    let theme = crate::theme(cx);
                    let mut line = div().flex().flex_row().when(header, |l| {
                        l.bg(theme.bg_secondary).font_weight(FontWeight::SEMIBOLD)
                    });
                    for (ix, cell) in cells.iter().enumerate() {
                        let cell_div = div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .px(px(8.0))
                            .py(px(4.0))
                            .when(ix > 0, |c| {
                                c.border_l_1().border_color(theme.border_primary)
                            });
                        let cell_div = match aligns.get(ix) {
                            Some(Alignment::Center) => cell_div.justify_center(),
                            Some(Alignment::Right) => cell_div.justify_end(),
                            _ => cell_div,
                        };
                        line = line.child(cell_div.child(r.inline(cell, cx)));
                    }
                    line
                };
                table = table.child(row(self, head, true, cx));
                for cells in rows {
                    let line = row(self, cells, false, cx);
                    table = table.child(line.border_t_1().border_color(theme.border_primary));
                }
                table
            }
            Block::Rule => div().h(px(1.0)).bg(theme.border_primary),
        }
    }

    /// Inline text with its styles. Text with links can't be selected, since a press on a link
    /// opens it.
    fn inline(&mut self, inline: &Inline, cx: &App) -> gpui::AnyElement {
        let theme = theme(cx);
        let link = theme.state_color(crate::StateTone::Active);
        let has_links = !inline.links.is_empty();
        let style_of = |span: &Span| -> HighlightStyle {
            match span {
                Span::Strong => HighlightStyle {
                    font_weight: Some(FontWeight::BOLD),
                    ..HighlightStyle::default()
                },
                Span::Emphasis => HighlightStyle {
                    font_style: Some(FontStyle::Italic),
                    ..HighlightStyle::default()
                },
                Span::Strike => HighlightStyle {
                    strikethrough: Some(StrikethroughStyle {
                        thickness: px(1.0),
                        color: None,
                    }),
                    ..HighlightStyle::default()
                },
                // Selectable text draws code on a box; linked text, which can't, fills it.
                Span::Code if has_links => HighlightStyle {
                    background_color: Some(theme.bg_elevated),
                    ..HighlightStyle::default()
                },
                Span::Code => HighlightStyle::default(),
                Span::Link => HighlightStyle {
                    color: Some(link),
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(link),
                        wavy: false,
                    }),
                    ..HighlightStyle::default()
                },
            }
        };
        let highlights = segments(&inline.spans, style_of);
        let code: Vec<(Range<usize>, SharedString)> = inline
            .spans
            .iter()
            .filter(|(_, s)| *s == Span::Code)
            .map(|(r, _)| (r.clone(), SharedString::from(BUNDLED_FAMILY)))
            .collect();
        let id = self.next_id();
        if !has_links {
            let boxes = code.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>();
            return SelectableText::new(id, inline.text.clone())
                .with_highlights(highlights)
                .with_boxes(boxes, theme.bg_elevated, theme.border_primary)
                .with_font_family_overrides(code)
                .into_any_element();
        }
        let styled = StyledText::new(inline.text.clone())
            .with_highlights(highlights)
            .with_font_family_overrides(code);
        let urls: Rc<[String]> = inline.links.iter().map(|(_, u)| u.clone()).collect();
        let ranges = inline.links.iter().map(|(r, _)| r.clone()).collect();
        InteractiveText::new(id, styled)
            .on_click(ranges, move |ix, _, cx| {
                if let Some(url) = urls.get(ix) {
                    cx.open_url(url);
                }
            })
            .into_any_element()
    }
}

/// Spans as the sorted, disjoint ranges text layout needs, each with the styles of every span
/// over it merged, as nested emphasis in a link is.
fn segments(
    spans: &[(Range<usize>, Span)],
    style: impl Fn(&Span) -> HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut bounds: Vec<usize> = spans.iter().flat_map(|(r, _)| [r.start, r.end]).collect();
    bounds.sort_unstable();
    bounds.dedup();
    let mut by_start: Vec<&(Range<usize>, Span)> = spans.iter().collect();
    by_start.sort_by_key(|(r, _)| r.start);
    let mut next = 0;
    let mut active: Vec<&(Range<usize>, Span)> = Vec::new();
    let mut out = Vec::new();
    for pair in bounds.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        active.retain(|(r, _)| r.end > from);
        while next < by_start.len() && by_start[next].0.start <= from {
            if by_start[next].0.end > from {
                active.push(by_start[next]);
            }
            next += 1;
        }
        if active.is_empty() {
            continue;
        }
        let mut merged = HighlightStyle::default();
        for (_, span) in &active {
            merged = merged.highlight(style(span));
        }
        out.push((from..to, merged));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn para(md: &Markdown, ix: usize) -> &Inline {
        match &md.blocks()[ix] {
            Block::Paragraph(i) | Block::Heading(_, i) => i,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn inline_styles_and_links() {
        let md = Markdown::parse(
            "Deployed **staging** to `eu-1`: [link](https://staging.example) and \
             [bad](javascript:alert(1)) ~~old~~",
        );
        let p = para(&md, 0);
        assert_eq!(
            p.text,
            "Deployed staging to \u{a0}eu-1\u{a0}: link and bad old"
        );
        let span = |s: Span| {
            p.spans
                .iter()
                .find(|(_, k)| *k == s)
                .map(|(r, _)| &p.text[r.clone()])
        };
        assert_eq!(span(Span::Strong), Some("staging"));
        assert_eq!(
            span(Span::Code),
            Some("\u{a0}eu-1\u{a0}"),
            "padded for its box"
        );
        assert_eq!(span(Span::Strike), Some("old"));
        assert_eq!(p.links.len(), 1, "only the https link opens");
        assert_eq!(&p.text[p.links[0].0.clone()], "link");
        assert_eq!(p.links[0].1, "https://staging.example");
    }

    #[test]
    fn blocks_lists_tasks_and_tables() {
        let md = Markdown::parse(
            "# Title\n\n- one\n- two\n  - nested\n\n3. three\n4. four\n\n- [x] done\n- [ ] todo\n\n\
             > quoted\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|:-|-:|\n| 1 | 2 |\n\n---\n",
        );
        let b = md.blocks();
        assert!(matches!(&b[0], Block::Heading(1, i) if i.text == "Title"));
        let Block::List { start: None, items } = &b[1] else {
            panic!("{:?}", b[1]);
        };
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0].blocks[0], Block::Paragraph(i) if i.text == "one"));
        assert!(matches!(&items[1].blocks[1], Block::List { .. }));
        assert!(matches!(&b[2], Block::List { start: Some(3), items } if items.len() == 2));
        let Block::List { items, .. } = &b[3] else {
            panic!("{:?}", b[3]);
        };
        assert_eq!(
            items.iter().map(|i| i.task).collect::<Vec<_>>(),
            [Some(true), Some(false)]
        );
        assert!(
            matches!(&b[4], Block::Quote(q) if matches!(&q[0], Block::Paragraph(i) if i.text == "quoted"))
        );
        assert_eq!(
            b[5],
            Block::Code {
                language: "rust".into(),
                code: "fn main() {}".into()
            }
        );
        let Block::Table { aligns, head, rows } = &b[6] else {
            panic!("{:?}", b[6]);
        };
        assert_eq!(aligns, &[Alignment::Left, Alignment::Right]);
        assert_eq!(head[1].text, "b");
        assert_eq!(rows[0][0].text, "1");
        assert_eq!(b[7], Block::Rule);
    }

    #[test]
    fn html_and_images_are_text() {
        let md = Markdown::parse("<script>alert(1)</script>\n\nsee ![a chart](https://x/c.png)");
        assert!(matches!(&md.blocks()[0], Block::Paragraph(i) if i.text.contains("<script>")));
        let p = para(&md, 1);
        assert_eq!(p.text, "see a chart");
        assert!(p.links.is_empty());
    }

    #[test]
    fn nested_spans_become_disjoint_segments() {
        let md = Markdown::parse("[a **b** c](https://x) **d**");
        let p = para(&md, 0);
        let segs = segments(&p.spans, |s| HighlightStyle {
            font_weight: (*s == Span::Strong).then_some(FontWeight::BOLD),
            underline: (*s == Span::Link).then(UnderlineStyle::default),
            ..HighlightStyle::default()
        });
        let ranges: Vec<&str> = segs.iter().map(|(r, _)| &p.text[r.clone()]).collect();
        assert_eq!(ranges, ["a ", "b", " c", "d"]);
        assert!(segs[1].1.font_weight.is_some() && segs[1].1.underline.is_some());
        assert!(segs[3].1.underline.is_none());
    }

    #[gpui::test]
    fn documents_render(cx: &mut gpui::TestAppContext) {
        cx.update(crate::init);
        let md = Markdown::parse(
            "# Deploy\n\nTo **[staging](https://s.example)** with `make` and *~~old~~*.\n\n\
             - [x] built\n- [ ] tested\n\n| k | v |\n|-|-|\n| a | `b` |\n\n```\ncode\n```\n",
        );
        let window = cx.add_window(|_, _| View(md));
        cx.run_until_parked();
        window.update(cx, |_, window, _| window.refresh()).unwrap();
        cx.run_until_parked();
    }

    struct View(Markdown);

    impl gpui::Render for View {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            self.0.render("doc", cx)
        }
    }

    #[test]
    fn deep_nesting_is_flattened() {
        let source = format!("{}deep", "> ".repeat(500));
        let md = Markdown::parse(&source);
        fn depth(blocks: &[Block]) -> usize {
            blocks
                .iter()
                .map(|b| match b {
                    Block::Quote(inner) => 1 + depth(inner),
                    _ => 0,
                })
                .max()
                .unwrap_or(0)
        }
        assert_eq!(depth(md.blocks()), MAX_DEPTH);
        let text = format!("{}x", "- ".repeat(400));
        assert!(!Markdown::parse(&text).is_empty());
    }
}
