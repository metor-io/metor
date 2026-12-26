use std::{cell::Cell, cell::RefCell, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, Context, Entity, IntoElement, Modifiers, MouseButton, Pixels, Point, Render,
    VisualTestContext, Window, div, point, prelude::*, px, size,
};

use super::*;

const CARD_HEIGHT: f32 = 80.0;

/// Cards numbered by where they start: column `c`'s card `i` in lane `l` is
/// `l * 1_000_000 + c * 100_000 + i`.
struct Cards {
    /// Cells by lane, then column.
    cells: Vec<Vec<Vec<u32>>>,
    lanes: bool,
    folded: Vec<bool>,
    /// The cards a drag from a marked card carries.
    marked: Vec<u32>,
    /// A column that refuses drops.
    refuse: Option<usize>,
    rendered: Rc<Cell<usize>>,
}

impl Cards {
    fn new(lanes: usize, columns: usize, per_cell: usize, rendered: Rc<Cell<usize>>) -> Self {
        let cells = (0..lanes.max(1))
            .map(|l| {
                (0..columns)
                    .map(|c| {
                        (0..per_cell as u32)
                            .map(|i| l as u32 * 1_000_000 + c as u32 * 100_000 + i)
                            .collect()
                    })
                    .collect()
            })
            .collect();
        Self {
            cells,
            lanes: lanes > 0,
            folded: vec![false; columns],
            marked: Vec::new(),
            refuse: None,
            rendered,
        }
    }
}

impl BoardDelegate for Cards {
    type Card = u32;

    fn columns_count(&self) -> usize {
        self.folded.len()
    }

    fn lanes_count(&self) -> usize {
        if self.lanes { self.cells.len() } else { 0 }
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

    fn render_card(
        &mut self,
        card: &u32,
        _: &mut Window,
        _: &mut Context<Board<Self>>,
    ) -> AnyElement {
        self.rendered.set(self.rendered.get() + 1);
        div().size_full().child(card.to_string()).into_any_element()
    }

    fn render_header(
        &mut self,
        column: usize,
        _: bool,
        _: &mut Window,
        _: &mut Context<Board<Self>>,
    ) -> AnyElement {
        div().child(format!("column {column}")).into_any_element()
    }

    fn drag_set(&self, card: &u32) -> Vec<u32> {
        if self.marked.contains(card) {
            self.marked.clone()
        } else {
            vec![*card]
        }
    }

    fn can_drop(&self, _: &[u32], _: usize, column: usize) -> bool {
        self.refuse != Some(column)
    }
}

struct Host {
    board: Entity<Board<Cards>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.board.clone())
    }
}

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    board: Entity<Board<Cards>>,
    events: Rc<RefCell<Vec<BoardEvent<u32>>>>,
    rendered: Rc<Cell<usize>>,
}

fn harness(
    cx: &mut gpui::TestAppContext,
    build: impl FnOnce(Rc<Cell<usize>>) -> Cards,
) -> Harness<'_> {
    let rendered = Rc::new(Cell::new(0));
    let events = Rc::new(RefCell::new(Vec::new()));
    let cards = build(rendered.clone());
    let (host, cx) = cx.add_window_view(|_, cx| {
        crate::set_theme(cx, Arc::new(crate::DARK.clone()));
        let board = cx.new(|_| Board::new(cards));
        let sink = events.clone();
        cx.subscribe(&board, move |_, _, event: &BoardEvent<u32>, _| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
        Host { board }
    });
    cx.simulate_resize(size(px(1000.0), px(600.0)));
    cx.refresh().unwrap();
    let board = cx.update(|_, cx| host.read(cx).board.clone());
    Harness {
        cx,
        board,
        events,
        rendered,
    }
}

impl Harness<'_> {
    /// How many cards one fresh frame builds.
    fn cards_built(&mut self) -> usize {
        self.rendered.set(0);
        let board = self.board.clone();
        self.cx
            .update(|_, cx| board.update(cx, |_, cx| cx.notify()));
        self.cx.refresh().unwrap();
        self.rendered.get()
    }

    /// The middle of card `ix` in `column` of a board without lanes, at the top of its scroll.
    fn card_center(&self, column: usize, ix: usize) -> Point<Pixels> {
        let m = Metrics::new(geometry::COLUMN_WIDTH, CARD_HEIGHT, 1.0);
        point(
            px(column as f32 * m.column + m.column / 2.0),
            px(m.header + m.card_top(0.0, ix) + m.card / 2.0),
        )
    }

    /// Presses on `from` and drags to `to`, without letting go.
    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let none = Modifiers::default();
        self.cx.simulate_mouse_down(from, MouseButton::Left, none);
        self.cx
            .simulate_mouse_move(from + point(px(10.0), px(10.0)), MouseButton::Left, none);
        self.cx.refresh().unwrap();
        self.cx.simulate_mouse_move(to, MouseButton::Left, none);
        self.cx.refresh().unwrap();
    }

    fn release(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.cx.refresh().unwrap();
    }

    fn drops(&self) -> Vec<BoardEvent<u32>> {
        self.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, BoardEvent::Drop { .. }))
            .cloned()
            .collect()
    }

    fn read<R>(&mut self, f: impl FnOnce(&Board<Cards>) -> R) -> R {
        let board = self.board.clone();
        self.cx.update(|_, cx| f(board.read(cx)))
    }
}

