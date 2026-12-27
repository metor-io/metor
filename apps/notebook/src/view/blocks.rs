//! Selects, moves, deletes and brings back blocks.
//!
//! A drag works as panel's: a gap opens where the blocks would land, judged by where everything
//! was when the drag began, so that opening it can't move the target from under the pointer.

use std::cell::RefCell;

use gpui::{Axis, KeyDownEvent, Modifiers, Subscription};
use metor_gpui::Fade;
use metor_gpui::drag::EdgeScroll;

use super::*;
use crate::document::{Landing, Layout};

const GAP: f32 = 10.0;
/// How tall the gap for a row opens.
const ROW_GAP: f32 = 56.0;
const OPENING: Duration = Duration::from_millis(120);
/// How much of a block's height, at most, takes a drop above or below it.
const EDGE: f32 = 80.0;
/// How visible a block is while it is dragged.
const LIFTED: f32 = 0.4;

/// What undoing or redoing a change to the blocks goes back to.
struct Step {
    rows: Layout,
    /// Cells of `rows` that are not in the document.
    gone: Vec<Cell>,
}

/// What gpui carries during a drag: the block it started on.
pub(super) struct BlockDrag(CellId);

struct Drag {
    cells: Vec<CellId>,
    /// Where each row's cells were when it began, from the top of the page.
    regions: Vec<Vec<(CellId, Bounds<Pixels>)>>,
    target: Option<Landing>,
}

struct Gap {
    at: Landing,
    fade: Fade,
}

/// A gap to draw: how far open it is, and whether a drop would fill it.
pub(super) struct Opening {
    at: Landing,
    open: f32,
    lands: bool,
}

pub(super) struct Blocks {
    selected: Vec<CellId>,
    /// The ends of a selection of several: where it began, and the one that moves.
    anchor: Option<CellId>,
    head: Option<CellId>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Where each block was last drawn, in the window.
    bounds: Rc<RefCell<HashMap<CellId, Bounds<Pixels>>>>,
    drag: Option<Drag>,
    gaps: Vec<Gap>,
    edge: EdgeScroll,
    /// Lets Escape end a drag.
    escape: Option<Subscription>,
}

impl Default for Blocks {
    fn default() -> Self {
        Self {
            selected: Vec::new(),
            anchor: None,
            head: None,
            undo: Vec::new(),
            redo: Vec::new(),
            bounds: Rc::default(),
            drag: None,
            gaps: Vec::new(),
            edge: EdgeScroll::new(Axis::Vertical),
            escape: None,
        }
    }
}

impl Blocks {
    pub fn is_selected(&self, id: CellId) -> bool {
        self.selected.contains(&id)
    }

    pub fn deselect(&mut self) {
        self.selected.clear();
        (self.anchor, self.head) = (None, None);
    }

    /// The deleted cells that undoing or redoing would bring back.
    pub fn gone(&mut self) -> impl Iterator<Item = &mut Cell> {
        let steps = self.undo.iter_mut().chain(&mut self.redo);
        steps.flat_map(|step| &mut step.gone)
    }

    fn select(&mut self, id: CellId) {
        self.selected = vec![id];
        (self.anchor, self.head) = (Some(id), Some(id));
    }

    fn end_drag(&mut self) {
        self.drag = None;
        self.edge.stop();
    }
}

