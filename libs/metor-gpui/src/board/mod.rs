//! A kanban board: fixed-width columns side by side, optionally split into lanes, holding cards
//! that drag between them.
//!
//! Like [`Table`](crate::Table) and [`List`](crate::List), the board is generic over a
//! [`BoardDelegate`] that owns the data and draws the headers and cards; the board lays them out,
//! builds only what is in view, and runs the drag. Every card has the same height, so where a
//! card sits is arithmetic (see [`geometry`]) and a column of ten thousand cards costs what the
//! few in view cost.
//!
//! Without lanes each column scrolls on its own under its header, and the columns scroll
//! sideways together. With lanes the board scrolls as one on both axes: the column headers stay
//! at the top and each lane's band stays at the left edge.

pub mod geometry;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    ops::Range,
    time::Duration,
};

use web_time::Instant;

use gpui::{
    AnyElement, Axis, ClickEvent, Context, CursorStyle, Div, DragMoveEvent, ElementId, Empty,
    EntityId, EventEmitter, IntoElement, Modifiers, MouseButton, MouseDownEvent, Pixels, Point,
    Render, ScrollHandle, SharedString, Subscription, WeakEntity, Window, canvas, div, prelude::*,
    px,
};

use crate::drag::EdgeScroll;
use crate::{CONTROL_RADIUS, Theme, font_family, theme, ui_px, ui_scale};
use geometry::{CAPTION_HEIGHT, Columns, Lanes, Metrics, OVERDRAW};

/// The corner radius of a card, which the drag preview's stack follows.
const CARD_RADIUS: f32 = 6.0;

/// How transparent a dragged card's source is, so it holds its place without reading as there.
/// How long a card takes to slide to a new place, as a drag opens and closes gaps.
const SLIDE: Duration = Duration::from_millis(150);
/// How strongly a lane's card shows the elevated surface over the board, so it holds its
/// cells without competing with the cards in them.
const LANE_ALPHA: f32 = 0.5;
/// How strongly a folded column's strip shows in each lane: enough to mark the slot, not so
/// much it reads as a dark bar running down the lane.
const FOLDED_STRIP_ALPHA: f32 = 0.4;
/// The group a cell's hover action shows with.
const CELL_GROUP: &str = "board-cell";

/// The data behind a [`Board`].
///
/// A board is a grid of cells: one per column without lanes, one per lane and column with them.
/// Each cell is a list of cards, given as the delegate's card ids in display order. The delegate
/// draws every header and card; the board places them, scrolls, and runs drags, reporting
/// clicks, menus and drops as [`BoardEvent`]s.
pub trait BoardDelegate: Sized + 'static {
    /// A card's identity, such as an issue id. Drags and events carry these.
    type Card: Clone + Eq + Hash + 'static;

    /// How many columns there are.
    fn columns_count(&self) -> usize;

    /// How many lanes there are. 0, the default, is a board without lanes: its cells are lane
    /// 0 and no band is drawn.
    fn lanes_count(&self) -> usize {
        0
    }

    /// The cards in the cell at `lane` and `column`, top to bottom. It is read several times a
    /// frame, so it should be a slice the delegate keeps rather than one it builds.
    fn cell(&self, lane: usize, column: usize) -> &[Self::Card];

    /// The height of every card, in unscaled pixels. Cards are this tall whatever they hold.
    fn card_height(&self) -> Pixels;

    /// The width of an unfolded column, in unscaled pixels. Cards are this less a
    /// [`GUTTER`](geometry::GUTTER) each side.
    fn column_width(&self) -> Pixels {
        px(geometry::COLUMN_WIDTH)
    }

    /// Whether `column` is folded to a [`RAIL_WIDTH`](geometry::RAIL_WIDTH) rail. A folded
    /// column shows no cards but still takes drops, at slot 0.
    fn column_folded(&self, _column: usize) -> bool {
        false
    }

    /// Whether `lane` is folded to its band. A folded lane shows no cells.
    fn lane_folded(&self, _lane: usize) -> bool {
        false
    }

    /// The space, in unscaled pixels, left of `column` beyond the gutters, such as wider space
    /// between groups of columns. The first column's is ignored.
    fn column_space(&self, _column: usize) -> Pixels {
        px(0.0)
    }

    /// The caption over the columns from `column` up to the next captioned one, such as the
    /// name of a group of columns. A board with any caption draws a row of them above the
    /// headers, [`CAPTION_HEIGHT`](geometry::CAPTION_HEIGHT) tall.
    fn caption(&self, _column: usize) -> Option<SharedString> {
        None
    }

    /// What the cell at `lane` and `column` offers while no drag is under way, such as a button
    /// that adds a card there. Without lanes it shows in the cell's top right corner while the
    /// cell is hovered; with lanes it sits in the lane's band at the column's right edge, in line
    /// with the lane's header, and always shows.
    fn render_cell_action(
        &mut self,
        _lane: usize,
        _column: usize,
        _window: &mut Window,
        _cx: &mut Context<Board<Self>>,
    ) -> Option<AnyElement> {
        None
    }

    /// The height, in unscaled pixels, of what the cell at `lane` and `column` shows above its
    /// cards, such as a composer for a new card. The cards sit below it.
    fn prefix_height(&self, _lane: usize, _column: usize) -> Pixels {
        px(0.0)
    }

    /// What the cell at `lane` and `column` shows above its cards, in
    /// [`prefix_height`](Self::prefix_height).
    fn render_prefix(
        &mut self,
        _lane: usize,
        _column: usize,
        _window: &mut Window,
        _cx: &mut Context<Board<Self>>,
    ) -> Option<AnyElement> {
        None
    }

    /// Draws `card`, filling the card's box. The board adds the click, the context menu and the
    /// drag around it, and dims it while it is being dragged. Buttons inside should stop their
    /// clicks' propagation, so the card isn't clicked too. It also draws the drag preview, so
    /// it shouldn't depend on where the card sits.
    fn render_card(
        &mut self,
        card: &Self::Card,
        window: &mut Window,
        cx: &mut Context<Board<Self>>,
    ) -> AnyElement;

    /// Draws `column`'s header, filling a box [`HEADER_HEIGHT`](geometry::HEADER_HEIGHT) tall,
    /// or, when `folded`, its rail: a box [`RAIL_WIDTH`](geometry::RAIL_WIDTH) wide down the
    /// board's height. With lanes the rail sits in the header row, a header tall, and each lane
    /// shows the folded column as a plain strip, so a rail drawn with lanes should fit that
    /// box. Fold and unfold buttons are the delegate's to draw and handle.
    fn render_header(
        &mut self,
        column: usize,
        folded: bool,
        window: &mut Window,
        cx: &mut Context<Board<Self>>,
    ) -> AnyElement;

    /// Draws `lane`'s band, filling a box [`HEADER_HEIGHT`](geometry::HEADER_HEIGHT) tall and
    /// as wide as the board's viewport, which stays at the left edge as the board scrolls. It
    /// sits at the top of the lane's card, which the board draws, so it needs no fill of its own.
    fn render_lane(
        &mut self,
        _lane: usize,
        _window: &mut Window,
        _cx: &mut Context<Board<Self>>,
    ) -> AnyElement {
        Empty.into_any_element()
    }

    /// Whether `card` can be dragged at all, such as `false` for a draft not yet saved.
    fn can_drag(&self, _card: &Self::Card) -> bool {
        true
    }

    /// The cards a drag that starts on `card` carries, in the order a drop places them: the
    /// marked cards when `card` is one of them, else `card` alone.
    fn drag_set(&self, card: &Self::Card) -> Vec<Self::Card> {
        vec![card.clone()]
    }

    /// Whether `cards` may be dropped into the cell at `lane` and `column`. A refused cell
    /// opens no gap, draws no outline, shows a not-allowed cursor, and ignores the drop.
    fn can_drop(&self, _cards: &[Self::Card], _lane: usize, _column: usize) -> bool {
        true
    }

    /// Called at the start of each render, before anything else is read. A delegate whose
    /// cells follow live data settles them here, once per frame.
    fn before_render(&mut self, _cx: &mut Context<Board<Self>>) {}
}