#[gpui::test]
fn only_cards_in_view_are_built_without_lanes(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 3, 10_000, r));
    let built = h.cards_built();
    // A 564px column body, plus the overdraw either side, holds about a dozen 88px slots.
    assert!(built > 3 * 5, "the visible cards are built: {built}");
    assert!(built < 3 * 15, "only the visible cards are built: {built}");
}

#[gpui::test]
fn only_cells_in_view_are_built_with_lanes(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(40, 6, 300, r));
    let built = h.cards_built();
    // Three or four columns of a 600px viewport, each showing about a dozen cards of the first
    // lane: nothing near the 72,000 cards there are.
    assert!(built > 0);
    assert!(built < 6 * 15, "only the visible cards are built: {built}");
}

#[gpui::test]
fn a_drop_lands_at_the_slot_under_the_pointer(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 3, 20, r));
    // Into column 1, below card 1's middle and above card 2's: slot 2.
    let to = h.card_center(1, 2) - point(px(0.0), px(CARD_HEIGHT / 2.0 + 2.0));
    h.drag(h.card_center(0, 0), to);
    let target = h.read(|b| b.drop_target());
    assert_eq!(
        target,
        Some(DropTarget {
            lane: 0,
            column: 1,
            slot: 2,
            gap: true,
            allowed: true,
        })
    );
    // The dragged card is lifted out of its column, which closes up, and the target opens a
    // gap at the slot: card 2 moves down a place.
    assert_eq!(h.read(|b| (b.shown_len(0, 0), b.shown_len(0, 1))), (19, 21));
    assert!(h.read(|b| b.arranged(0, 1).contains(&(2, 3))));
    assert!(h.read(|b| b.arranged(0, 0).iter().all(|(ix, _)| *ix != 0)));
    assert_eq!(h.read(|b| b.dragging().map(<[u32]>::to_vec)), Some(vec![0]));
    h.release(to);
    assert_eq!(
        h.drops(),
        vec![BoardEvent::Drop {
            cards: vec![0],
            lane: 0,
            column: 1,
            slot: 2,
        }]
    );
    assert!(h.read(|b| b.dragging().is_none()));
}

#[gpui::test]
fn a_marked_drag_carries_the_set_and_counts_slots_without_it(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| {
        let mut cards = Cards::new(0, 2, 20, r);
        cards.marked = vec![1, 3];
        cards
    });
    // Within column 0: 1 and 3 lift out and the rest close up, so the boundary above the
    // fourth place is slot 3.
    let to = h.card_center(0, 3) - point(px(0.0), px(CARD_HEIGHT / 2.0 + 2.0));
    h.drag(h.card_center(0, 3), to);
    h.release(to);
    assert_eq!(
        h.drops(),
        vec![BoardEvent::Drop {
            cards: vec![1, 3],
            lane: 0,
            column: 0,
            slot: 3,
        }]
    );
}

#[gpui::test]
fn a_refused_cell_takes_no_drop(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| {
        let mut cards = Cards::new(0, 3, 5, r);
        cards.refuse = Some(1);
        cards
    });
    let to = h.card_center(1, 1);
    h.drag(h.card_center(0, 0), to);
    assert_eq!(h.read(|b| b.drop_target().map(|t| t.allowed)), Some(false));
    h.release(to);
    assert!(h.drops().is_empty());
}

#[gpui::test]
fn a_folded_column_takes_drops_at_slot_0(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| {
        let mut cards = Cards::new(0, 3, 5, r);
        cards.folded[1] = true;
        cards
    });
    // Column 1 is a rail from 300 to 336.
    let to = point(px(318.0), px(300.0));
    h.drag(h.card_center(0, 0), to);
    h.release(to);
    assert_eq!(
        h.drops(),
        vec![BoardEvent::Drop {
            cards: vec![0],
            lane: 0,
            column: 1,
            slot: 0,
        }]
    );
}