/// Where blocks dropped at `at` would go among `regions`.
fn landing(regions: &[Vec<(CellId, Bounds<Pixels>)>], at: Point<Pixels>) -> Option<Landing> {
    let top =
        |row: &[(CellId, Bounds<Pixels>)]| row.iter().map(|(_, b)| b.top()).reduce(Pixels::min);
    let bottom =
        |row: &[(CellId, Bounds<Pixels>)]| row.iter().map(|(_, b)| b.bottom()).reduce(Pixels::max);
    let first = |row: Option<&Vec<(CellId, Bounds<Pixels>)>>| row?.first().map(|(id, _)| *id);
    let below = |row: &Vec<_>| bottom(row).is_some_and(|bottom| at.y < bottom + px(GAP / 2.0));
    let Some(ix) = regions.iter().position(below) else {
        return (!regions.is_empty()).then_some(Landing::Row(None));
    };
    let row = &regions[ix];
    let (top, bottom) = (top(row)?, bottom(row)?);
    let edge = ((bottom - top) * 0.25).min(px(EDGE));
    let above = Landing::Row(first(Some(row)));
    let under = Landing::Row(first(regions.get(ix + 1)));
    if at.y < top + edge {
        return Some(above);
    }
    if at.y > bottom - edge {
        return Some(under);
    }
    let column = row
        .iter()
        .position(|(_, b)| b.left() <= at.x && at.x <= b.right());
    if let Some(column) = column {
        let (id, bounds) = row[column];
        let across = (at.x - bounds.left()) / bounds.size.width;
        let start = first(Some(row))?;
        if across < 0.25 {
            let before = Some(id);
            return Some(Landing::Beside { row: start, before });
        }
        if across > 0.75 {
            let before = row.get(column + 1).map(|(id, _)| *id);
            return Some(Landing::Beside { row: start, before });
        }
    }
    let upper = at.y < (top + bottom) / 2.0;
    Some(if upper { above } else { under })
}

/// What follows the pointer: the block's heading, and how many go with it.
struct Ghost {
    title: SharedString,
    count: usize,
}

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let card = || {
            div()
                .w(px(240.0))
                .h(px(HEADER_HEIGHT))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme.border_primary)
                .bg(theme.surface_bg())
        };
        let several = self.count > 1;
        div()
            // It is drawn on its own, so nothing sets its font but itself.
            .font_family(metor_gpui::font_family(cx))
            .text_size(px(TEXT))
            .text_color(theme.text_primary)
            .relative()
            .when(several, |ghost| {
                ghost.child(card().absolute().top(px(4.0)).left(px(4.0)))
            })
            .child(
                card()
                    .relative()
                    .flex()
                    .items_center()
                    .px(px(CELL_PAD_X))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(self.title.clone()),
                    )
                    .when(several, |card| card.child(self.count.to_string())),
            )
    }
}

impl NotebookView {
    /// The selected blocks, in the notebook's order.
    fn selection(&self) -> Vec<CellId> {
        let cells = self.document.cells().iter().map(|cell| cell.id);
        cells.filter(|id| self.blocks.is_selected(*id)).collect()
    }

    /// Selects a block as a click with `mods` does.
    fn select(&mut self, id: CellId, mods: Modifiers, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(cx);
        self.focus.focus(window, cx);
        let blocks = &mut self.blocks;
        if mods.shift
            && let Some(anchor) = blocks.anchor
        {
            self.select_to(anchor, id);
        } else if metor_gpui::primary_modifier(&mods) {
            match blocks.selected.iter().position(|other| *other == id) {
                Some(ix) => drop(blocks.selected.remove(ix)),
                None => blocks.selected.push(id),
            }
            (blocks.anchor, blocks.head) = (Some(id), Some(id));
        } else {
            blocks.select(id);
        }
        cx.notify();
    }

    fn select_to(&mut self, anchor: CellId, head: CellId) {
        let (Some(a), Some(b)) = (self.document.position(anchor), self.document.position(head))
        else {
            return self.blocks.select(head);
        };
        let cells = &self.document.cells()[a.min(b)..=a.max(b)];
        self.blocks.selected = cells.iter().map(|cell| cell.id).collect();
        (self.blocks.anchor, self.blocks.head) = (Some(anchor), Some(head));
    }

    /// Stops typing and selects the block typed in.
    pub(super) fn leave_selecting(&mut self, cx: &mut Context<Self>) {
        let id = self.active;
        self.leave(cx);
        if let Some(id) = id {
            self.blocks.select(id);
        }
    }

