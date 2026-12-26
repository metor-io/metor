use std::ops::Range;

use gpui::{
    AnyElement, App, Axis, Bounds, Context, DragMoveEvent, ElementId, Empty, EntityId, Hsla,
    IntoElement, MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollHandle, SharedString,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::Scrollbar;

use crate::Icon;
use crate::row::measure;
use crate::{font_family, theme, ui_px, ui_scale};

/// Text size and horizontal padding of a header label, and the room a
/// sortable header keeps for its chevron and the gap before it.
const HEADER_TEXT: f32 = 12.0;
const HEADER_PAD: f32 = 12.0;
const SORT_ICON_ROOM: f32 = 16.0;

/// Height of the column header, shared with the chip headers of the log,
/// sequence and alarm panels so a row of tabs lines up across panes.
pub const HEADER_HEIGHT: f32 = 32.0;
/// Height of the buttons and switches in those chip headers, so they line
/// up. Tall enough that a switch's knob has room inside its track.
pub const HEADER_CONTROL_HEIGHT: f32 = 24.0;

/// Height of one body row in the panel's dense tables. The component outline
/// sets the house style here; panes that only *look* like a table (the
/// execution timeline's lanes) take the same number so rows line up when two
/// of them sit side by side.
pub const ROW_HEIGHT: f32 = 30.0;
/// Horizontal padding inside a table cell.
pub const CELL_PAD_X: f32 = 12.0;
/// The hover group of each row, for a cell's `group_hover`, such as a check box that shows while
/// the pointer is on its row.
pub const ROW_GROUP: &str = "table-row";
/// Font size of table cell text.
pub const CELL_FONT_SIZE: f32 = 12.0;
const RESIZE_HANDLE_WIDTH: f32 = 6.0;

/// Sort state of a column in a [`Table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnSort {
    Default,
    Ascending,
    Descending,
}

impl ColumnSort {
    fn cycle(self) -> Self {
        match self {
            Self::Default => Self::Descending,
            Self::Descending => Self::Ascending,
            Self::Ascending => Self::Default,
        }
    }
}

/// Declarative description of one table column.
///
/// Width is pixel-based unless `flex` is set, in which case the column
/// absorbs remaining horizontal space in proportion with other flex columns.
/// The name doubles as the column's identity: widths and sort state follow
/// it when the delegate reorders or hides columns.
pub struct Column {
    pub name: SharedString,
    pub width: Pixels,
    pub min_width: Pixels,
    pub max_width: Pixels,
    pub resizable: bool,
    pub sortable: bool,
    /// Whether the header can be dragged to another position.
    pub movable: bool,
    pub flex: bool,
}

impl Column {
    pub fn new(name: impl Into<SharedString>, width: f32) -> Self {
        Self {
            name: name.into(),
            width: px(width),
            min_width: px(50.0),
            max_width: px(f32::MAX),
            resizable: true,
            sortable: false,
            movable: false,
            flex: false,
        }
    }

    pub fn sortable(mut self) -> Self {
        self.sortable = true;
        self
    }

    pub fn movable(mut self) -> Self {
        self.movable = true;
        self
    }

    pub fn flex(mut self) -> Self {
        self.flex = true;
        self
    }

    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    pub fn min_width(mut self, min: f32) -> Self {
        self.min_width = px(min);
        self
    }

    pub fn max_width(mut self, max: f32) -> Self {
        self.max_width = px(max);
        self
    }
}

