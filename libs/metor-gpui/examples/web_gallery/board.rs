//! The board, clamped text and edge-scroll pages: a few thousand made-up issues on a kanban
//! board, titles clamped at several widths, and a list that scrolls while a row is dragged
//! near its edge.

use gpui::{
    AnyElement, Axis, ClickEvent, Context, DragMoveEvent, Entity, Pixels, Render, ScrollHandle,
    SharedString, Window, div, prelude::*, px,
};
use metor_gpui::board::{Board, BoardDelegate, BoardEvent};
use metor_gpui::button::{header_button, icon_button, pressable};
use metor_gpui::drag::EdgeScroll;
use metor_gpui::row::PILL_RADIUS;
use metor_gpui::{Avatar, ClampedText, Icon, Pill, StateTone, Toasts, theme, ui_px};

/// The type scale's small size, for keys and counts.
const SMALL: f32 = 11.0;

/// A card's parts: padding, the key row, two title lines and the chip row, with gaps.
const PADDING: f32 = 10.0;
const KEY_ROW: f32 = 16.0;
const TITLE_LINE: f32 = 16.0;
const CHIP_ROW: f32 = metor_gpui::CONTROL_HEIGHT - 4.0;
const PART_GAP: f32 = 6.0;
const CARD_HEIGHT: f32 = 2.0 * PADDING + KEY_ROW + 2.0 * TITLE_LINE + CHIP_ROW + 2.0 * PART_GAP;

/// The height of the quick-create composer a column's add button opens.
const COMPOSER_HEIGHT: f32 = 40.0;

const STATUSES: [&str; 6] = [
    "Backlog",
    "Todo",
    "In Progress",
    "In Review",
    "Done",
    "Canceled",
];
const PRIORITIES: [&str; 5] = ["No priority", "Urgent", "High", "Medium", "Low"];
const REPOS: [&str; 3] = ["circular", "metor", "gpui"];
const PEOPLE: [&str; 5] = ["sphw", "ada", "grace", "linus", "dependabot[bot]"];
const LABELS: [&str; 5] = ["bug", "docs", "enhancement", "ui", "sync"];
const WORDS: [&str; 24] = [
    "board", "drag", "column", "lane", "card", "replica", "sync", "webhook", "query", "cursor",
    "scroll", "header", "token", "cache", "index", "status", "priority", "cycle", "label",
    "filter", "layout", "frame", "overlay", "position",
];

/// One made-up issue.
struct Issue {
    number: u32,
    repo: &'static str,
    title: SharedString,
    assignee: &'static str,
    status: usize,
    priority: usize,
    labels: Vec<&'static str>,
}

/// The board's delegate: issues in one global order, shown in cells by status and, with lanes,
/// by priority.
pub struct Issues {
    issues: Vec<Issue>,
    /// Every issue id, in board order.
    order: Vec<u32>,
    /// Issue ids by lane, then column, in board order.
    cells: Vec<Vec<Vec<u32>>>,
    lanes: bool,
    folded: Vec<bool>,
    lane_folded: Vec<bool>,
    marked: Vec<u32>,
    /// The column whose composer is open.
    composing: Option<usize>,
}

impl Issues {
    pub fn new(count: u32) -> Self {
        // A small LCG, so the gallery looks the same on every run.
        let mut seed = 0x2545_f491_u64;
        let mut next = move |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let issues = (0..count)
            .map(|id| {
                let words = 3 + next(12);
                let title: Vec<&str> = (0..words).map(|_| WORDS[next(WORDS.len())]).collect();
                let mut title = title.join(" ");
                title[..1].make_ascii_uppercase();
                Issue {
                    number: 100 + id,
                    repo: REPOS[next(REPOS.len())],
                    title: title.into(),
                    assignee: PEOPLE[next(PEOPLE.len())],
                    // Most work sits in the backlog and done columns, as on a real board.
                    status: [0, 0, 0, 1, 1, 2, 3, 4, 4, 4, 5][next(11)],
                    priority: next(PRIORITIES.len()),
                    labels: (0..next(4)).map(|_| LABELS[next(LABELS.len())]).collect(),
                }
            })
            .collect();
        let mut folded = vec![false; STATUSES.len()];
        folded[5] = true;
        let mut this = Self {
            issues,
            order: (0..count).collect(),
            cells: Vec::new(),
            lanes: false,
            folded,
            lane_folded: vec![false; PRIORITIES.len()],
            marked: Vec::new(),
            composing: None,
        };
        this.rebuild();
        this
    }