/// What a [`Board`] reports to its subscribers.
#[derive(Clone, Debug, PartialEq)]
pub enum BoardEvent<C> {
    /// `cards`, from [`BoardDelegate::drag_set`], were dropped into the cell at `lane` and
    /// `column`, at `slot`.
    ///
    /// Slots count the cell's cards with the dropped ones taken out: slot `k` is before the
    /// `k`th card that remains, and the count of those is the end. A drop on a folded column or
    /// lane is at slot 0. A drop that would leave everything where it was is still reported;
    /// telling it apart is the delegate's business.
    Drop {
        cards: Vec<C>,
        lane: usize,
        column: usize,
        slot: usize,
    },
    /// `card`, at `ix` in the cell at `lane` and `column`, was clicked with `modifiers` held.
    Click {
        card: C,
        lane: usize,
        column: usize,
        ix: usize,
        modifiers: Modifiers,
    },
    /// `card`, at `ix` in the cell at `lane` and `column`, was right-clicked at `position`, in
    /// window coordinates.
    ContextMenu {
        card: C,
        lane: usize,
        column: usize,
        ix: usize,
        position: Point<Pixels>,
    },
}

/// Where a drag would land if it were dropped now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropTarget {
    pub lane: usize,
    pub column: usize,
    /// The slot, counted without the dragged cards, as [`BoardEvent::Drop`] reports it.
    pub slot: usize,
    /// Whether the cell opens a gap at the slot: `false` over a folded column or lane.
    pub gap: bool,
    /// The delegate's [`can_drop`](BoardDelegate::can_drop) for the cell.
    pub allowed: bool,
}

/// What the pointer is over: a cell and, unless the cell is folded, how far below its top.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hit {
    lane: usize,
    column: usize,
    y: Option<f32>,
}

/// A card being dragged: the payload gpui carries. It names the board, since gpui hands drag
/// moves to every listener of the payload's type.
#[derive(Clone)]
struct CardDrag<C> {
    board: EntityId,
    card: C,
}

/// The board's side of a drag in progress.
struct Drag<C> {
    cards: Vec<C>,
    set: HashSet<C>,
    target: Option<DropTarget>,
    /// The last cell asked about [`BoardDelegate::can_drop`], and its answer.
    asked: Option<((usize, usize), bool)>,
}

/// A card sliding to its place in a cell, eased out over [`SLIDE`].
#[derive(Clone, Copy, Debug)]
struct Slide {
    cell: (usize, usize),
    from: f32,
    to: f32,
    started: Instant,
}