/// Data source for a [`Table`].
///
/// Implementers own the row model and paint each cell on demand. Sorting,
/// column order and header menus are delegated so backends can use whatever
/// model makes sense; the table only reports the gesture.
pub trait TableDelegate: Sized + 'static {
    fn columns(&self) -> Vec<Column>;
    fn rows_count(&self) -> usize;
    fn row_height(&self) -> Pixels {
        px(60.0)
    }
    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement;
    /// A background tint for row `row_ix`, such as a state color for a failed row. `None`
    /// leaves the row on the table background.
    fn row_tint(&self, _row_ix: usize, _cx: &App) -> Option<Hsla> {
        None
    }
    /// Whether clicking row `row_ix` does something, so it lights under the pointer.
    fn row_clickable(&self, _row_ix: usize) -> bool {
        false
    }
    /// How far below its place row `row_ix` is drawn, in rows, and how opaque, while a
    /// [`Slide`](crate::Slide) the delegate owns moves rows to new places. `None` draws the row
    /// where it belongs.
    fn row_slide(&self, _row_ix: usize) -> Option<(f32, f32)> {
        None
    }
    /// Whether row `row_ix` is one cell across every column, such as a group's heading. The
    /// table then asks [`render_cell`](Self::render_cell) for column 0 alone and draws no
    /// column borders in the row.
    fn spans(&self, _row_ix: usize) -> bool {
        false
    }
    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>);
    /// A header was dropped so that its column now sits at `to`, counted
    /// in the column list with it removed from `from`.
    fn move_column(&mut self, _from: usize, _to: usize, _cx: &mut Context<Table<Self>>) {}
    /// A header was right-clicked at `position`.
    fn header_menu(
        &mut self,
        _col_ix: usize,
        _position: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Table<Self>>,
    ) {
    }
    /// Called at the start of each render, before columns and rows are
    /// read. A delegate whose order follows live data settles it here, once
    /// per frame, however many samples arrived since the last one.
    fn before_render(&mut self, _cx: &mut Context<Table<Self>>) {}
    /// Called once after the visible row range has been painted each frame.
    /// Delegates that materialize rows lazily use it to release entities that
    /// scrolled out of view.
    fn frame_rendered(&mut self) {}
}

struct ColState {
    name: SharedString,
    width: Pixels,
    sort: ColumnSort,
    bounds: Bounds<Pixels>,
    /// The width the delegate last gave, which the column follows until the user resizes it.
    declared: Pixels,
    resized: bool,
    /// Whether the width has been widened to fit the header label; that
    /// takes the window's font, so it waits for the first render.
    fitted: bool,
}

impl ColState {
    fn seed(col: &Column) -> Self {
        Self {
            name: col.name.clone(),
            width: col.width,
            sort: ColumnSort::Default,
            bounds: Bounds::default(),
            declared: col.width,
            resized: false,
            fitted: false,
        }
    }

    /// Takes the width the delegate gives now, unless the user has set one.
    fn follow(&mut self, col: &Column) {
        if self.declared != col.width && !self.resized {
            self.width = col.width;
            self.fitted = false;
        }
        self.declared = col.width;
    }
}

/// How wide a column is laid out, the same in the header and in every row.
#[derive(Clone, Copy)]
struct ColumnSize {
    /// The width, or the least of one that grows.
    width: Pixels,
    /// Whether the column shares the width left over.
    grows: bool,
}

impl ColumnSize {
    fn apply(self, cell: gpui::Div) -> gpui::Div {
        // Without shrink the cell keeps its column's width in a row too narrow for them all.
        let mut cell = match self.grows {
            true => cell.flex_1().min_w(self.width),
            false => cell.w(self.width),
        };
        cell.style().flex_shrink = Some(0.0);
        cell
    }
}

/// A column divider in flight. gpui hands drag moves to every listener of
/// the payload type, so the drag names the table it belongs to.
#[derive(Clone)]
struct ResizeDrag {
    table: EntityId,
    col_ix: usize,
}

impl Render for ResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A header in flight; the preview is the column name as a chip.
#[derive(Clone)]
struct ColumnDrag {
    table: EntityId,
    col_ix: usize,
    name: SharedString,
}

impl Render for ColumnDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        drag_chip(self.name.clone(), cx)
    }
}

/// The floating label every drag in a table shows under the cursor.
pub fn drag_chip(label: SharedString, cx: &App) -> impl IntoElement {
    let theme = theme(cx);
    div()
        // A drag preview is drawn as its own root, so it inherits no font: without one it
        // falls back to the platform default, which the web doesn't have.
        .font_family(font_family(cx))
        .bg(theme.bg_primary)
        .border_1()
        .border_color(theme.border_primary)
        .px(ui_px(8.0))
        .py(ui_px(4.0))
        .text_color(theme.text_primary)
        .text_size(ui_px(12.0))
        .child(label)
}