    fn lane_of(&self, id: u32) -> usize {
        if self.lanes {
            self.issues[id as usize].priority
        } else {
            0
        }
    }

    /// Sorts the global order into cells.
    fn rebuild(&mut self) {
        let lanes = if self.lanes { PRIORITIES.len() } else { 1 };
        let mut cells = vec![vec![Vec::new(); STATUSES.len()]; lanes];
        for &id in &self.order {
            cells[self.lane_of(id)][self.issues[id as usize].status].push(id);
        }
        self.cells = cells;
    }

    fn set_lanes(&mut self, lanes: bool) {
        self.lanes = lanes;
        self.rebuild();
    }

    /// Moves `cards` into the cell at `lane` and `column`, at `slot` counted without them: their
    /// fields change to the cell's, and in the global order they go right after the card before
    /// the slot, or right before the first card when the slot is 0.
    fn drop_cards(&mut self, cards: &[u32], lane: usize, column: usize, slot: usize) {
        for &id in cards {
            let issue = &mut self.issues[id as usize];
            issue.status = column;
            if self.lanes {
                issue.priority = lane;
            }
        }
        let rest: Vec<u32> = self.cells[lane][column]
            .iter()
            .copied()
            .filter(|id| !cards.contains(id))
            .collect();
        self.order.retain(|id| !cards.contains(id));
        let at = match (slot.checked_sub(1).and_then(|k| rest.get(k)), rest.first()) {
            (Some(before), _) => self.order.iter().position(|id| id == before).map(|i| i + 1),
            (None, Some(first)) => self.order.iter().position(|id| id == first),
            (None, None) => None,
        }
        .unwrap_or(self.order.len());
        self.order.splice(at..at, cards.iter().copied());
        self.rebuild();
    }

    fn handle(&mut self, event: &BoardEvent<u32>, cx: &mut gpui::App) {
        match event {
            BoardEvent::Drop {
                cards,
                lane,
                column,
                slot,
            } => {
                self.drop_cards(cards, *lane, *column, *slot);
                self.marked.clear();
            }
            BoardEvent::Click {
                card, modifiers, ..
            } => {
                if modifiers.shift || metor_gpui::primary_modifier(modifiers) {
                    if let Some(at) = self.marked.iter().position(|id| id == card) {
                        self.marked.remove(at);
                    } else {
                        self.marked.push(*card);
                    }
                } else {
                    self.marked.clear();
                    let issue = &self.issues[*card as usize];
                    Toasts::push(
                        StateTone::Idle,
                        format!("opened {}#{}", issue.repo, issue.number),
                        cx,
                    );
                }
            }
            BoardEvent::ContextMenu { card, .. } => {
                let issue = &self.issues[*card as usize];
                Toasts::push(
                    StateTone::Idle,
                    format!("menu for {}#{}", issue.repo, issue.number),
                    cx,
                );
            }
        }
    }

    fn count(&self, column: usize) -> usize {
        self.cells.iter().map(|lane| lane[column].len()).sum()
    }
}

/// A status's swatch: a small rounded square in its color.
fn swatch(column: usize, cx: &gpui::App) -> impl IntoElement {
    div()
        .flex_none()
        .size(ui_px(10.0))
        .rounded(ui_px(PILL_RADIUS))
        .bg(theme(cx).line_colors[column % 8])
}

impl BoardDelegate for Issues {
    type Card = u32;

    fn columns_count(&self) -> usize {
        STATUSES.len()
    }

    fn lanes_count(&self) -> usize {
        if self.lanes { PRIORITIES.len() } else { 0 }
    }

    fn cell(&self, lane: usize, column: usize) -> &[u32] {
        &self.cells[lane][column]
    }