impl Slide {
    fn at(&self, now: Instant) -> f32 {
        let t = (now.saturating_duration_since(self.started).as_secs_f32() / SLIDE.as_secs_f32())
            .min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        self.from + (self.to - self.from) * eased
    }
}

/// A caption over a run of columns, from the first column's left edge.
#[derive(Clone, Debug)]
struct Caption {
    left: f32,
    width: f32,
    text: SharedString,
}

/// The layout of the last render, which pointer arithmetic between renders reads.
#[derive(Clone, Debug)]
struct Layout {
    metrics: Metrics,
    columns: Columns,
    /// The caption row's height, zero when no column has a caption.
    caption: f32,
    captions: Vec<Caption>,
    /// How far the columns sit in from the board's left edge: a gutter with lanes, so the
    /// lanes' cards hold their cells with room to spare, and nothing without.
    inset: f32,
    /// `None` on a board without lanes.
    lanes: Option<Lanes>,
    lane_folded: Vec<bool>,
    /// The [`ui_scale`] laid out at.
    scale: f32,
}

/// A kanban board driven by a [`BoardDelegate`].
pub struct Board<D: BoardDelegate> {
    delegate: D,
    /// Sideways scrolling without lanes; both axes with them.
    scroll: ScrollHandle,
    /// Each column's own vertical scrolling, without lanes.
    column_scroll: Vec<ScrollHandle>,
    drag: Option<Drag<D::Card>>,
    /// Cancels the drag on escape, for as long as one is under way.
    escape: Option<Subscription>,
    edge_x: EdgeScroll,
    edge_y: EdgeScroll,
    /// A card to scroll into view at the next render, once the layout is known.
    reveal: Option<(usize, usize, usize)>,
    layout: Layout,
    /// Each card's slide to its place, as drawn this render.
    slides: HashMap<D::Card, Slide>,
    /// The slides of the last render, which this one continues. Only drawn cards are kept.
    drawn: HashMap<D::Card, Slide>,
}

impl<D: BoardDelegate> EventEmitter<BoardEvent<D::Card>> for Board<D> {}

impl<D: BoardDelegate> Board<D> {
    pub fn new(delegate: D) -> Self {
        Self {
            delegate,
            scroll: ScrollHandle::new(),
            column_scroll: Vec::new(),
            drag: None,
            escape: None,
            edge_x: EdgeScroll::new(Axis::Horizontal),
            edge_y: EdgeScroll::new(Axis::Vertical),
            reveal: None,
            slides: HashMap::new(),
            drawn: HashMap::new(),
            layout: Layout {
                metrics: Metrics::new(geometry::COLUMN_WIDTH, 0.0, 1.0),
                columns: Columns::default(),
                caption: 0.0,
                captions: Vec::new(),
                inset: 0.0,
                lanes: None,
                lane_folded: Vec::new(),
                scale: 1.0,
            },
        }
    }

    pub fn delegate(&self) -> &D {
        &self.delegate
    }

    pub fn delegate_mut(&mut self) -> &mut D {
        &mut self.delegate
    }

    /// The cards being dragged from this board, if a drag is under way.
    pub fn dragging(&self) -> Option<&[D::Card]> {
        self.drag.as_ref().map(|d| d.cards.as_slice())
    }

    /// Where the drag under way would land, as of the last render.
    pub fn drop_target(&self) -> Option<DropTarget> {
        self.drag.as_ref().and_then(|d| d.target)
    }

    /// Scrolls card `ix` of the cell at `lane` and `column` into view at the next render,
    /// moving as little as it can.
    pub fn reveal(&mut self, lane: usize, column: usize, ix: usize, cx: &mut Context<Self>) {
        self.reveal = Some((lane, column, ix));
        cx.notify();
    }

    /// Lays the board out from the delegate, at `scale`.
    fn layout(&self, scale: f32) -> Layout {
        let d = &self.delegate;
        let metrics = Metrics::new(
            f32::from(d.column_width()),
            f32::from(d.card_height()),
            scale,
        );
        let folded: Vec<bool> = (0..d.columns_count()).map(|c| d.column_folded(c)).collect();
        let lane_folded: Vec<bool> = (0..d.lanes_count()).map(|l| d.lane_folded(l)).collect();
        let lanes = (!lane_folded.is_empty()).then(|| {
            let heights = lane_folded
                .iter()
                .enumerate()
                .map(|(lane, &lane_folded)| {
                    if lane_folded {
                        return 0.0;
                    }
                    metrics.lane_height(folded.iter().enumerate().filter(|(_, f)| !**f).map(
                        |(column, _)| {
                            let prefix = f32::from(d.prefix_height(lane, column)) * scale;
                            (prefix, self.shown_len(lane, column))
                        },
                    ))
                })
                .collect();
            Lanes::new(heights, &metrics)
        });
        let space: Vec<f32> = (0..folded.len())
            .map(|c| f32::from(d.column_space(c)) * scale)
            .collect();
        let columns = Columns::new(folded, &space, &metrics);
        let mut captions: Vec<Caption> = columns
            .left
            .iter()
            .enumerate()
            .filter_map(|(c, &left)| {
                d.caption(c).map(|text| Caption {
                    left,
                    width: 0.0,
                    text,
                })
            })
            .collect();
        let ends: Vec<f32> = captions
            .iter()
            .skip(1)
            .map(|c| c.left)
            .chain([columns.total()])
            .collect();
        for (caption, end) in captions.iter_mut().zip(ends) {
            caption.width = end - caption.left;
        }
        let inset = if lanes.is_some() { metrics.gutter } else { 0.0 };
        Layout {
            caption: if captions.is_empty() {
                0.0
            } else {
                CAPTION_HEIGHT * scale
            },
            captions,
            columns,
            inset,
            metrics,
            lanes,
            lane_folded,
            scale,
        }
    }