/// Where a dragged item lands relative to the slot it was dropped on:
/// before it when the cursor is in the slot's left half, else after. The
/// result is the item's index once removed from `from`, so a drop on its
/// own slot resolves to `from`.
pub fn drop_index(from: usize, over: usize, before: bool) -> usize {
    let slot = if before { over } else { over + 1 };
    if from < slot { slot - 1 } else { slot }
}

/// Virtualized table widget driven by a [`TableDelegate`].
///
/// Column widths and sort state live here; the delegate just supplies rows.
/// Scrolling uses gpui's `uniform_list` so the row count scales to
/// thousands without per-row element cost.
pub struct Table<D: TableDelegate> {
    delegate: D,
    col_states: Vec<ColState>,
    scroll_handle: UniformListScrollHandle,
    hscroll: ScrollHandle,
    /// [`ui_scale`] of the last render. Column widths are kept unscaled and
    /// multiplied by this; a resize drag, which runs outside any dashboard
    /// zoom, divides it back out.
    scale: f32,
}

impl<D: TableDelegate> Table<D> {
    pub fn new(delegate: D) -> Self {
        let col_states = delegate.columns().iter().map(ColState::seed).collect();
        Self {
            delegate,
            col_states,
            scroll_handle: UniformListScrollHandle::new(),
            hscroll: ScrollHandle::new(),
            scale: 1.0,
        }
    }

    pub fn delegate(&self) -> &D {
        &self.delegate
    }

    pub fn delegate_mut(&mut self) -> &mut D {
        &mut self.delegate
    }

    /// Scroll the body so row `ix` sits at the bottom of the viewport; the
    /// log viewer's follow-tail.
    pub fn scroll_to_row(&mut self, ix: usize) {
        self.scroll_handle
            .scroll_to_item(ix, gpui::ScrollStrategy::Bottom);
    }

    /// Jump back to the first row; the samples table's return-to-live.
    pub fn scroll_to_top(&mut self) {
        self.scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
    }

    /// Whether the body is scrolled to its first row. A host that prepends
    /// rows freezes its row model while this is false, so the rows under
    /// the reader's eye hold still.
    pub fn at_top(&self) -> bool {
        self.scroll_handle.0.borrow().base_handle.offset().y >= Pixels::ZERO
    }

    /// Whether the body is scrolled to within a few rows of its last, or
    /// has too few rows to scroll at all.
    pub fn near_bottom(&self) -> bool {
        let handle = &self.scroll_handle.0.borrow().base_handle;
        -handle.offset().y >= handle.max_offset().y - px(ROW_HEIGHT * 4.0)
    }

    /// Scroll the rows to `offset`, as a wheel would.
    pub fn set_scroll_offset(&self, offset: gpui::Point<Pixels>) {
        self.scroll_handle.0.borrow().base_handle.set_offset(offset);
    }

    /// Show `sort` on the column named `name` and clear every other; a
    /// restored layout's chevron, since the delegate owns the order itself.
    pub fn set_sort(&mut self, name: &str, sort: ColumnSort) {
        for state in &mut self.col_states {
            state.sort = if state.name.as_ref() == name {
                sort
            } else {
                ColumnSort::Default
            };
        }
    }

    /// Follow the delegate's column list, carrying each named column's
    /// width and sort along wherever it moved.
    fn sync_col_states(&mut self) {
        let columns = self.delegate.columns();
        let unchanged = self.col_states.len() == columns.len()
            && self
                .col_states
                .iter()
                .zip(&columns)
                .all(|(s, c)| s.name == c.name);
        if !unchanged {
            let mut old = std::mem::take(&mut self.col_states);
            self.col_states = columns
                .iter()
                .map(|col| {
                    old.iter()
                        .position(|s| s.name == col.name)
                        .map(|ix| old.swap_remove(ix))
                        .unwrap_or_else(|| ColState::seed(col))
                })
                .collect();
        }
        for (state, col) in self.col_states.iter_mut().zip(&columns) {
            state.follow(col);
        }
    }