    fn card_height(&self) -> Pixels {
        px(CARD_HEIGHT)
    }

    fn column_folded(&self, column: usize) -> bool {
        self.folded[column]
    }

    fn lane_folded(&self, lane: usize) -> bool {
        self.lane_folded[lane]
    }

    fn prefix_height(&self, lane: usize, column: usize) -> Pixels {
        if lane == 0 && self.composing == Some(column) {
            px(COMPOSER_HEIGHT)
        } else {
            px(0.0)
        }
    }

    fn render_prefix(
        &mut self,
        _lane: usize,
        _column: usize,
        _window: &mut Window,
        cx: &mut Context<Board<Self>>,
    ) -> Option<AnyElement> {
        let theme = theme(cx);
        Some(
            div()
                .size_full()
                .flex()
                .items_center()
                .px(ui_px(PADDING))
                .rounded(ui_px(6.0))
                .border_1()
                .border_color(theme.control_active)
                .bg(theme.surface_bg())
                .text_color(theme.text_tertiary)
                .child("New issue…")
                .into_any_element(),
        )
    }

    fn render_card(
        &mut self,
        card: &u32,
        _window: &mut Window,
        cx: &mut Context<Board<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let issue = &self.issues[*card as usize];
        let marked = self.marked.contains(card);
        let hover = theme.text_tertiary;
        let chips = issue.labels.iter().take(2).enumerate().fold(
            div()
                .h(ui_px(CHIP_ROW))
                .flex()
                .flex_row()
                .items_center()
                .gap(ui_px(4.0))
                .overflow_hidden()
                .child(Pill::new(PRIORITIES[issue.priority]).render("priority", &theme)),
            |row, (ix, label)| row.child(Pill::new(*label).render(("label", ix), &theme)),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(ui_px(PART_GAP))
            .p(ui_px(PADDING))
            .rounded(ui_px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(if marked {
                theme.selection_bg
            } else {
                theme.surface_bg()
            })
            .cursor_pointer()
            .hover(move |s| s.border_color(hover))
            .child(
                div()
                    .h(ui_px(KEY_ROW))
                    .flex()
                    .flex_row()
                    .items_center()
                    .text_size(ui_px(SMALL))
                    .text_color(theme.text_secondary)
                    .child(format!("{}#{}", issue.repo, issue.number))
                    .child(
                        div()
                            .ml_auto()
                            .child(Avatar::new(issue.assignee).size(KEY_ROW)),
                    ),
            )
            .child(
                ClampedText::new(issue.title.clone(), 2)
                    .line_height(TITLE_LINE)
                    .reserve()
                    .text_color(theme.text_primary),
            )
            .child(chips)
            .into_any_element()
    }

    fn render_header(
        &mut self,
        column: usize,
        folded: bool,
        _window: &mut Window,
        cx: &mut Context<Board<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let count = self.count(column);
        if folded && self.lanes {
            // With lanes the rail is a header tall: the swatch and the count, the name on hover.
            let name = STATUSES[column];
            return div()
                .id(("rail", column))
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(ui_px(2.0))
                .rounded(ui_px(6.0))
                .bg(theme.bg_secondary)
                .cursor_pointer()
                .tooltip(move |_, cx| metor_gpui::TooltipText::build(name.into(), cx))
                .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                    board.delegate_mut().folded[column] = false;
                    cx.notify();
                }))
                .child(swatch(column, cx))
                .child(
                    div()
                        .text_size(ui_px(SMALL))
                        .text_color(theme.text_tertiary)
                        .child(count.to_string()),
                )
                .into_any_element();
        }
        if folded {
            // The rail: the swatch, the count, then the name a letter a line.
            return div()
                .id(("rail", column))
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(ui_px(6.0))
                .pt(ui_px(12.0))
                .bg(theme.bg_secondary)
                .cursor_pointer()
                .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                    board.delegate_mut().folded[column] = false;
                    cx.notify();
                }))
                .child(swatch(column, cx))
                .child(
                    div()
                        .text_size(ui_px(SMALL))
                        .text_color(theme.text_tertiary)
                        .child(count.to_string()),
                )
                .children(STATUSES[column].chars().map(|c| {
                    div()
                        .h(ui_px(14.0))
                        .text_color(theme.text_secondary)
                        .child(c.to_string())
                }))
                .into_any_element();
        }
        let button = |id: &'static str, icon: Icon, tooltip: &'static str| {
            pressable(
                icon_button(
                    (id, column),
                    icon,
                    theme.text_secondary,
                    gpui::transparent_black(),
                    tooltip,
                    metor_gpui::CONTROL_HEIGHT,
                ),
                &theme,
            )
        };
        div()
            .group("board-header")
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(6.0))
            .px(ui_px(8.0))
            .child(swatch(column, cx))
            .child(div().text_color(theme.text_primary).child(STATUSES[column]))
            .child(
                div()
                    .text_size(ui_px(SMALL))
                    .text_color(theme.text_tertiary)
                    .child(count.to_string()),
            )
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .flex_row()
                    .invisible()
                    .group_hover("board-header", |s| s.visible())
                    .child(button("add", Icon::Add, "New issue").on_click(cx.listener(
                        move |board, _: &ClickEvent, _, cx| {
                            let issues = board.delegate_mut();
                            issues.composing = (issues.composing != Some(column)).then_some(column);
                            cx.notify();
                        },
                    )))
                    .child(
                        button("fold", Icon::ChevronLeft, "Fold").on_click(cx.listener(
                            move |board, _: &ClickEvent, _, cx| {
                                board.delegate_mut().folded[column] = true;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    fn render_lane(
        &mut self,
        lane: usize,
        _window: &mut Window,
        cx: &mut Context<Board<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let count: usize = self.cells[lane].iter().map(Vec::len).sum();
        let icon = if self.lane_folded[lane] {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        };
        div()
            .id(("lane", lane))
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(6.0))
            .px(ui_px(12.0))
            .text_color(theme.text_secondary)
            .cursor_pointer()
            .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                let folded = &mut board.delegate_mut().lane_folded[lane];
                *folded = !*folded;
                cx.notify();
            }))
            // Muted, as a list heads its groups: the lane's card sets it apart.
            .child(icon.svg(10.0, theme.text_tertiary))
            .child(PRIORITIES[lane])
            .child(
                div()
                    .text_color(theme.text_tertiary)
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn drag_set(&self, card: &u32) -> Vec<u32> {
        if !self.marked.contains(card) {
            return vec![*card];
        }
        self.order
            .iter()
            .copied()
            .filter(|id| self.marked.contains(id))
            .collect()
    }
}

/// The board page: a toolbar over the board.
pub struct BoardPage {
    board: Entity<Board<Issues>>,
}

impl BoardPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let board = cx.new(|_| Board::new(Issues::new(5_000)));
        cx.subscribe(&board, |_, board, event: &BoardEvent<u32>, cx| {
            board.update(cx, |board, cx| {
                board.delegate_mut().handle(event, cx);
                cx.notify();
            });
        })
        .detach();
        Self { board }
    }
}