    /// The scaled height of the prefix of the cell at `lane` and `column`.
    fn prefix(&self, lane: usize, column: usize) -> f32 {
        f32::from(self.delegate.prefix_height(lane, column)) * self.layout.scale
    }

    /// The cell under `pointer`, in window coordinates, by the last paint's scroll positions.
    fn hit(&self, pointer: Point<Pixels>) -> Option<Hit> {
        let bounds = self.scroll.bounds();
        if !bounds.contains(&pointer) {
            return None;
        }
        let offset = self.scroll.offset();
        let layout = &self.layout;
        let column = layout
            .columns
            .at(f32::from(pointer.x - bounds.origin.x - offset.x) - layout.inset)?;
        let column_folded = layout.columns.folded[column];
        match &layout.lanes {
            None => {
                let y = (!column_folded).then(|| {
                    let handle = &self.column_scroll[column];
                    f32::from(pointer.y - handle.bounds().origin.y - handle.offset().y)
                });
                Some(Hit { lane: 0, column, y })
            }
            Some(lanes) => {
                let y = f32::from(pointer.y - bounds.origin.y - offset.y);
                let lane = lanes.at(y)?;
                let folded = column_folded || layout.lane_folded[lane];
                Some(Hit {
                    lane,
                    column,
                    y: (!folded).then(|| y - lanes.cells_top(lane)),
                })
            }
        }
    }

    /// Where the drag under way would land at `pointer`.
    fn target(&mut self, pointer: Point<Pixels>) -> Option<DropTarget> {
        let hit = self.hit(pointer)?;
        let prefix = self.prefix(hit.lane, hit.column);
        let metrics = self.layout.metrics;
        let drag = self.drag.as_mut()?;
        // The dragged cards are lifted out of their cells, so the slot is read against the
        // others where they sit closed up. The gap a slot opens doesn't move the slots, so the
        // gap stays put under a still pointer.
        let (gap, slot) = match hit.y {
            None => (false, 0),
            Some(y) => {
                let cell = self.delegate.cell(hit.lane, hit.column);
                let rest = cell.iter().filter(|c| !drag.set.contains(c)).count();
                (
                    true,
                    geometry::slot_at(y - metrics.card_top(prefix, 0), rest, &metrics),
                )
            }
        };
        let key = (hit.lane, hit.column);
        let allowed = match drag.asked {
            Some((asked, allowed)) if asked == key => allowed,
            _ => {
                let allowed = self.delegate.can_drop(&drag.cards, hit.lane, hit.column);
                drag.asked = Some((key, allowed));
                allowed
            }
        };
        Some(DropTarget {
            lane: hit.lane,
            column: hit.column,
            slot,
            gap,
            allowed,
        })
    }