    /// Widen each newly seen fixed column so its whole label fits; a column
    /// the user has since narrowed keeps their width.
    fn fit_headers(&mut self, columns: &[Column], window: &Window) {
        for (state, col) in self.col_states.iter_mut().zip(columns) {
            if state.fitted {
                continue;
            }
            state.fitted = true;
            if col.flex {
                continue;
            }
            let icon = if col.sortable { SORT_ICON_ROOM } else { 0.0 };
            let label = f32::from(measure(&col.name, px(HEADER_TEXT), window));
            let need = px((label + 2.0 * HEADER_PAD + icon + 1.0).ceil());
            state.width = state.width.max(need).min(col.max_width);
        }
    }

    fn apply_sort(&mut self, col_ix: usize, cx: &mut Context<Self>) {
        let new_sort = self.col_states[col_ix].sort.cycle();
        for (ix, state) in self.col_states.iter_mut().enumerate() {
            if ix == col_ix {
                state.sort = new_sort;
            } else {
                state.sort = ColumnSort::Default;
            }
        }
        self.delegate.sort_column(col_ix, new_sort, cx);
    }

    fn render_header_cell(
        &self,
        col_ix: usize,
        col: &Column,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sort = self.col_states[col_ix].sort;
        let sortable = col.sortable;

        let theme = theme(cx);
        let mut cell = div()
            .id(("header-cell", col_ix))
            .flex()
            .flex_row()
            .items_center()
            .size_full()
            .gap(ui_px(4.0))
            .px(ui_px(HEADER_PAD))
            .text_size(ui_px(HEADER_TEXT))
            .text_color(theme.text_tertiary)
            .child(col.name.clone());

        match sort {
            ColumnSort::Ascending => {
                cell = cell.child(Icon::ChevronUp.svg(12.0, theme.text_secondary));
            }
            ColumnSort::Descending => {
                cell = cell.child(Icon::ChevronDown.svg(12.0, theme.text_secondary));
            }
            ColumnSort::Default => {}
        }

        if sortable {
            cell = cell
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.apply_sort(col_ix, cx);
                    cx.notify();
                }));
        }

        if col.movable {
            let drop_target = theme.drop_target;
            let table = cx.entity_id();
            cell = cell
                .on_drag(
                    ColumnDrag {
                        table,
                        col_ix,
                        name: col.name.clone(),
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
                .can_drop(move |drag, _, _| {
                    drag.downcast_ref::<ColumnDrag>()
                        .is_some_and(|drag| drag.table == table)
                })
                .drag_over::<ColumnDrag>(move |style, _, _, _| style.bg(drop_target))
                .on_drop(cx.listener(move |this, drag: &ColumnDrag, window, cx| {
                    let bounds = this.col_states[col_ix].bounds;
                    let before = window.mouse_position().x < bounds.center().x;
                    let to = drop_index(drag.col_ix, col_ix, before);
                    if to != drag.col_ix {
                        this.delegate.move_column(drag.col_ix, to, cx);
                        this.sync_col_states();
                        cx.notify();
                    }
                }));
        }

        cell.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.delegate
                    .header_menu(col_ix, event.position, window, cx);
                cx.stop_propagation();
            }),
        )
    }

    /// The grab zone along a column's right edge. Every cell in the column
    /// carries one, not just the header, so the divider is draggable down
    /// the whole table; `id` keeps each instance distinct.
    fn render_resize_handle(
        &self,
        id: impl Into<ElementId>,
        col_ix: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .absolute()
            .right_0()
            .top_0()
            .bottom_0()
            .w(px(RESIZE_HANDLE_WIDTH))
            .cursor_col_resize()
            .on_drag(
                ResizeDrag {
                    table: cx.entity_id(),
                    col_ix,
                },
                |drag, _, _, cx| cx.new(|_| drag.clone()),
            )
    }

    fn resize_column(
        &mut self,
        e: &DragMoveEvent<ResizeDrag>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drag = e.drag(cx);
        if drag.table != cx.entity_id() {
            return;
        }
        let col_ix = drag.col_ix;
        let Some(col) = self.delegate.columns().into_iter().nth(col_ix) else {
            return;
        };
        let col_left = self.col_states[col_ix].bounds.left();
        let new_width =
            ((e.event.position.x - col_left) / self.scale).clamp(col.min_width, col.max_width);
        if let Some(state) = self.col_states.get_mut(col_ix)
            && state.width != new_width
        {
            state.width = new_width;
            state.resized = true;
            cx.notify();
        }
    }
}

