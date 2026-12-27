//! The list of names that opens under code being typed, and the line that shows a call's
//! arguments.
//!
//! The host finds the candidates and owns the keys. [`Completion`] keeps those that match what
//! was typed so far, best first, and draws them under the word.

use std::ops::Range;

use gpui::{
    Anchor, AnchoredPositionMode, AnyElement, App, HighlightStyle, Pixels, Point, ScrollStrategy,
    SharedString, StyledText, UniformListScrollHandle, Window, anchored, deferred, div, point,
    prelude::*, px, uniform_list,
};

use crate::editor::Editor;
use crate::fuzzy::FuzzyMatch;
use crate::menu::menu_card;
use crate::row::{LABEL_SIZE, measure_in, row_base};
use crate::theme;

const ROW_HEIGHT: f32 = 24.0;
/// The most rows shown without scrolling.
const ROWS: usize = 9;
/// The type or signature beside a name, and the glyph before it.
const DETAIL: Pixels = px(11.0);
const MIN_WIDTH: f32 = 200.0;
const MAX_WIDTH: f32 = 520.0;
/// Room for the paddings, the glyph and the gaps.
const CHROME: f32 = 56.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CompletionKind {
    /// A parameter to be given by name.
    Argument,
    Variable,
    Field,
    Table,
    Method,
    Function,
    Type,
    Constant,
    Keyword,
}

impl CompletionKind {
    fn glyph(self) -> &'static str {
        match self {
            Self::Table | Self::Type => "◆",
            Self::Argument | Self::Variable | Self::Field | Self::Constant => "▪",
            Self::Method | Self::Function => "ƒ",
            Self::Keyword => "∘",
        }
    }

    /// Which of two equal matches comes first: what the notebook has, then the language.
    fn tier(self) -> u8 {
        match self {
            Self::Argument => 0,
            Self::Variable | Self::Field | Self::Table => 1,
            Self::Method | Self::Function | Self::Type | Self::Constant => 2,
            Self::Keyword => 3,
        }
    }
}

/// One candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    /// Its type or signature, or empty.
    pub detail: String,
    pub kind: CompletionKind,
    /// What accepting it writes.
    pub insert: String,
}

impl CompletionItem {
    pub fn new(label: impl Into<String>, kind: CompletionKind, detail: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            insert: label.clone(),
            label,
            detail: detail.into(),
            kind,
        }
    }
}

/// An open list.
#[derive(Clone, Debug)]
pub struct Completion {
    start: usize,
    query: String,
    items: Vec<CompletionItem>,
    /// Those that match, best first.
    shown: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
}

/// Whether `found` begins where a word of `label` does, so that one letter doesn't match nearly
/// everything.
fn starts_word(label: &str, found: &FuzzyMatch) -> bool {
    let Some(&first) = found.positions.first() else {
        return true;
    };
    let before = label[..first].chars().next_back();
    before.is_none_or(|before| {
        !before.is_alphanumeric()
            || (before.is_lowercase() && label[first..].starts_with(char::is_uppercase))
    })
}

impl Completion {
    /// A list for the word that starts at `start`, of which `query` was typed.
    pub fn new(start: usize, query: &str, items: Vec<CompletionItem>) -> Self {
        let mut this = Self {
            start,
            query: String::new(),
            items,
            shown: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
        };
        this.filter(query);
        this
    }