    /// Starts a drag from `card`, returning how many cards it carries.
    fn start_drag(&mut self, card: &D::Card, window: &Window, cx: &mut Context<Self>) -> usize {
        let cards = self.delegate.drag_set(card);
        let count = cards.len();
        self.drag = Some(Drag {
            set: cards.iter().cloned().collect(),
            cards,
            target: None,
            asked: None,
        });
        let board = cx.weak_entity();
        let home = window.window_handle();
        self.escape = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key != "escape" || window.window_handle() != home {
                return;
            }
            if cx.stop_active_drag(window) {
                board
                    .update(cx, |board, cx| {
                        board.end_drag();
                        cx.notify();
                    })
                    .ok();
                cx.stop_propagation();
            }
        }));
        cx.notify();
        count
    }

    fn end_drag(&mut self) {
        self.drag = None;
        self.edge_x.stop();
        self.edge_y.stop();
    }

    /// The drag was dropped on the board: reports it if the cell under the pointer takes it.
    fn drop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.target(window.mouse_position());
        let drag = self.drag.take();
        self.end_drag();
        cx.notify();
        let (Some(target), Some(drag)) = (target, drag) else {
            return;
        };
        if target.allowed {
            cx.emit(BoardEvent::Drop {
                cards: drag.cards,
                lane: target.lane,
                column: target.column,
                slot: target.slot,
            });
        }
    }

    /// Follows the drag for this frame: ends it if gpui has, scrolls near the edges and works
    /// out the drop target.
    fn follow_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_some() && !cx.has_active_drag() {
            self.end_drag();
        }
        if self.drag.is_none() {
            self.escape = None;
            return;
        }
        let pointer = window.mouse_position();
        let bounds = self.scroll.bounds();
        self.edge_x.scroll(&self.scroll, pointer, bounds, window);
        if self.layout.lanes.is_some() {
            self.edge_y.scroll(&self.scroll, pointer, bounds, window);
        } else {
            match self.hit(pointer) {
                Some(Hit {
                    column, y: Some(_), ..
                }) => {
                    let handle = self.column_scroll[column].clone();
                    self.edge_y
                        .scroll(&handle, pointer, handle.bounds(), window);
                }
                _ => self.edge_y.stop(),
            }
        }
        let target = self.target(pointer);
        if let Some(drag) = &mut self.drag {
            drag.target = target;
        }
    }

    /// Scrolls the card asked for by [`reveal`](Self::reveal) into view, once the viewports
    /// have been painted.
    fn apply_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((lane, column, ix)) = self.reveal else {
            return;
        };
        let layout = &self.layout;
        let bounds = self.scroll.bounds();
        if column >= layout.columns.len() || bounds.size.width <= px(0.0) {
            // Not painted yet: try again once it is.
            if column < layout.columns.len() {
                cx.on_next_frame(window, |_, _, cx| cx.notify());
            } else {
                self.reveal = None;
            }
            return;
        }
        self.reveal = None;
        let m = layout.metrics;
        let left = layout.inset + layout.columns.left[column];
        let right = left + layout.columns.width[column];
        let offset = self.scroll.offset();
        let x = geometry::reveal(
            f32::from(-offset.x),
            f32::from(bounds.size.width),
            left..right,
        );
        if layout.columns.folded[column] {
            self.scroll.set_offset(gpui::point(px(-x), offset.y));
            return;
        }
        let top = m.card_top(self.prefix(lane, column), ix);
        let card = top - m.gutter..top + m.card + m.gutter;
        match &layout.lanes {
            None => {
                self.scroll.set_offset(gpui::point(px(-x), offset.y));
                let handle = &self.column_scroll[column];
                let view = f32::from(handle.bounds().size.height);
                let y = geometry::reveal(f32::from(-handle.offset().y), view, card);
                handle.set_offset(gpui::point(handle.offset().x, px(-y)));
            }
            Some(lanes) => {
                if lane >= lanes.len() || layout.lane_folded[lane] {
                    return;
                }
                let base = lanes.cells_top(lane);
                let y = geometry::reveal(
                    f32::from(-offset.y),
                    f32::from(bounds.size.height),
                    base + card.start..base + card.end,
                );
                self.scroll.set_offset(gpui::point(px(-x), px(-y)));
            }
        }
    }

    /// Card `ix` of the cell at `lane` and `column`, drawn at `place` in its stack.
    fn render_card_at(
        &mut self,
        lane: usize,
        column: usize,
        (ix, place): (usize, usize),
        card: D::Card,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let m = self.layout.metrics;
        let to = m.card_top(self.prefix(lane, column), place);
        let top = self.slide(&card, (lane, column), to, window, cx);
        let draggable = self.delegate.can_drag(&card);
        let content = self.delegate.render_card(&card, window, cx);
        let (width, height) = (px(m.card_width()), px(m.card));
        let mut el = div()
            .id(ElementId::named_usize("board-card", ix))
            .absolute()
            .top(px(top))
            .left(px(m.gutter))
            .w(width)
            .h(height)
            .child(content)
            .on_click({
                let card = card.clone();
                cx.listener(move |_, event: &ClickEvent, _, cx| {
                    cx.emit(BoardEvent::Click {
                        card: card.clone(),
                        lane,
                        column,
                        ix,
                        modifiers: event.modifiers(),
                    });
                })
            })
            .on_mouse_down(MouseButton::Right, {
                let card = card.clone();
                cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(BoardEvent::ContextMenu {
                        card: card.clone(),
                        lane,
                        column,
                        ix,
                        position: event.position,
                    });
                })
            });
        if draggable {
            let board = cx.weak_entity();
            el = el.on_drag(
                CardDrag {
                    board: cx.entity_id(),
                    card,
                },
                move |drag: &CardDrag<D::Card>, _, window, cx| {
                    let count = board
                        .update(cx, |board, cx| board.start_drag(&drag.card, window, cx))
                        .unwrap_or(1);
                    cx.new(|_| CardPreview {
                        board: board.clone(),
                        card: drag.card.clone(),
                        count,
                        width,
                        height,
                    })
                },
            );
        }
        el.into_any_element()
    }

    /// The contents of the cell at `lane` and `column` whose places in `rows` are in view: its
    /// prefix and those cards, closed up around the dragged ones and opened at the drop slot.
    fn render_cell(
        &mut self,
        lane: usize,
        column: usize,
        rows: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let m = self.layout.metrics;
        let prefix = self.prefix(lane, column);
        let mut out = Vec::with_capacity(rows.len() + 2);
        if prefix > 0.0
            && let Some(el) = self.delegate.render_prefix(lane, column, window, cx)
        {
            out.push(
                div()
                    .absolute()
                    .top(px(m.gutter))
                    .left(px(m.gutter))
                    .w(px(m.card_width()))
                    .h(px(prefix))
                    .child(el)
                    .into_any_element(),
            );
        }
        let cards: Vec<(usize, usize, D::Card)> = self
            .arranged(lane, column)
            .into_iter()
            .filter(|(_, place)| rows.contains(place))
            .map(|(ix, place)| (ix, place, self.delegate.cell(lane, column)[ix].clone()))
            .collect();
        for (ix, place, card) in cards {
            out.push(self.render_card_at(lane, column, (ix, place), card, window, cx));
        }
        if self.drag.is_none()
            && self.layout.lanes.is_none()
            && let Some(action) = self.delegate.render_cell_action(lane, column, window, cx)
        {
            out.push(
                div()
                    .absolute()
                    .top(px(m.gutter + prefix + 4.0 * self.layout.scale))
                    .right(px(2.0 * m.gutter))
                    .invisible()
                    .group_hover(CELL_GROUP, |s| s.visible())
                    .child(action)
                    .into_any_element(),
            );
        }
        out
    }

    /// Where each card of the cell at `lane` and `column` is drawn: its index in the cell and
    /// its place in the stack. During a drag the dragged cards are lifted out, so the rest
    /// close up, and the cell under the pointer opens a gap at the drop slot.
    fn arranged(&self, lane: usize, column: usize) -> Vec<(usize, usize)> {
        let cell = self.delegate.cell(lane, column);
        let Some(drag) = &self.drag else {
            return (0..cell.len()).map(|ix| (ix, ix)).collect();
        };
        let gap = self
            .target_in(lane, column)
            .filter(|t| t.allowed && t.gap)
            .map(|t| t.slot);
        cell.iter()
            .enumerate()
            .filter(|(_, c)| !drag.set.contains(c))
            .enumerate()
            .map(|(place, (ix, _))| {
                (
                    ix,
                    if gap.is_some_and(|g| place >= g) {
                        place + 1
                    } else {
                        place
                    },
                )
            })
            .collect()
    }

    /// How many card places the cell at `lane` and `column` takes as drawn: its cards less the
    /// lifted ones, plus the gap.
    fn shown_len(&self, lane: usize, column: usize) -> usize {
        let cell = self.delegate.cell(lane, column);
        let Some(drag) = &self.drag else {
            return cell.len();
        };
        let rest = cell.iter().filter(|c| !drag.set.contains(c)).count();
        let gap = self
            .target_in(lane, column)
            .is_some_and(|t| t.allowed && t.gap);
        rest + usize::from(gap)
    }

    /// The top `card` is drawn at this frame, sliding to `to` from where it was drawn last.
    /// A card new to its cell, or under reduced motion, is drawn at `to` at once.
    fn slide(
        &mut self,
        card: &D::Card,
        cell: (usize, usize),
        to: f32,
        window: &mut Window,
        cx: &gpui::App,
    ) -> f32 {
        let now = Instant::now();
        let slide = match self.drawn.get(card) {
            Some(s) if s.cell == cell && s.to != to && crate::motion::enabled(cx) => Slide {
                cell,
                from: s.at(now),
                to,
                started: now,
            },
            Some(s) if s.cell == cell && s.to == to => *s,
            _ => Slide {
                cell,
                from: to,
                to,
                started: now,
            },
        };
        let top = slide.at(now);
        if top != to {
            window.request_animation_frame();
        }
        self.slides.insert(card.clone(), slide);
        top
    }

    /// The drop target, if it is in the cell at `lane` and `column`.
    fn target_in(&self, lane: usize, column: usize) -> Option<DropTarget> {
        self.drop_target()
            .filter(|t| t.lane == lane && t.column == column)
    }

    /// Whether the cell at `lane` and `column` is a drop target that takes the drag, and so is
    /// outlined.
    fn outlined(&self, lane: usize, column: usize) -> bool {
        self.target_in(lane, column).is_some_and(|t| t.allowed)
    }

    /// The caption row, its runs `left` pixels in from its own left edge, or `None` when no
    /// column has a caption.
    fn render_captions(&self, left: f32, cx: &gpui::App) -> Option<AnyElement> {
        let layout = &self.layout;
        if layout.captions.is_empty() {
            return None;
        }
        let theme = theme(cx);
        let mut runs = div()
            .absolute()
            .top_0()
            .left(px(left))
            .h_full()
            .w(px(layout.columns.total()));
        for caption in &layout.captions {
            runs = runs.child(
                div()
                    .absolute()
                    .left(px(caption.left))
                    .w(px(caption.width))
                    .h_full()
                    .flex()
                    .items_end()
                    .px(px(2.0 * layout.metrics.gutter))
                    .pb(ui_px(2.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(ui_px(11.0))
                    .text_color(theme.text_tertiary)
                    .child(caption.text.clone()),
            );
        }
        Some(
            div()
                .relative()
                .flex_none()
                .w_full()
                .h(px(layout.caption))
                .overflow_hidden()
                .child(runs)
                .into_any_element(),
        )
    }

    /// A board without lanes: columns side by side, each scrolling on its own under its header.
    fn render_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let m = self.layout.metrics;
        let columns = self.layout.columns.clone();
        let viewport = self.scroll.bounds();
        let fallback = window.viewport_size();
        let scroll_x = f32::from(-self.scroll.offset().x);
        let view_w = match f32::from(viewport.size.width) {
            w if w > 0.0 => w,
            _ => f32::from(fallback.width),
        };
        let visible = columns.visible(scroll_x - OVERDRAW, scroll_x + view_w + OVERDRAW);
        let mut row = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w(px(columns.total()));
        for column in 0..columns.len() {
            let width = px(columns.width[column]);
            let space = px(columns.space_before(column));
            let outline = self.outlined(0, column).then(|| drop_outline(&theme));
            if columns.folded[column] {
                let rail = self.delegate.render_header(column, true, window, cx);
                row = row.child(
                    div()
                        .flex_none()
                        .ml(space)
                        .w(width)
                        .h_full()
                        .px(px(m.gutter))
                        .relative()
                        .child(rail)
                        .children(outline),
                );
                continue;
            }
            let header = self.delegate.render_header(column, false, window, cx);
            let handle = self.column_scroll[column].clone();
            let len = self.shown_len(0, column);
            let prefix = self.prefix(0, column);
            let view_h = match f32::from(handle.bounds().size.height) {
                h if h > 0.0 => h,
                _ => f32::from(fallback.height),
            };
            let scroll_y = f32::from(-handle.offset().y);
            let rows = if visible.contains(&column) {
                geometry::visible_cards(
                    m.card_top(prefix, 0),
                    len,
                    m.pitch(),
                    scroll_y - OVERDRAW..scroll_y + view_h + OVERDRAW,
                )
            } else {
                0..0
            };
            let cell = self.render_cell(0, column, rows, window, cx);
            let body = div()
                .id(ElementId::named_usize("board-column", column))
                .relative()
                .group(CELL_GROUP)
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&handle)
                .child(div().w_full().h(px(m.cell_height(prefix, len))))
                .children(cell);
            row = row.child(
                div()
                    .flex_none()
                    .ml(space)
                    .flex()
                    .flex_col()
                    .relative()
                    .w(width)
                    .h_full()
                    // Behind the body rather than in it, so it stays put as the body scrolls.
                    .children(outline.map(|o| o.top(px(m.header))))
                    .child(div().flex_none().h(px(m.header)).w_full().child(header))
                    .child(body),
            );
        }
        let mut scroller = div()
            .id("board-scroll")
            .size_full()
            .overflow_x_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h_full()
                    .w(px(columns.total()))
                    .children(self.render_captions(0.0, cx))
                    .child(row),
            );
        scroller.style().restrict_scroll_to_axis = Some(true);
        scroller.into_any_element()
    }

    /// A board with lanes: one viewport scrolling both ways, the column headers held at its
    /// top and the lanes' bands at its left.
    ///
    /// Each lane is a card holding its band and its row of cells, a gap from the next. A folded
    /// column's rail is drawn once, in the header row, and each lane shows the column as a
    /// plain strip, so nothing runs across the lanes' cards.
    fn render_lanes(
        &mut self,
        lanes: &Lanes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx);
        let m = self.layout.metrics;
        let inset = self.layout.inset;
        let columns = self.layout.columns.clone();
        let viewport = self.scroll.bounds();
        let fallback = window.viewport_size();
        let offset = self.scroll.offset();
        let (scroll_x, scroll_y) = (f32::from(-offset.x), f32::from(-offset.y));
        let view_w = match f32::from(viewport.size.width) {
            w if w > 0.0 => w,
            _ => f32::from(fallback.width),
        };
        let view_h = match f32::from(viewport.size.height) {
            h if h > 0.0 => h,
            _ => f32::from(fallback.height),
        };
        let visible_columns = columns.visible(
            scroll_x - inset - OVERDRAW,
            scroll_x - inset + view_w + OVERDRAW,
        );
        let visible_lanes = lanes.visible(scroll_y - OVERDRAW, scroll_y + view_h + OVERDRAW);
        let width = columns.total() + 2.0 * inset;

        // The headers sit outside the viewport, moved sideways with it. Folded columns' rails
        // are here too, a header tall.
        let mut headers = div()
            .absolute()
            .top_0()
            .left(px(inset - scroll_x))
            .h_full()
            .w(px(columns.total()))
            .flex()
            .flex_row();
        for column in 0..columns.len() {
            let header = self
                .delegate
                .render_header(column, columns.folded[column], window, cx);
            headers = headers.child(
                div()
                    .flex_none()
                    .ml(px(columns.space_before(column)))
                    .w(px(columns.width[column]))
                    .h_full()
                    .when(columns.folded[column], |d| d.px(px(m.gutter)))
                    .child(header),
            );
        }

        let mut body = div().relative().w(px(width)).h(px(lanes.total()));
        for lane in visible_lanes {
            let cells_top = lanes.cells_top(lane);
            let folded = self.layout.lane_folded[lane];
            let card_outline = folded
                && self
                    .drop_target()
                    .is_some_and(|t| t.lane == lane && t.allowed);
            body = body.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(lanes.top[lane]))
                    .w(px(width))
                    .h(px(lanes.height(lane)))
                    .rounded(ui_px(CARD_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(Theme::dim(theme.bg_elevated, LANE_ALPHA))
                    .children(card_outline.then(|| drop_outline(&theme))),
            );
            if !folded {
                for column in visible_columns.clone() {
                    let left = inset + columns.left[column];
                    let outline = self.outlined(lane, column).then(|| drop_outline(&theme));
                    if columns.folded[column] {
                        // A plain strip under the rail: the column's name is in the header row.
                        body = body.child(
                            div()
                                .absolute()
                                .left(px(left + m.gutter))
                                .top(px(cells_top + m.gutter))
                                .w(px(columns.width[column] - 2.0 * m.gutter))
                                .h(px((lanes.cells[lane] - 2.0 * m.gutter).max(0.0)))
                                .rounded(ui_px(CARD_RADIUS))
                                .bg(Theme::dim(theme.bg_secondary, FOLDED_STRIP_ALPHA))
                                .children(outline),
                        );
                        continue;
                    }
                    let len = self.shown_len(lane, column);
                    let prefix = self.prefix(lane, column);
                    let first = cells_top + m.card_top(prefix, 0);
                    let rows = geometry::visible_cards(
                        first,
                        len,
                        m.pitch(),
                        scroll_y - OVERDRAW..scroll_y + view_h + OVERDRAW,
                    );
                    let cell = self.render_cell(lane, column, rows, window, cx);
                    body = body.child(
                        div()
                            .id(ElementId::named_usize(
                                "board-cell",
                                lane * columns.len() + column,
                            ))
                            .group(CELL_GROUP)
                            .absolute()
                            .left(px(left))
                            .top(px(cells_top))
                            .w(px(columns.width[column]))
                            .h(px(lanes.cells[lane]))
                            .children(outline)
                            .children(cell),
                    );
                }
            }
            // The band's content holds to the viewport's left edge, within the lane's card.
            let band = self.delegate.render_lane(lane, window, cx);
            body = body.child(
                div()
                    .absolute()
                    .left(px(scroll_x))
                    .top(px(lanes.top[lane]))
                    .w(px(view_w.min(width - scroll_x).max(0.0)))
                    .h(px(lanes.band))
                    .child(band),
            );
            // Each column's action, in line with the band and above it.
            if !folded && self.drag.is_none() {
                for column in visible_columns.clone() {
                    if columns.folded[column] {
                        continue;
                    }
                    let Some(action) = self.delegate.render_cell_action(lane, column, window, cx)
                    else {
                        continue;
                    };
                    body = body.child(
                        div()
                            .absolute()
                            .left(px(inset + columns.left[column]))
                            .top(px(lanes.top[lane]))
                            .w(px(columns.width[column]))
                            .h(px(lanes.band))
                            .flex()
                            .items_center()
                            .justify_end()
                            .pr(px(2.0 * m.gutter))
                            .child(action),
                    );
                }
            }
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .children(self.render_captions(inset - scroll_x, cx))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(m.header))
                    .overflow_hidden()
                    .child(headers),
            )
            .child(
                div()
                    .id("board-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .into_any_element()
    }
}