impl Render for BoardPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let lanes = self.board.read(cx).delegate().lanes;
        let board = self.board.clone();
        let toggle = header_button(
            if lanes {
                "Lanes: priority"
            } else {
                "Lanes: none"
            },
            &theme,
        )
        .id("lanes")
        .on_click(move |_, _, cx| {
            board.update(cx, |board, cx| {
                board.delegate_mut().set_lanes(!lanes);
                cx.notify();
            });
        });
        let board = self.board.clone();
        let reveal = header_button("Reveal the last in progress", &theme)
            .id("reveal")
            .on_click(move |_, _, cx| {
                board.update(cx, |board, cx| {
                    let issues = board.delegate();
                    let lane = issues.cells.len() - 1;
                    let ix = issues.cells[lane][2].len().saturating_sub(1);
                    board.reveal(lane, 2, ix, cx);
                });
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(ui_px(8.0))
                    .px(ui_px(12.0))
                    .h(ui_px(metor_gpui::CONTROL_HEIGHT + 8.0))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .child(toggle)
                    .child(reveal)
                    .child(
                        div()
                            .text_color(theme.text_tertiary)
                            .child("Shift-click to mark cards; dragging a marked card drags them all. Escape cancels a drag."),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.board.clone()))
    }
}

/// Titles clamped to one, two and three lines at three widths.
pub fn clamped_text_page(cx: &gpui::App) -> AnyElement {
    let theme = theme(cx);
    let title = "Dragging a marked card between lanes should carry the whole set, keep the \
                 global order, and never write a no-op move back to GitHub";
    let widths = [160.0, 240.0, 320.0];
    let mut page = div().flex().flex_col().gap(ui_px(16.0)).p(ui_px(16.0));
    for lines in 1..=3 {
        let mut row = div().flex().flex_row().items_start().gap(ui_px(16.0));
        for width in widths {
            row = row.child(
                div()
                    .w(ui_px(width))
                    .p(ui_px(8.0))
                    .rounded(ui_px(6.0))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.surface_bg())
                    .flex()
                    .flex_col()
                    .gap(ui_px(4.0))
                    .child(
                        div()
                            .text_size(ui_px(SMALL))
                            .text_color(theme.text_tertiary)
                            .child(format!(
                                "{lines} line{}, {width}px",
                                if lines == 1 { "" } else { "s" }
                            )),
                    )
                    .child(
                        ClampedText::new(title, lines)
                            .line_height(16.0)
                            .text_color(theme.text_primary),
                    ),
            );
        }
        page = page.child(row);
    }
    page.into_any_element()
}