    /// Where the word it completes starts.
    pub fn start(&self) -> usize {
        self.start
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Keeps what matches `query`, best first, and selects the best.
    pub fn filter(&mut self, query: &str) {
        let items = self.items.iter().enumerate();
        let mut shown: Vec<_> = items
            .filter_map(|(ix, item)| {
                let found = FuzzyMatch::new(query, &item.label)?;
                if !starts_word(&item.label, &found) {
                    return None;
                }
                let head = item.label.get(..query.len());
                let prefix = match head {
                    Some(head) if head == query => 0,
                    Some(head) if head.eq_ignore_ascii_case(query) => 1,
                    _ => 2,
                };
                // Without a query, candidates of a kind keep the host's order.
                let length = if query.is_empty() {
                    0
                } else {
                    item.label.len()
                };
                let rank = (prefix, -found.score, item.kind.tier(), length, ix);
                Some((rank, ix))
            })
            .collect();
        shown.sort_unstable();
        self.shown = shown.into_iter().map(|(_, ix)| ix).collect();
        self.query = query.to_string();
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// The candidate at `row`, as shown.
    pub fn item(&self, row: usize) -> Option<&CompletionItem> {
        self.items.get(*self.shown.get(row)?)
    }

    pub fn selected(&self) -> Option<&CompletionItem> {
        self.item(self.selected)
    }

    /// Selects the next candidate, or the one before; the ends meet.
    pub fn step(&mut self, down: bool) {
        let count = self.shown.len().max(1);
        let by = if down { 1 } else { count - 1 };
        self.selected = (self.selected + by) % count;
        let strategy = ScrollStrategy::Nearest;
        self.scroll.scroll_to_item(self.selected, strategy);
    }

    /// The list under its word in `editor`, or above where there is no room. It goes in an
    /// element that has the editor at its top left. `close` is called for a click elsewhere.
    pub fn element(
        &self,
        editor: &Editor,
        pick: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
        close: impl Fn(&mut App) + 'static,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let rows = self.shown.len().min(ROWS);
        let height = px(rows as f32 * ROW_HEIGHT);
        let place = Place::of(editor, self.start, height + px(6.0), true, window)?;
        let items: Vec<CompletionItem> = self
            .shown
            .iter()
            .map(|ix| self.items[*ix].clone())
            .collect();
        let font = gpui::font(crate::font_family(cx));
        // Measuring them all would be slow, and those far down are seldom seen.
        let widths = items.iter().take(50).map(|item| {
            let of = |text, size| measure_in(font.clone(), text, size, window);
            of(&item.label, LABEL_SIZE) + of(&item.detail, DETAIL)
        });
        let width = widths.fold(px(0.0), Pixels::max) + px(CHROME);
        let width = width.clamp(px(MIN_WIDTH), px(MAX_WIDTH));
        let selected = self.selected;
        let list = uniform_list("completions", items.len(), move |range, _, cx| {
            let rows = range.map(|row| {
                let pick = pick.clone();
                candidate(row, &items[row], row == selected, cx)
                    .on_click(move |_, window, cx| pick(row, window, cx))
            });
            rows.collect::<Vec<_>>()
        });
        let list = list.track_scroll(&self.scroll).h(height).w_full();
        let card = menu_card(cx).w(width).child(list);
        let card = card.on_mouse_down_out(move |_, _, cx| close(cx));
        Some(place.show(card))
    }
}

fn candidate(
    row: usize,
    item: &CompletionItem,
    selected: bool,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let theme = theme(cx);
    let small = |text: SharedString| {
        div()
            .relative()
            .text_size(DETAIL)
            .text_color(theme.text_tertiary)
            .child(text)
    };
    row_base(row, selected, cx)
        .h(px(ROW_HEIGHT))
        .gap(px(8.0))
        .child(small(item.kind.glyph().into()).flex_none().w(px(10.0)))
        .child(
            div()
                .relative()
                .flex_none()
                .max_w(px(MAX_WIDTH - CHROME))
                .text_size(LABEL_SIZE)
                .text_color(theme.text_primary)
                .truncate()
                .child(item.label.clone()),
        )
        .child(
            small(item.detail.clone().into())
                .flex_1()
                .min_w_0()
                .text_right()
                .truncate(),
        )
}

/// How to call what the cursor is in the arguments of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallHint {
    /// Such as `clamp(x: f64, lo: f64, hi: f64) -> f64`.
    pub text: String,
    /// The parameter being given, in `text`.
    pub active: Option<Range<usize>>,
    /// Where the called name starts in the code.
    pub at: usize,
}

impl CallHint {
    /// The hint over its call in `editor`, or under it where there is no room, or where a list
    /// is `above`. It goes in an element that has the editor at its top left.
    pub fn element(&self, editor: &Editor, window: &Window, cx: &App) -> Option<AnyElement> {
        let theme = theme(cx);
        let place = Place::of(editor, self.at, px(26.0), false, window)?;
        let active = HighlightStyle {
            color: Some(theme.text_primary),
            font_weight: Some(gpui::FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        let active = self.active.clone().map(|range| (range, active));
        let text = StyledText::new(self.text.clone()).with_highlights(active);
        let card = menu_card(cx)
            .min_w(px(0.0))
            .max_w(px(MAX_WIDTH * 1.5))
            .px(px(8.0))
            .py(px(4.0))
            .text_size(DETAIL)
            .child(text);
        Some(place.show(card))
    }
}

/// Where a card goes by a line of code.
struct Place {
    /// From the editor's top left.
    at: Point<Pixels>,
    below: bool,
    list: bool,
}

impl Place {
    /// By the line that has `offset`, a list under it and a hint over it, if `height` fits there.
    fn of(
        editor: &Editor,
        offset: usize,
        height: Pixels,
        list: bool,
        window: &Window,
    ) -> Option<Self> {
        let line = editor.line_height();
        let at = editor.point_in(offset)?;
        // Where that is in the window, as last drawn.
        let top = editor.point_of(offset)?.y;
        let fits_above = top - height > px(8.0);
        let fits_below = top + line + height < window.viewport_size().height - px(8.0);
        let below = match list {
            true => fits_below || !fits_above,
            false => !fits_above,
        };
        let edge = if below {
            at.y + line + px(2.0)
        } else {
            at.y - px(2.0)
        };
        let at = point(at.x - px(8.0), edge);
        Some(Self { at, below, list })
    }

    fn show(self, card: impl IntoElement) -> AnyElement {
        let anchor = match self.below {
            true => Anchor::TopLeft,
            false => Anchor::BottomLeft,
        };
        let card = div()
            .occlude()
            // A click here must not end typing.
            .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(card);
        let card = anchored()
            .position_mode(AnchoredPositionMode::Local)
            .position(self.at)
            .anchor(anchor)
            .snap_to_window_with_margin(px(8.0))
            .child(card);
        // A list that has to go above covers a hint there.
        let priority = if self.list { 2 } else { 1 };
        let card = deferred(card).with_priority(priority);
        // It is placed from where it is laid out, which has to be the editor's corner.
        let corner = div().absolute().top_0().left_0();
        corner.child(card).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(completion: &Completion) -> Vec<&str> {
        let rows = 0..completion.shown.len();
        rows.map(|row| &*completion.item(row).unwrap().label)
            .collect()
    }

    fn list() -> Completion {
        let items = [
            ("sensors", CompletionKind::Variable),
            ("gain", CompletionKind::Argument),
            ("is", CompletionKind::Keyword),
            ("sin", CompletionKind::Function),
            ("asin", CompletionKind::Function),
            ("spin_rate", CompletionKind::Function),
            ("Sensors", CompletionKind::Type),
        ];
        let items = items.map(|(label, kind)| CompletionItem::new(label, kind, ""));
        Completion::new(0, "", items.to_vec())
    }

    #[test]
    fn everything_is_shown_by_kind_before_typing() {
        let all = [
            "gain",
            "sensors",
            "sin",
            "asin",
            "spin_rate",
            "Sensors",
            "is",
        ];
        assert_eq!(labels(&list()), all);
    }

    #[test]
    fn a_word_is_matched_from_its_start() {
        let mut list = list();
        list.filter("sin");
        // `asin` has it in the middle of a word.
        assert_eq!(labels(&list), ["sin", "spin_rate"]);
        list.filter("Se");
        assert_eq!(labels(&list), ["Sensors", "sensors", "spin_rate"]);
        list.filter("ra");
        assert_eq!(labels(&list), ["spin_rate"]);
        list.filter("x");
        assert!(list.is_empty() && list.selected().is_none());
    }

    #[test]
    fn the_ends_meet() {
        let mut list = list();
        list.filter("sin");
        list.step(false);
        assert_eq!(list.selected().unwrap().label, "spin_rate");
        list.step(true);
        assert_eq!(list.selected().unwrap().label, "sin");
    }
}