impl<D: BoardDelegate> Render for Board<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.delegate.before_render(cx);
        self.layout = self.layout(ui_scale(window));
        self.drawn = std::mem::take(&mut self.slides);
        let columns = self.layout.columns.len();
        self.column_scroll.resize_with(columns, ScrollHandle::new);
        self.apply_reveal(window, cx);
        self.follow_drag(window, cx);

        let theme = theme(cx);
        let board = cx.entity_id();
        let refused = self.drop_target().is_some_and(|t| !t.allowed);
        let content = match self.layout.lanes.clone() {
            None => self.render_columns(window, cx),
            Some(lanes) => self.render_lanes(&lanes, window, cx),
        };
        div()
            .id("board")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.bg_primary)
            .on_drag_move(
                cx.listener(move |_, event: &DragMoveEvent<CardDrag<D::Card>>, _, cx| {
                    if event.drag(cx).board == board {
                        cx.notify();
                    }
                }),
            )
            .can_drop(move |drag, _, _| {
                drag.downcast_ref::<CardDrag<D::Card>>()
                    .is_some_and(|drag| drag.board == board)
            })
            .on_drop(cx.listener(|this, _: &CardDrag<D::Card>, window, cx| {
                this.drop(window, cx);
            }))
            .child(content)
            .when(refused, |d| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        |_, _, window, _| {
                            window.set_window_cursor_style(CursorStyle::OperationNotAllowed)
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
    }
}