    /// Takes a key while nothing is being typed. Returns whether it was for the blocks.
    pub(super) fn block_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = &event.keystroke.modifiers;
        let primary = metor_gpui::primary_modifier(mods);
        let selected = self.selection();
        match event.keystroke.key.as_str() {
            "z" if primary => self.step_blocks(!mods.shift, cx),
            key @ ("up" | "down") if mods.alt && !primary => {
                self.move_blocks(&selected, key == "down", cx);
                self.reveal(window, cx);
            }
            key @ ("up" | "down") if !primary => {
                let cells = self.document.cells();
                let head = self.blocks.head.and_then(|id| self.document.position(id));
                let to = match (head, key) {
                    (None, "down") => 0,
                    (None, _) => cells.len().saturating_sub(1),
                    (Some(ix), "down") => (ix + 1).min(cells.len().saturating_sub(1)),
                    (Some(ix), _) => ix.saturating_sub(1),
                };
                let Some(to) = cells.get(to).map(|cell| cell.id) else {
                    return false;
                };
                match self.blocks.anchor.filter(|_| mods.shift) {
                    Some(anchor) => self.select_to(anchor, to),
                    None => self.blocks.select(to),
                }
                self.reveal(window, cx);
            }
            _ if selected.is_empty() => return false,
            "backspace" if primary => self.delete_blocks(&selected, cx),
            "escape" => self.blocks.deselect(),
            "enter" if primary || mods.shift => {
                selected.into_iter().for_each(|id| self.commit(id, cx));
            }
            "enter" => {
                let id = self.blocks.head.unwrap_or(selected[0]);
                match self.document.cell(id).and_then(|cell| cell.content.text()) {
                    Some(text) => self.activate(id, text.len(), window, cx),
                    None => return false,
                }
            }
            _ => return false,
        }
        true
    }

    /// Scrolls the page to the selection once the next frame has laid it out.
    fn reveal(&self, window: &mut Window, cx: &Context<Self>) {
        cx.on_next_frame(window, |view, _, cx| {
            let head = view.blocks.head;
            let Some(block) = head.and_then(|id| view.blocks.bounds.borrow().get(&id).copied())
            else {
                return;
            };
            let page = view.scroll.bounds();
            let margin = px(GAP * 2.0);
            let above = page.top() + margin - block.top();
            // The top of one that is taller than the page matters more.
            let below = (block.bottom() + margin - page.bottom()).min(-above);
            if above > px(0.0) {
                scroll_by(&view.scroll, above);
            } else if below > px(0.0) {
                scroll_by(&view.scroll, -below);
            } else {
                return;
            }
            cx.notify();
        });
    }

    pub(super) fn delete_blocks(&mut self, ids: &[CellId], cx: &mut Context<Self>) {
        let cells = self.document.cells();
        let last = cells.iter().rposition(|cell| ids.contains(&cell.id));
        let left = |cell: &&Cell| !ids.contains(&cell.id);
        let (before, after) = cells.split_at(last.map_or(0, |ix| ix + 1));
        let next = after
            .iter()
            .find(left)
            .or_else(|| before.iter().rfind(left));
        let next = next.map(|cell| cell.id);
        let mut rows = self.document.layout();
        rows.iter_mut()
            .for_each(|row| row.retain(|id| !ids.contains(id)));
        self.change(rows, Vec::new(), cx);
        match next {
            Some(next) => self.blocks.select(next),
            None => self.blocks.deselect(),
        }
    }

    /// Moves blocks past the row above or below them, or out of a row they share.
    pub(super) fn move_blocks(&mut self, ids: &[CellId], down: bool, cx: &mut Context<Self>) {
        let rows = self.document.layout();
        let has = |row: &Vec<CellId>| row.iter().any(|id| ids.contains(id));
        let whole = |row: &Vec<CellId>| row.iter().all(|id| ids.contains(id));
        let ends = (rows.iter().position(has), rows.iter().rposition(has));
        let (Some(first), Some(last)) = ends else {
            return;
        };
        let to = match down {
            true => last + 1 + usize::from(whole(&rows[last])),
            false => first.saturating_sub(usize::from(whole(&rows[first]))),
        };
        let to = Landing::Row(rows.get(to).map(|row| row[0]));
        let rows = self.document.moved(ids, to);
        self.change(rows, Vec::new(), cx);
    }

    /// Adds a cell on a row of its own, under the one that has `after`, or first.
    pub(super) fn add_below(&mut self, after: Option<CellId>, cell: Cell, cx: &mut Context<Self>) {
        let mut rows = self.document.layout();
        let row = after.and_then(|id| rows.iter().position(|row| row.contains(&id)));
        rows.insert(row.map_or(0, |ix| ix + 1), vec![cell.id]);
        self.change(rows, vec![cell], cx);
    }

    /// Gives the blocks the layout `rows`, with `new` among them, so that it can be undone.
    fn change(&mut self, rows: Layout, new: Vec<Cell>, cx: &mut Context<Self>) {
        if rows
            .iter()
            .filter(|row| !row.is_empty())
            .eq(&self.document.layout())
        {
            return;
        }
        let step = self.restructure(Step { rows, gone: new }, cx);
        self.blocks.undo.push(step);
        self.blocks.redo.clear();
    }

    /// Undoes the last change to the blocks, or does it again.
    fn step_blocks(&mut self, back: bool, cx: &mut Context<Self>) {
        let blocks = &mut self.blocks;
        let from = if back {
            &mut blocks.undo
        } else {
            &mut blocks.redo
        };
        let Some(step) = from.pop() else { return };
        let returned: Vec<CellId> = step.gone.iter().map(|cell| cell.id).collect();
        let step = self.restructure(step, cx);
        let blocks = &mut self.blocks;
        let to = if back {
            &mut blocks.redo
        } else {
            &mut blocks.undo
        };
        to.push(step);
        if let (Some(first), Some(last)) = (returned.first(), returned.last()) {
            blocks.selected.clone_from(&returned);
            (blocks.anchor, blocks.head) = (Some(*first), Some(*last));
        }
    }

    /// Changes the document to `step`, and what depends on it. Returns the step back.
    fn restructure(&mut self, step: Step, cx: &mut Context<Self>) -> Step {
        // A view that goes keeps the settings it had.
        self.read_panels(cx);
        let rows = self.document.layout();
        let mut gone = Vec::new();
        let mut affected = Vec::new();
        for edit in self.document.arrange(&step.rows, &step.gone) {
            match edit {
                Edit::Insert { after, cell } => {
                    affected.push(cell.id);
                    self.insert(after, cell, cx);
                    affected.extend(
                        affected
                            .last()
                            .map(|id| self.users(*id))
                            .unwrap_or_default(),
                    );
                }
                Edit::Remove { id } => {
                    affected.extend(self.users(id));
                    gone.extend(self.document.cell(id).cloned());
                    self.forget(id);
                }
                edit => self.document.apply(edit),
            }
        }
        affected.retain(|id| self.document.cell(*id).is_some());
        let cells = &self.cells;
        self.blocks.selected.retain(|id| cells.contains_key(id));
        self.check(cx);
        self.settle(affected, cx);
        self.run_python(true, cx);
        cx.notify();
        Step { rows, gone }
    }

    /// Takes a cell out of the document and the view.
    fn forget(&mut self, id: CellId) {
        self.document.apply(Edit::Remove { id });
        self.cells.remove(&id);
        self.blocks.bounds.borrow_mut().remove(&id);
        if self.active == Some(id) {
            self.active = None;
        }
        if matches!(self.naming, Some((Named::Result(named), _)) if named == id) {
            self.naming = None;
        }
    }

    fn start_drag(&mut self, id: CellId, window: &Window, cx: &mut Context<Self>) -> usize {
        self.leave(cx);
        if !self.blocks.is_selected(id) {
            self.blocks.select(id);
        }
        let cells = self.selection();
        let count = cells.len();
        let up = self.scroll.offset().y;
        let bounds = self.blocks.bounds.borrow();
        let rows = self.document.layout().into_iter().map(|row| {
            let row = row.into_iter().filter_map(|id| {
                let mut bounds = *bounds.get(&id)?;
                bounds.origin.y -= up;
                Some((id, bounds))
            });
            row.collect::<Vec<_>>()
        });
        let regions = rows.filter(|row| !row.is_empty()).collect();
        drop(bounds);
        self.blocks.drag = Some(Drag {
            cells,
            regions,
            target: None,
        });
        let view = cx.weak_entity();
        let home = window.window_handle();
        self.blocks.escape = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key != "escape" || window.window_handle() != home {
                return;
            }
            if cx.stop_active_drag(window) {
                let _ = view.update(cx, |view, cx| {
                    view.blocks.end_drag();
                    cx.notify();
                });
                cx.stop_propagation();
            }
        }));
        cx.notify();
        count
    }

    /// Where the drag would land now. `None` where nothing would change.
    fn target(&self, pointer: Point<Pixels>) -> Option<Landing> {
        let drag = self.blocks.drag.as_ref()?;
        let at = point(pointer.x, pointer.y - self.scroll.offset().y);
        let to = landing(&drag.regions, at)?;
        (self.document.moved(&drag.cells, to) != self.document.layout()).then_some(to)
    }

    pub(super) fn drop_blocks(&mut self, window: &Window, cx: &mut Context<Self>) {
        let target = self.target(window.mouse_position());
        let drag = self.blocks.drag.take();
        self.blocks.end_drag();
        // The blocks take the gap's place.
        self.blocks.gaps.clear();
        if let (Some(target), Some(drag)) = (target, drag) {
            let rows = self.document.moved(&drag.cells, target);
            self.change(rows, Vec::new(), cx);
        }
        cx.notify();
    }

    /// Follows the drag for this frame, and returns the gaps to draw.
    pub(super) fn follow_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Opening> {
        if !cx.has_active_drag() {
            self.blocks.end_drag();
            self.blocks.escape = None;
        }
        let pointer = window.mouse_position();
        if self.blocks.drag.is_some() {
            let page = self.scroll.bounds();
            self.blocks.edge.scroll(&self.scroll, pointer, page, window);
        }
        let target = self.target(pointer);
        let blocks = &mut self.blocks;
        let before = blocks
            .drag
            .as_mut()
            .and_then(|drag| std::mem::replace(&mut drag.target, target));
        if before != target || blocks.drag.is_none() {
            for gap in &mut blocks.gaps {
                if Some(gap.at) == target {
                    gap.fade.enter(OPENING);
                } else if Some(gap.at) == before || blocks.drag.is_none() {
                    gap.fade.exit(OPENING);
                }
            }
            if let Some(at) = target
                && !blocks.gaps.iter().any(|gap| gap.at == at)
            {
                let fade = Fade::entrance(OPENING);
                blocks.gaps.push(Gap { at, fade });
            }
        }
        let mut openings = Vec::new();
        blocks.gaps.retain_mut(|gap| {
            let open = gap.fade.opacity(window, cx);
            let lands = Some(gap.at) == target;
            let at = gap.at;
            openings.push(Opening { at, open, lands });
            open > 0.0 || lands
        });
        openings
    }

    /// The rows of the page, with the gaps a drag opens.
    pub(super) fn render_rows(
        &self,
        openings: &[Opening],
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let gap = |at: Landing| openings.iter().find(|gap| gap.at == at);
        let card = |gap: &Opening| {
            div().rounded(px(6.0)).when(gap.lands, |card| {
                card.border_1()
                    .border_color(theme.drop_outline())
                    .bg(theme.drop_fill())
            })
        };
        // The space around a gap opens with it.
        let space = |gap: &Opening| px(GAP * (gap.open - 1.0));
        let mut rows = Vec::new();
        for ids in self.document.layout() {
            let first = ids[0];
            let row_gap = |gap: &Opening| card(gap).flex_none().h(px(ROW_GAP * gap.open));
            if let Some(gap) = gap(Landing::Row(Some(first))) {
                rows.push(row_gap(gap).mb(space(gap)).into_any_element());
            }
            let mut row = div().flex().flex_none().items_start().gap(px(GAP));
            let side_gap = |gap: &Opening| {
                let mut side = card(gap).self_stretch().min_w_0();
                let style = side.style();
                style.flex_grow = Some(gap.open);
                style.flex_shrink = Some(1.0);
                style.flex_basis = Some(px(0.0).into());
                side
            };
            for id in ids {
                let before = Some(id);
                if let Some(gap) = gap(Landing::Beside { row: first, before }) {
                    row = row.child(side_gap(gap).mr(space(gap)));
                }
                if let Some(cell) = self.document.cell(id) {
                    row = row.child(self.render_cell(cell, theme, window, cx));
                }
            }
            let last = Landing::Beside {
                row: first,
                before: None,
            };
            if let Some(gap) = gap(last) {
                row = row.child(side_gap(gap).ml(space(gap)));
            }
            rows.push(row.into_any_element());
        }
        if let Some(gap) = gap(Landing::Row(None)) {
            let end = card(gap).flex_none().h(px(ROW_GAP * gap.open));
            rows.push(end.mt(space(gap)).into_any_element());
        }
        rows
    }

    /// Makes a block's header select it when clicked, and drag it.
    pub(super) fn handle(
        &self,
        id: CellId,
        title: SharedString,
        head: gpui::Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        head.id(("head", id.as_u64()))
            .cursor_grab()
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    view.select(id, event.modifiers(), window, cx);
                }),
            )
            .on_drag(BlockDrag(id), move |drag, _, window, cx| {
                let count = view.update(cx, |view, cx| view.start_drag(drag.0, window, cx));
                let (title, count) = (title.clone(), count.unwrap_or(1));
                cx.new(|_| Ghost { title, count })
            })
            .into_any_element()
    }

    /// Notes where a block is drawn.
    pub(super) fn measure_block(&self, id: CellId) -> impl IntoElement + use<> {
        let all = self.blocks.bounds.clone();
        canvas(
            move |bounds, _, _| {
                all.borrow_mut().insert(id, bounds);
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// How visible a block is: those being dragged are faint.
    pub(super) fn block_opacity(&self, id: CellId) -> f32 {
        let drag = self.blocks.drag.as_ref();
        match drag.is_some_and(|drag| drag.cells.contains(&id)) {
            true => LIFTED,
            false => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_goes_to_the_nearest_edge() {
        let [a, b, c] = [(); 3].map(|()| CellId::random());
        let bounds =
            |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let regions = vec![
            vec![
                (a, bounds(0.0, 0.0, 400.0, 100.0)),
                (b, bounds(410.0, 0.0, 400.0, 60.0)),
            ],
            vec![(c, bounds(0.0, 110.0, 810.0, 1000.0))],
        ];
        let at = |x: f32, y: f32| landing(&regions, point(px(x), px(y))).unwrap();
        let beside = |row, before| Landing::Beside { row, before };
        assert_eq!(at(20.0, -50.0), Landing::Row(Some(a)));
        assert_eq!(at(20.0, 10.0), Landing::Row(Some(a)));
        assert_eq!(at(20.0, 50.0), beside(a, Some(a)));
        // Between two blocks there is one place, from either side.
        assert_eq!(at(390.0, 50.0), beside(a, Some(b)));
        assert_eq!(at(420.0, 50.0), beside(a, Some(b)));
        assert_eq!(at(800.0, 50.0), beside(a, None));
        assert_eq!(at(200.0, 60.0), Landing::Row(Some(c)));
        assert_eq!(at(200.0, 103.0), Landing::Row(Some(c)));
        // Beside the page only rows are meant.
        assert_eq!(at(900.0, 40.0), Landing::Row(Some(a)));
        // A tall block's edges are no taller than need be.
        assert_eq!(at(20.0, 200.0), beside(c, Some(c)));
        assert_eq!(at(20.0, 1050.0), Landing::Row(None));
        assert_eq!(at(20.0, 5000.0), Landing::Row(None));
    }
}