/// A row of the edge-scroll page in flight.
#[derive(Clone)]
struct RowDrag {
    ix: usize,
    label: SharedString,
}

impl Render for RowDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        metor_gpui::table::drag_chip(self.label.clone(), cx)
    }
}

/// A long list whose rows reorder by drag, scrolling while a row is held near its top or bottom.
pub struct EdgePage {
    rows: Vec<SharedString>,
    scroll: ScrollHandle,
    edge: EdgeScroll,
    dragging: bool,
}

impl EdgePage {
    pub fn new() -> Self {
        Self {
            rows: (1..=300).map(|n| format!("Row {n}").into()).collect(),
            scroll: ScrollHandle::new(),
            edge: EdgeScroll::new(Axis::Vertical),
            dragging: false,
        }
    }
}

impl Render for EdgePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        if self.dragging && cx.has_active_drag() {
            self.edge.scroll(
                &self.scroll,
                window.mouse_position(),
                self.scroll.bounds(),
                window,
            );
        } else {
            self.dragging = false;
            self.edge.stop();
        }
        let drop_target = theme.drop_target;
        let rows = self.rows.iter().enumerate().map(|(ix, label)| {
            div()
                .id(("edge-row", ix))
                .flex_none()
                .h(ui_px(metor_gpui::CONTROL_HEIGHT))
                .px(ui_px(8.0))
                .flex()
                .items_center()
                .border_b_1()
                .border_color(theme.border_primary)
                .text_color(theme.text_primary)
                .child(label.clone())
                .on_drag(
                    RowDrag {
                        ix,
                        label: label.clone(),
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
                .drag_over::<RowDrag>(move |s, _, _, _| s.bg(drop_target))
                .on_drop(cx.listener(move |this, drag: &RowDrag, _, cx| {
                    let row = this.rows.remove(drag.ix);
                    this.rows.insert(ix.min(this.rows.len()), row);
                    cx.notify();
                }))
        });
        div()
            .p(ui_px(16.0))
            .flex()
            .flex_col()
            .gap(ui_px(8.0))
            .on_drag_move(cx.listener(|this, _: &DragMoveEvent<RowDrag>, _, cx| {
                this.dragging = true;
                cx.notify();
            }))
            .child(
                div()
                    .text_color(theme.text_tertiary)
                    .child("Drag a row toward the list's top or bottom edge: it scrolls, faster nearer the edge."),
            )
            .child(
                div()
                    .id("edge-list")
                    .w(ui_px(320.0))
                    .h(ui_px(400.0))
                    .rounded(ui_px(6.0))
                    .border_1()
                    .border_color(theme.border_primary)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .children(rows),
            )
    }
}