impl<D: TableDelegate> Render for Table<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.delegate.before_render(cx);
        self.sync_col_states();
        let theme = theme(cx);
        let columns = self.delegate.columns();
        let row_count = self.delegate.rows_count();
        let scale = ui_scale(window);
        self.scale = scale;
        self.fit_headers(&columns, window);
        // Layout sizes the columns, so they are right in the first frame: flex columns share what
        // the fixed ones leave, never going below their minimum width, and without one the last
        // column takes the slack, so the grid reaches the edge. Columns that don't fit make the
        // table scroll sideways.
        let last_col = columns.len().saturating_sub(1);
        let has_flex = columns.iter().any(|c| c.flex);
        let sizes: Vec<ColumnSize> = self
            .col_states
            .iter()
            .zip(&columns)
            .enumerate()
            .map(|(ix, (state, col))| match col.flex {
                true => ColumnSize {
                    width: col.min_width * scale,
                    grows: true,
                },
                false => ColumnSize {
                    width: state.width * scale,
                    grows: !has_flex && ix == last_col,
                },
            })
            .collect();
        let least_width = sizes.iter().fold(px(0.0), |sum, c| sum + c.width);
        let row_height = self.delegate.row_height() * scale;

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(ui_px(HEADER_HEIGHT))
            .bg(theme.bg_secondary)
            .border_b_1()
            .border_color(theme.border_primary);

        let view = cx.entity().clone();
        for (ix, col) in columns.iter().enumerate() {
            let is_flex = col.flex;
            let is_resizable = col.resizable;

            // Capture column bounds via canvas
            // Resize drags convert pixel deltas against the column's
            // on-screen origin; capture the bounds here during paint.
            let view = view.clone();
            let bounds_canvas = gpui::canvas(
                move |bounds, _window, cx| {
                    view.update(cx, |table, _| {
                        if let Some(state) = table.col_states.get_mut(ix) {
                            state.bounds = bounds;
                        }
                    });
                    bounds
                },
                |_, _, _, _| {},
            )
            .size_full()
            .absolute();

            let mut col_div = div().relative().h_full().overflow_hidden();
            if ix < last_col {
                col_div = col_div.border_r_1().border_color(theme.border_primary);
            }
            col_div = sizes[ix].apply(col_div);

            let cell = self.render_header_cell(ix, col, window, cx);
            col_div = col_div.child(bounds_canvas).child(cell);

            if is_resizable && !is_flex {
                col_div = col_div.child(self.render_resize_handle(("resize-handle", ix), ix, cx));
            }

            header = header.child(col_div);
        }

        let col_count = columns.len();
        let col_flex: Vec<bool> = columns.iter().map(|c| c.flex).collect();
        let clickable = theme.selection_bg.opacity(0.5);
        let col_resizable: Vec<bool> = columns.iter().map(|c| c.resizable).collect();

        let border_color = theme.border_primary;
        let scroll_handle = self.scroll_handle.clone();
        let scrollbar_handle = self.scroll_handle.clone();
        let hscroll_handle = self.hscroll.clone();
        let hscroll_indicator = self.hscroll.clone();

        let body = uniform_list(
            "table-body",
            row_count,
            cx.processor(
                move |this: &mut Self,
                      range: Range<usize>,
                      window: &mut Window,
                      cx: &mut Context<Self>| {
                    let mut items = Vec::new();
                    for row_ix in range {
                        // The id is what redraws the row as the pointer enters and leaves it.
                        let mut row = div()
                            .id(("table-row", row_ix))
                            .group(ROW_GROUP)
                            .flex()
                            .flex_row()
                            .items_center()
                            .w_full()
                            .h(row_height)
                            .border_b_1()
                            .border_color(border_color);
                        let tint = this.delegate.row_tint(row_ix, cx);
                        if let Some(tint) = tint {
                            row = row.bg(tint);
                        }
                        if this.delegate.row_clickable(row_ix) {
                            let lit = tint.map_or(clickable, |tint| tint.blend(clickable));
                            row = row.cursor_pointer().hover(move |s| s.bg(lit));
                        }
                        if let Some((rows, opacity)) = this.delegate.row_slide(row_ix) {
                            row = row.relative().top(row_height * rows).opacity(opacity);
                        }
                        if this.delegate.spans(row_ix) {
                            let cell = this.delegate.render_cell(row_ix, 0, window, cx);
                            row = row.child(div().flex_1().h(row_height).overflow_hidden().child(cell));
                            items.push(row.into_any_element());
                            continue;
                        }

                        // `col_ix` indexes both `col_flex` and `col_states`,
                        // so a plain index loop reads better than zipping
                        // two slices together.
                        #[allow(clippy::needless_range_loop)]
                        for col_ix in 0..col_count {
                            let cell = this.delegate.render_cell(row_ix, col_ix, window, cx);

                            let mut cell_div = div().relative().overflow_hidden();
                            if col_ix + 1 < col_count {
                                cell_div = cell_div.border_r_1().border_color(border_color);
                            }
                            cell_div = sizes[col_ix].apply(cell_div).h(row_height);
                            cell_div = cell_div.child(cell);
                            if col_resizable[col_ix] && !col_flex[col_ix] {
                                cell_div = cell_div.child(this.render_resize_handle(
                                    ("cell-resize", row_ix * col_count + col_ix),
                                    col_ix,
                                    cx,
                                ));
                            }
                            row = row.child(cell_div);
                        }

                        items.push(row.into_any_element());
                    }
                    this.delegate.frame_rendered();
                    items
                },
            ),
        )
        .track_scroll(&scroll_handle)
        .flex_1();

        let inner = div()
            .flex()
            .flex_col()
            .size_full()
            .min_w(least_width)
            .child(header)
            .child(body);

        let mut scroll_wrap = div()
            .id("table-hscroll")
            .size_full()
            .child(inner)
            .overflow_x_scroll()
            .track_scroll(&hscroll_handle);
        scroll_wrap.style().restrict_scroll_to_axis = Some(true);

        let vertical_scrollbar = div()
            .absolute()
            .top(ui_px(HEADER_HEIGHT))
            .right_0()
            .bottom_0()
            .w(ui_px(10.0))
            .child(Scrollbar::following(
                "table-scrollbar",
                Axis::Vertical,
                &scrollbar_handle.0.borrow().base_handle,
            ));
        let horizontal_scrollbar = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(ui_px(10.0))
            .child(Scrollbar::following(
                "table-hscrollbar",
                Axis::Horizontal,
                &hscroll_indicator,
            ));

        div()
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .bg(theme.bg_primary)
            .on_drag_move(cx.listener(Self::resize_column))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(scroll_wrap)
            .child(vertical_scrollbar)
            .child(horizontal_scrollbar)
    }
}

#[cfg(test)]
mod tests {
    use super::drop_index;

    #[test]
    fn a_drop_lands_before_or_after_the_slot_under_the_cursor() {
        // Moving column 0 right: onto 2's left half sits before 2.
        assert_eq!(drop_index(0, 2, true), 1);
        assert_eq!(drop_index(0, 2, false), 2);
        // Moving column 3 left onto 1.
        assert_eq!(drop_index(3, 1, true), 1);
        assert_eq!(drop_index(3, 1, false), 2);
        // Dropping on itself is a no-op either side.
        assert_eq!(drop_index(2, 2, true), 2);
        assert_eq!(drop_index(2, 2, false), 2);
    }
}