/// What follows the pointer during a drag: the card it started on and, when it carries several,
/// a stack behind it and their count.
struct CardPreview<D: BoardDelegate> {
    board: WeakEntity<Board<D>>,
    card: D::Card,
    count: usize,
    width: Pixels,
    height: Pixels,
}

impl<D: BoardDelegate> Render for CardPreview<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let card = &self.card;
        let content = self
            .board
            .update(cx, |board, cx| board.delegate.render_card(card, window, cx))
            .ok();
        let several = self.count > 1;
        div()
            // Drawn as its own root, the preview inherits nothing: without the app's font it
            // falls back to the platform default, which the web doesn't have.
            .font_family(font_family(cx))
            .text_size(ui_px(12.0))
            .text_color(theme.text_primary)
            .relative()
            .w(self.width)
            .h(self.height)
            .when(several, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(ui_px(4.0))
                        .left(ui_px(4.0))
                        .w(self.width)
                        .h(self.height)
                        .rounded(ui_px(CARD_RADIUS))
                        .border_1()
                        .border_color(theme.border_primary)
                        .bg(theme.surface_bg()),
                )
            })
            .child(div().relative().size_full().children(content))
            .when(several, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(ui_px(-8.0))
                        .right(ui_px(-8.0))
                        .h(ui_px(20.0))
                        .min_w(ui_px(20.0))
                        .px(ui_px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(ui_px(CONTROL_RADIUS))
                        .bg(theme.control_active)
                        .text_color(theme.bg_primary)
                        .text_size(ui_px(11.0))
                        .child(self.count.to_string()),
                )
            })
    }
}

/// The outline over a cell that would take the drag, filling its parent: a hairline in the
/// theme's [`drop_outline`](Theme::drop_outline) round a faint fill, at a card's radius.
fn drop_outline(theme: &Theme) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(ui_px(CARD_RADIUS))
        .border_1()
        .border_color(theme.drop_outline())
        .bg(theme.drop_fill())
}