#[gpui::test]
fn escape_cancels_the_drag(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 3, 5, r));
    let to = h.card_center(1, 1);
    h.drag(h.card_center(0, 0), to);
    assert!(h.read(|b| b.dragging().is_some()));
    h.cx.simulate_keystrokes("escape");
    h.cx.refresh().unwrap();
    assert!(h.read(|b| b.dragging().is_none()));
    h.release(to);
    assert!(h.drops().is_empty());
}

#[gpui::test]
fn lanes_drop_into_the_lane_under_the_pointer(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(3, 3, 2, r));
    let m = Metrics::new(geometry::COLUMN_WIDTH, CARD_HEIGHT, 1.0);
    // Each lane's cells hold two cards; lane 1's band starts a foot and a gap below lane 0's
    // cells.
    let lane_cells = m.cell_height(0.0, 2);
    let lane1_cells_top = m.header + lane_cells + m.gutter + m.lane_gap + m.header;
    // The header strip sits above the viewport.
    let to = point(
        px(2.5 * m.column),
        px(m.header + lane1_cells_top + m.card_top(0.0, 1) + m.card - 5.0),
    );
    h.drag(h.card_center(0, 0), to);
    h.release(to);
    assert_eq!(
        h.drops(),
        vec![BoardEvent::Drop {
            cards: vec![0],
            lane: 1,
            column: 2,
            slot: 2,
        }]
    );
}

#[gpui::test]
fn clicks_and_menus_name_the_card(cx: &mut gpui::TestAppContext) {
    let h = harness(cx, |r| Cards::new(0, 2, 5, r));
    let at = h.card_center(1, 3);
    h.cx.simulate_click(at, Modifiers::default());
    h.cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    let events = h.events.borrow().clone();
    assert_eq!(
        events,
        vec![
            BoardEvent::Click {
                card: 100_003,
                lane: 0,
                column: 1,
                ix: 3,
                modifiers: Modifiers::default(),
            },
            BoardEvent::ContextMenu {
                card: 100_003,
                lane: 0,
                column: 1,
                ix: 3,
                position: at,
            },
        ]
    );
}

#[gpui::test]
fn reveal_scrolls_a_column_to_the_card(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 2, 1_000, r));
    let board = h.board.clone();
    h.cx.update(|_, cx| board.update(cx, |b, cx| b.reveal(0, 1, 500, cx)));
    h.cx.refresh().unwrap();
    let m = Metrics::new(geometry::COLUMN_WIDTH, CARD_HEIGHT, 1.0);
    let (offset, view) = h.read(|b| {
        let handle = &b.column_scroll[1];
        (
            -f32::from(handle.offset().y),
            f32::from(handle.bounds().size.height),
        )
    });
    let top = m.card_top(0.0, 500);
    assert!(offset <= top && top + m.card <= offset + view);
    // The other column stays where it was.
    assert_eq!(h.read(|b| b.column_scroll[0].offset().y), px(0.0));
}

#[gpui::test]
fn a_wheel_past_the_top_still_draws_the_first_cards(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 1, 1_000, r));
    // gpui leaves the handle past its end after a wheel, until the next paint.
    h.read(|b| b.column_scroll[0].set_offset(point(px(0.0), px(5_000.0))));
    assert!(h.cards_built() > 0, "the column isn't blank");
}

#[gpui::test]
fn a_dropped_card_starts_from_the_preview(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 2, 5, r));
    let (from, to) = (h.card_center(0, 0), h.card_center(1, 2));
    h.drag(from, to);
    h.release(to);
    let pose = h.read(|b| b.landing_from(&0, (0, 1))).unwrap();
    // Held 10px below its middle, where the drag began, and let go over the middle of place 2.
    let m = Metrics::new(geometry::COLUMN_WIDTH, CARD_HEIGHT, 1.0);
    assert!(
        (pose.top + 10.0 - m.card_top(0.0, 2)).abs() < 1.0,
        "{pose:?}"
    );
    assert!((pose.x + 10.0).abs() < 1.0, "{pose:?}");
}

#[gpui::test]
fn a_folding_column_narrows_over_frames(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, |r| Cards::new(0, 2, 5, r));
    let board = h.board.clone();
    h.cx.update(|_, cx| {
        board.update(cx, |b, cx| {
            b.delegate_mut().folded[0] = true;
            cx.notify();
        })
    });
    h.cx.refresh().unwrap();
    let width = h.read(|b| b.layout.columns.width[0]);
    assert!(
        width > geometry::RAIL_WIDTH && width <= geometry::COLUMN_WIDTH,
        "{width}"
    );
    std::thread::sleep(SLIDE);
    h.cards_built();
    assert_eq!(h.read(|b| b.layout.columns.width[0]), geometry::RAIL_WIDTH);
}
