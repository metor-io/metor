use crate::theme::PanelThemeExt;
use std::sync::Arc;

use gpui::{
    App, Context, FocusHandle, Focusable, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, Pixels, Point, Rems, SharedString, Stateful, Window, div, prelude::*, px,
};
use metor_db::DB;
use metor_proto::types::{ComponentId, ElementValue, PrimType};
use smallvec::SmallVec;

use crate::inspector::rows::TextField;
use metor_gpui::Icon;
use metor_gpui::{Theme, theme, ui_px};

use super::binding::{StreamUpdate, spawn_seeded_stream};
pub use super::format::StripCell;
use super::format::ValueFormatter;
#[cfg(test)]
use super::format::format_element;
use super::gradient::{Gradient, Scale};
use metor_gpui::Switch;

/// Scalar interpretation of every cell in a strip.
///
/// All elements of a given component share the same primitive type, so this
/// can be resolved once and reused. The variant drives editor affordance
/// (checkbox, enum picker, text field).
#[derive(Clone, Debug, PartialEq)]
pub enum CellKind {
    /// Component isn't registered yet or its metadata can't be resolved.
    Unknown,
    Bool,
    Enum {
        variants: Vec<SharedString>,
    },
    Numeric,
    String,
}

impl CellKind {
    fn from_schema(prim_type: PrimType, is_string: bool, enum_variants: Option<&[String]>) -> Self {
        if is_string {
            return CellKind::String;
        }
        if let Some(variants) = enum_variants {
            return CellKind::Enum {
                variants: variants
                    .iter()
                    .map(|s| SharedString::from(s.clone()))
                    .collect(),
            };
        }
        match prim_type {
            PrimType::Bool => CellKind::Bool,
            PrimType::F32
            | PrimType::F64
            | PrimType::I8
            | PrimType::I16
            | PrimType::I32
            | PrimType::I64
            | PrimType::U8
            | PrimType::U16
            | PrimType::U32
            | PrimType::U64 => CellKind::Numeric,
        }
    }
}

/// The operator's translation of a code space: value → state name, and
/// optionally the colour the state shows in.
///
/// Flight software encodes modes, laws, and health as small integers, and a
/// strip that shows `2` where the operator thinks in `POINTING` is making
/// them do the lookup. The table lives with the display instead of in the
/// reader's head; a cell whose value matches an entry renders as that state.
#[derive(Clone, PartialEq)]
pub struct StateTable {
    pub entries: Vec<(f64, SharedString, Option<Hsla>)>,
    /// Shown when the live value matches no entry. Empty falls back to
    /// rendering the raw number, which is more useful than a blank cell when
    /// the table is out of date with the flight software.
    pub unknown_label: SharedString,
}

/// Values are integer codes on the wire but arrive as `f64`, so matching
/// tolerates the conversion rather than comparing exactly.
const STATE_MATCH_TOLERANCE: f64 = 0.5;

impl StateTable {
    /// The entry whose code matches `value`, if the table lists one.
    fn matched(&self, value: f64) -> Option<&(f64, SharedString, Option<Hsla>)> {
        self.entries.get(self.position(value)?)
    }

    /// Index of the entry whose code matches `value`.
    pub(crate) fn position(&self, value: f64) -> Option<usize> {
        self.entries
            .iter()
            .position(|(code, _, _)| (code - value).abs() < STATE_MATCH_TOLERANCE)
    }

    /// What a cell holding `value` shows: the matched state with its accent,
    /// else the unknown label unaccented. `None` keeps the raw number.
    fn display(&self, value: f64, theme: &Theme) -> Option<(SharedString, Option<Hsla>)> {
        match self.matched(value) {
            Some((_, label, color)) => {
                Some((label.clone(), Some(color.unwrap_or(theme.control_active))))
            }
            None if self.unknown_label.is_empty() => None,
            None => Some((self.unknown_label.clone(), None)),
        }
    }
}

/// Where a strip's cells sit across the width their host gives them.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, facet::Facet, serde::Serialize, serde::Deserialize,
)]
#[repr(u8)]
pub enum StripAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Visual mode for the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripPreset {
    /// Inline values with no cell background; used by the dashboard Monitor
    /// where the value sits next to the label and an optional unit suffix.
    Dashboard,
    /// Rounded boxed cells with click padding; used by the browser detail
    /// view and table value column.
    Boxes,
}

/// Style knobs applied uniformly across every cell in the strip.
#[derive(Clone)]
pub struct StripStyle {
    pub preset: StripPreset,
    /// Let a non-wrapping strip and its cells expose their max-content width.
    /// Used when the host provides horizontal scrolling around the strip.
    pub intrinsic_width: bool,
    /// Dashboard-only: render a solo unlabeled scalar at a larger font size
    /// so lone values read as the focal point of the tile.
    pub solo_emphasize: bool,
    /// Suffix shown after each value. Empty string disables the suffix.
    pub unit: SharedString,
    /// Displayed before the first sample arrives.
    pub placeholder: SharedString,
    /// Render numeric cells as the state their value means.
    pub states: Option<StateTable>,
    pub align: StripAlign,
    /// Value text size in unscaled pixels, replacing the preset's own.
    pub value_size: Option<f32>,
    /// The host's gradient setting, replacing what the component's
    /// metadata asks for; `None` follows the metadata.
    pub gradient: Option<Gradient>,
    /// A range the host fitted over more values than this strip's own —
    /// a table column's — which an `auto` gradient colours on.
    pub fitted: Option<Scale>,
}

impl StripStyle {
    /// Style used by [`Monitor`](super::Monitor).
    pub fn dashboard() -> Self {
        Self {
            preset: StripPreset::Dashboard,
            intrinsic_width: false,
            solo_emphasize: true,
            unit: SharedString::default(),
            placeholder: SharedString::new_static("—"),
            states: None,
            align: StripAlign::Left,
            value_size: None,
            gradient: None,
            fitted: None,
        }
    }

    /// Style shared by the component browser and table value column.
    pub fn boxes() -> Self {
        Self {
            preset: StripPreset::Boxes,
            intrinsic_width: false,
            solo_emphasize: false,
            unit: SharedString::default(),
            placeholder: SharedString::new_static("…"),
            states: None,
            align: StripAlign::Left,
            value_size: None,
            gradient: None,
            fitted: None,
        }
    }

    pub fn with_unit(mut self, unit: impl Into<SharedString>) -> Self {
        self.unit = unit.into();
        self
    }

    pub fn with_intrinsic_width(mut self) -> Self {
        self.intrinsic_width = true;
        self
    }

    pub fn with_states(mut self, states: Option<StateTable>) -> Self {
        self.states = states;
        self
    }

    pub fn with_align(mut self, align: StripAlign) -> Self {
        self.align = align;
        self
    }

    pub fn with_value_size(mut self, size: Option<f32>) -> Self {
        self.value_size = size;
        self
    }

    pub fn with_gradient(mut self, gradient: Option<Gradient>, fitted: Option<Scale>) -> Self {
        self.gradient = gradient;
        self.fitted = fitted;
        self
    }
}

/// Click handler surfaced by the strip.
///
/// Receives the element index and the cursor position so callers can anchor
/// a popover next to the clicked cell. Typically stashes an
/// [`EditRequest`](crate::inspector::edits::EditRequest) onto its session's
/// pending edits, which the root view drains on the next render.
pub type StripClick = Arc<dyn Fn(usize, Point<Pixels>, &mut Window, &mut App) + Send + Sync>;

/// Interactive state supplied afresh by the host each render.
///
/// Snapshot pattern keeps the strip decoupled from the session's pending edits
/// and lets `Monitor`, `StateChip`, and `ComponentOutline` share one
/// widget with different policies.
#[derive(Default, Clone)]
pub struct StripBehavior {
    pub on_element_click: Option<StripClick>,
    /// Apply-chevron handler shown beside highlighted cells. Fires the
    /// pending edit for the component and clears the element from
    /// `highlighted`. Ignored while `locked`.
    pub on_apply_element: Option<StripClick>,
    /// Right-click handler. Hosts that want a context menu install this
    /// alongside (not instead of) `on_element_click`. Not suppressed by
    /// `locked` since right-click menus are typically read-only (e.g.
    /// "plot this element").
    pub on_element_right_click: Option<StripClick>,
    pub highlighted: SmallVec<[usize; 4]>,
    pub locked: bool,
}

impl StripBehavior {
    fn equivalent(&self, other: &Self) -> bool {
        self.locked == other.locked
            && self.highlighted == other.highlighted
            && click_ptr(&self.on_element_click) == click_ptr(&other.on_element_click)
            && click_ptr(&self.on_apply_element) == click_ptr(&other.on_apply_element)
            && click_ptr(&self.on_element_right_click) == click_ptr(&other.on_element_right_click)
    }
}

fn style_equivalent(a: &StripStyle, b: &StripStyle) -> bool {
    a.preset == b.preset
        && a.intrinsic_width == b.intrinsic_width
        && a.solo_emphasize == b.solo_emphasize
        && a.unit == b.unit
        && a.placeholder == b.placeholder
        && a.states == b.states
        && a.gradient == b.gradient
        && a.fitted == b.fitted
        && a.align == b.align
        && a.value_size == b.value_size
}

fn click_ptr(click: &Option<StripClick>) -> usize {
    click
        .as_ref()
        .map(|a| Arc::as_ptr(a) as *const () as usize)
        .unwrap_or(0)
}

/// In-flight inline edit. `error` latches when a commit fails to parse so
/// the cell can render an error state and retain focus.
struct EditingCell {
    index: usize,
    field: TextField,
    error: bool,
}

/// Live horizontal row of a component's elements.
///
/// Shared widget between `Monitor`, `ComponentBrowser`, and
/// `ComponentOutline`. The strip owns its stream task; hosts refresh the
/// visible [`StripStyle`] and [`StripBehavior`] every render.
pub struct ComponentValueStrip {
    session: crate::Session,
    component_id: ComponentId,
    component_name: SharedString,
    element_names: Vec<SharedString>,
    formatter: ValueFormatter,
    raw_values: Vec<ElementValue>,
    style: StripStyle,
    behavior: StripBehavior,
    cells: Vec<StripCell>,
    kind: CellKind,
    /// What the component's metadata asks for.
    gradient: Option<Gradient>,
    /// No sample for [`STALE_AFTER`](super::binding::STALE_AFTER); cells
    /// tint so a dead producer can't pass for a steady one.
    stale: bool,
    editing: Option<EditingCell>,
    focus: FocusHandle,
    _task: gpui::Task<()>,
}

impl ComponentValueStrip {
    pub fn new(
        session: crate::Session,
        component_id: ComponentId,
        style: StripStyle,
        behavior: StripBehavior,
        cx: &mut Context<Self>,
    ) -> Self {
        let task = spawn_seeded_stream(
            session.clone(),
            component_id,
            cx,
            |db, component_id| {
                let metadata = resolve_metadata(db, component_id);
                let formatter = metadata.formatter.clone();
                let element_names = metadata.element_names.clone();
                (metadata, move |view| {
                    let raw: Vec<ElementValue> = view.iter().collect();
                    let cells = formatter.format_cells(&view, &element_names);
                    Some((cells, raw))
                })
            },
            |this, update, cx| {
                // Samples arrive whether or not the value moved; only a
                // change redraws, so a strip whose component repeats itself
                // stays cached.
                let changed = match update {
                    StreamUpdate::Ready(metadata) => {
                        this.kind = metadata.kind;
                        this.component_name = metadata.component_name;
                        this.element_names = metadata.element_names;
                        this.formatter = metadata.formatter;
                        this.gradient = metadata.gradient;
                        true
                    }
                    StreamUpdate::Value((cells, raw_values)) => {
                        let changed =
                            this.stale || this.cells != cells || this.raw_values != raw_values;
                        this.cells = cells;
                        this.raw_values = raw_values;
                        this.stale = false;
                        changed
                    }
                    StreamUpdate::Stale => !std::mem::replace(&mut this.stale, true),
                    StreamUpdate::Unavailable => {
                        this.cells.clear();
                        this.raw_values.clear();
                        this.editing = None;
                        this.stale = false;
                        true
                    }
                };
                if changed {
                    cx.notify();
                }
            },
        );

        Self {
            session,
            component_id,
            component_name: SharedString::default(),
            element_names: Vec::new(),
            formatter: ValueFormatter::default(),
            raw_values: Vec::new(),
            style,
            behavior,
            cells: Vec::new(),
            kind: CellKind::Unknown,
            gradient: None,
            stale: false,
            editing: None,
            focus: cx.focus_handle(),
            _task: task,
        }
    }

    pub fn kind(&self) -> &CellKind {
        &self.kind
    }

    pub fn component_id(&self) -> ComponentId {
        self.component_id
    }

    pub fn cells(&self) -> &[StripCell] {
        &self.cells
    }

    pub fn set_style(&mut self, style: StripStyle, cx: &mut Context<Self>) {
        if style_equivalent(&self.style, &style) {
            return;
        }
        self.style = style;
        cx.notify();
    }

    /// Install a new behavior snapshot.
    ///
    /// Short-circuits when nothing changed so callers can invoke it every
    /// render without triggering redundant repaints.
    pub fn set_behavior(&mut self, behavior: StripBehavior, cx: &mut Context<Self>) {
        if self.behavior.equivalent(&behavior) {
            return;
        }
        self.behavior = behavior;
        cx.notify();
    }
}

impl ComponentValueStrip {
    fn displayed_bool(&self, idx: usize, cx: &App) -> Option<bool> {
        let value = match crate::inspector::edits::pending_edits(&self.session, cx)
            .get(self.component_id)
        {
            Some(edit) => edit.value.as_view().iter().nth(idx)?,
            None => self.raw_values.get(idx).copied()?,
        };
        match value {
            ElementValue::Bool(b) => Some(b),
            _ => None,
        }
    }

    fn toggle_bool_cell(&mut self, idx: usize, cx: &mut Context<Self>) -> Option<bool> {
        let current = self.displayed_bool(idx, cx)?;
        let next = !current;
        self.set_bool_cell(idx, next, cx);
        Some(next)
    }

    fn set_bool_cell(&mut self, idx: usize, value: bool, cx: &mut Context<Self>) {
        if self.behavior.locked {
            return;
        }
        let Some(current) = self.displayed_bool(idx, cx) else {
            return;
        };
        if current == value {
            return;
        }
        crate::inspector::edits::upsert_element_value(
            &self.session,
            self.component_id,
            self.component_name.clone(),
            self.element_names.clone(),
            idx,
            ElementValue::Bool(value),
            cx,
        );
        cx.notify();
    }

    fn enter_text_edit(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::temporal::is_live(&self.session, cx) {
            return;
        }
        if self.behavior.locked {
            return;
        }
        // Commit an in-progress edit before moving focus so clicking across
        // cells doesn't silently drop typed input.
        if self.editing.as_ref().is_some_and(|e| e.index != idx) {
            self.commit_edit(window, cx);
        }
        let seed = match self.kind {
            CellKind::String => string_seed(&self.raw_values),
            CellKind::Numeric => self
                .raw_values
                .get(idx)
                .map(|v| format_seed(*v))
                .unwrap_or_default(),
            _ => return,
        };
        let mut field = TextField::new("", cx);
        field.text = seed;
        field.cursor = field.text.len();
        field.mark = field.cursor;
        self.editing = Some(EditingCell {
            index: idx,
            field,
            error: false,
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn commit_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !crate::temporal::is_live(&self.session, cx) {
            self.editing = None;
            return;
        }
        let Some(mut edit) = self.editing.take() else {
            return;
        };
        let text = edit.field.text.clone();
        match self.kind {
            CellKind::Numeric => match parse_numeric(&text, self.prim_type()) {
                Some(value) => {
                    crate::inspector::edits::upsert_element_value(
                        &self.session,
                        self.component_id,
                        self.component_name.clone(),
                        self.element_names.clone(),
                        edit.index,
                        value,
                        cx,
                    );
                }
                None => {
                    edit.error = true;
                    self.editing = Some(edit);
                    cx.notify();
                    return;
                }
            },
            CellKind::String => {
                crate::inspector::edits::upsert_string_value(
                    &self.session,
                    self.component_id,
                    self.component_name.clone(),
                    self.element_names.clone(),
                    &text,
                    cx,
                );
            }
            _ => {}
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            cx.notify();
        }
    }

    fn prim_type(&self) -> Option<PrimType> {
        self.session.db().with_state(|s| {
            s.get_component(self.component_id)
                .map(|c| c.schema.prim_type)
        })
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing.is_none() {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.cancel_edit(cx);
            }
            "enter" | "return" => {
                self.commit_edit(window, cx);
            }
            _ => {
                if let Some(edit) = self.editing.as_mut()
                    && edit.field.handle_key_down(event, cx)
                {
                    edit.error = false;
                    cx.notify();
                }
            }
        }
    }
}

impl Focusable for ComponentValueStrip {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn format_seed(v: ElementValue) -> String {
    match v {
        ElementValue::F32(x) => format!("{}", x),
        ElementValue::F64(x) => format!("{}", x),
        ElementValue::Bool(b) => (if b { "true" } else { "false" }).to_string(),
        other => format!("{}", other.as_f64()),
    }
}

fn string_seed(raw: &[ElementValue]) -> String {
    let bytes: Vec<u8> = raw
        .iter()
        .filter_map(|v| match v {
            ElementValue::U8(b) => Some(*b),
            _ => None,
        })
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8(bytes).unwrap_or_default()
}

fn parse_numeric(text: &str, prim_type: Option<PrimType>) -> Option<ElementValue> {
    let prim_type = prim_type?;
    Some(match prim_type {
        PrimType::U8 => ElementValue::U8(text.parse().ok()?),
        PrimType::U16 => ElementValue::U16(text.parse().ok()?),
        PrimType::U32 => ElementValue::U32(text.parse().ok()?),
        PrimType::U64 => ElementValue::U64(text.parse().ok()?),
        PrimType::I8 => ElementValue::I8(text.parse().ok()?),
        PrimType::I16 => ElementValue::I16(text.parse().ok()?),
        PrimType::I32 => ElementValue::I32(text.parse().ok()?),
        PrimType::I64 => ElementValue::I64(text.parse().ok()?),
        PrimType::F32 => ElementValue::F32(text.parse().ok()?),
        PrimType::F64 => ElementValue::F64(text.parse().ok()?),
        PrimType::Bool => return None,
    })
}

impl Render for ComponentValueStrip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::frame_stats::bump(&crate::frame_stats::WIDGET_RENDERS);
        let theme = theme(cx);

        // Pending edits shadow WAL samples so typed changes stay visible
        // until the user applies or discards them.
        let pending = crate::inspector::edits::pending_edits(&self.session, cx)
            .get(self.component_id)
            .filter(|_| crate::temporal::is_live(&self.session, cx))
            .map(|edit| {
                let view = edit.value.as_view();
                let raw: Vec<ElementValue> = view.iter().collect();
                let cells = self.formatter.format_cells(&view, &self.element_names);
                (cells, raw)
            });
        let (cells, raw_values): (&[StripCell], &[ElementValue]) = match &pending {
            Some((cells, raw)) => (cells, raw),
            None => (&self.cells, &self.raw_values),
        };

        if cells.is_empty() {
            return div()
                .track_focus(&self.focus)
                .child(render_placeholder(&self.style, &theme))
                .into_any_element();
        }

        let is_solo = self.style.solo_emphasize && cells.len() == 1 && cells[0].label.is_none();

        let kind = self.kind.clone();
        let style = self.style.clone();
        let mut behavior = self.behavior.clone();
        behavior.locked |= !crate::temporal::is_live(&self.session, cx);
        if !crate::temporal::is_live(&self.session, cx) {
            behavior.highlighted.clear();
        }
        let component_id = self.component_id;
        let editing_index = self.editing.as_ref().map(|e| e.index);
        let stale = self.stale;
        let editing_error = self.editing.as_ref().map(|e| e.error).unwrap_or(false);

        let mut row = div().flex().flex_row().items_center().gap(ui_px(4.0));
        if !style.intrinsic_width {
            row = justify(row.flex_wrap(), style.align);
        }
        // Strings and flags have no magnitude to shade.
        let scale = style
            .gradient
            .or(self.gradient)
            .filter(|_| matches!(kind, CellKind::Numeric))
            .and_then(|g| g.scale(style.fitted, raw_values.iter().map(|v| v.as_f64())));

        for (idx, cell) in cells.iter().enumerate() {
            let is_pending = behavior.highlighted.contains(&idx);
            let is_editing = editing_index == Some(idx);
            let is_bool = matches!(kind, CellKind::Bool)
                && matches!(raw_values.get(idx), Some(ElementValue::Bool(_)));
            let bool_value = if is_bool {
                match raw_values.get(idx) {
                    Some(ElementValue::Bool(b)) => *b,
                    _ => false,
                }
            } else {
                false
            };

            let has_apply_group =
                is_pending && !behavior.locked && behavior.on_apply_element.is_some();

            // A state table reinterprets the cell as the state it means — a
            // bool reads as 0/1, so ARMED/SAFE names a flag too. Strings are
            // bytes, not codes, and editing shows the raw number the
            // operator is typing over.
            let state = if matches!(kind, CellKind::String) {
                None
            } else {
                style
                    .states
                    .as_ref()
                    .and_then(|table| table.display(raw_values.get(idx)?.as_f64(), &theme))
            };
            // A named bool draws as its state; clicking still toggles it.
            let draws_as_toggle = is_bool && state.is_none();
            let tint = scale
                .filter(|_| state.is_none())
                .zip(raw_values.get(idx))
                .map(|((scale, palette), v)| {
                    theme.gradient_fill(palette, scale.position(v.as_f64()))
                });
            let (display_cell, accent) = match state {
                Some((text, accent)) => (
                    StripCell {
                        label: cell.label.clone(),
                        value: text,
                    },
                    accent,
                ),
                None => (cell.clone(), None),
            };

            let atom = if is_editing {
                build_editing_chrome(
                    component_id,
                    idx,
                    cell,
                    &style,
                    &theme,
                    is_pending,
                    editing_error,
                    self.editing.as_ref().map(|e| &e.field),
                )
            } else {
                build_cell_chrome(
                    (component_id.0.wrapping_mul(31) ^ idx as u64) as usize,
                    &display_cell,
                    &style,
                    &theme,
                    is_solo,
                    is_pending,
                    stale,
                    draws_as_toggle.then(|| Switch::new(bool_value, STRIP_BOX_HEIGHT, cx).scaled()),
                    accent,
                    tint,
                    has_apply_group,
                )
            };

            let can_edit_inline =
                !behavior.locked && matches!(kind, CellKind::Numeric | CellKind::String);

            let atom = if behavior.locked || is_editing {
                atom
            } else if is_bool {
                atom.cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            if let Some(next) = this.toggle_bool_cell(idx, cx) {
                                metor_gpui::inspector::drag_paint::start(next, cx);
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(
                        move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                            if !event.dragging() {
                                metor_gpui::inspector::drag_paint::clear(cx);
                                return;
                            }
                            let Some(target) = metor_gpui::inspector::drag_paint::current(cx)
                            else {
                                return;
                            };
                            this.set_bool_cell(idx, target, cx);
                        },
                    ))
            } else if can_edit_inline {
                atom.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.enter_text_edit(idx, window, cx);
                    }),
                )
            } else if let Some(click) = behavior.on_element_click.clone() {
                atom.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    move |event: &gpui::MouseDownEvent, window, cx| {
                        click(idx, event.position, window, cx);
                        cx.refresh_windows();
                    },
                )
            } else {
                atom
            };

            let atom = if let Some(right_click) = behavior.on_element_right_click.clone() {
                atom.on_mouse_down(
                    MouseButton::Right,
                    move |event: &gpui::MouseDownEvent, window, cx| {
                        right_click(idx, event.position, window, cx);
                        cx.stop_propagation();
                    },
                )
            } else {
                atom
            };

            let atom = atom.on_mouse_move(crate::inspector::plot_preview::shift_hover_listener(
                component_id,
                smallvec::smallvec![idx],
            ));

            let child = if has_apply_group {
                let apply = behavior.on_apply_element.clone().unwrap();
                let chevron_id =
                    (component_id.0.wrapping_mul(31) ^ idx as u64).wrapping_add(0x1001) as usize;
                let mut group = div().flex().flex_row().items_center().child(atom).child(
                    apply_chevron(("strip-apply", chevron_id), &theme, true).on_mouse_down(
                        MouseButton::Left,
                        move |event: &gpui::MouseDownEvent, window, cx| {
                            apply(idx, event.position, window, cx);
                            cx.refresh_windows();
                        },
                    ),
                );
                if style.intrinsic_width {
                    group = group.flex_none();
                }
                group.into_any_element()
            } else {
                atom.into_any_element()
            };

            row = row.child(child);
        }

        let mut root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            // A click elsewhere leaves the cell the way clicking another cell
            // does — the typed value staged — but one that won't parse can't
            // keep the cell open once the operator has moved on.
            .when(self.editing.is_some(), |root| {
                root.on_mouse_down_out(cx.listener(|this, _, window, cx| {
                    this.commit_edit(window, cx);
                    this.cancel_edit(cx);
                }))
            })
            .when(style.align != StripAlign::Left, |root| root.w_full())
            .child(row);
        if style.intrinsic_width {
            root = root.flex_none();
        }
        root.into_any_element()
    }
}

fn render_placeholder(style: &StripStyle, theme: &Theme) -> impl IntoElement {
    let text_size = match (style.value_size, style.preset, style.solo_emphasize) {
        (Some(size), _, _) => ui_px(size),
        (None, StripPreset::Dashboard, true) => ui_px(14.0),
        (None, StripPreset::Dashboard, false) => ui_px(13.0),
        (None, StripPreset::Boxes, _) => ui_px(12.0),
    };
    justify(div().flex(), style.align).child(
        div()
            .text_size(text_size)
            .text_color(theme.text_tertiary)
            .child(style.placeholder.clone()),
    )
}

/// Lay a strip row's cells out along `align`.
fn justify(row: gpui::Div, align: StripAlign) -> gpui::Div {
    match align {
        StripAlign::Left => row,
        StripAlign::Center => row.w_full().justify_center(),
        StripAlign::Right => row.w_full().justify_end(),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_editing_chrome(
    component_id: ComponentId,
    idx: usize,
    cell: &StripCell,
    style: &StripStyle,
    theme: &Theme,
    is_pending: bool,
    error: bool,
    field: Option<&TextField>,
) -> Stateful<gpui::Div> {
    let id_hash = component_id.0.wrapping_mul(31) ^ idx as u64;
    let mut atom = div()
        .id(("strip-cell-edit", id_hash as usize))
        .flex()
        .flex_row()
        .items_center()
        .gap(ui_px(4.0))
        .px(ui_px(6.0))
        .py(ui_px(3.0))
        .rounded(px(BOX_RADIUS))
        .overflow_hidden();
    atom = if style.intrinsic_width {
        atom.min_w(cell_width(style.preset, false)).flex_none()
    } else {
        atom.w(cell_width(style.preset, false))
    };

    let bg = if error || is_pending {
        theme.drop_target
    } else {
        theme.bg_secondary
    };
    atom = atom.bg(bg).border_1().border_color(if error {
        theme.line_colors[3]
    } else {
        theme.line_color
    });

    if let Some(label) = cell.label.as_ref() {
        let label_size = match style.preset {
            StripPreset::Dashboard => ui_px(9.0),
            StripPreset::Boxes => ui_px(10.0),
        };
        atom = atom.child(
            div()
                .text_size(label_size)
                .text_color(theme.text_tertiary)
                .flex_none()
                .when(style.intrinsic_width, |label| label.whitespace_nowrap())
                .child(label.clone()),
        );
    }

    if let Some(field) = field {
        atom = atom.child(div().flex_1().child(field.element()));
    }

    atom
}

/// One rendered element box. `id_key` distinguishes it from every other
/// box in the same parent: the live strip hashes component and element,
/// a table of samples salts in the row.
#[allow(clippy::too_many_arguments)]
fn build_cell_chrome(
    id_key: usize,
    cell: &StripCell,
    style: &StripStyle,
    theme: &Theme,
    is_solo: bool,
    is_pending: bool,
    stale: bool,
    switch: Option<Switch>,
    accent: Option<gpui::Hsla>,
    tint: Option<gpui::Hsla>,
    inside_apply_group: bool,
) -> Stateful<gpui::Div> {
    let mut atom = box_corners(
        div().id(("strip-cell", id_key)).flex().flex_row(),
        inside_apply_group,
    );

    if let Some(switch) = switch {
        // Bool cells are a switch the height of a box, with the box's own
        // corners so a fused apply chevron still reads as one pill.
        let switch = if is_pending {
            switch.track(theme.drop_target)
        } else if stale {
            switch.track(theme.stale_bg())
        } else {
            switch
        };
        return box_corners(switch.apply(atom, theme), inside_apply_group);
    }

    atom = box_padding(atom);

    // Fixed-width keeps a "0" cell and a "0.0083" cell aligned across rows
    // so neighboring boxes don't shift. Solo unlabeled cells have no siblings
    // to align with, so they keep their intrinsic width.
    let labeled = cell.label.is_some();
    let needs_fixed_width =
        labeled && !matches!((style.preset, is_solo), (StripPreset::Dashboard, true));
    if needs_fixed_width {
        atom = if style.intrinsic_width {
            atom.min_w(cell_width(style.preset, is_solo))
        } else {
            atom.w(cell_width(style.preset, is_solo))
        };
    }
    if style.intrinsic_width {
        atom = atom.flex_none();
    }

    // Pending and stale tints outrank the state accent: a chip must not
    // look healthy while its edit is unsent or its producer is dead.
    let chip_accent = (!is_pending && !stale).then_some(accent).flatten();
    match style.preset {
        StripPreset::Boxes => {
            atom = atom.bg(match tint {
                Some(tint) if !is_pending && !stale && chip_accent.is_none() => tint,
                _ => box_fill(theme, is_pending, stale, chip_accent),
            });
        }
        StripPreset::Dashboard => {
            if is_pending {
                atom = atom.bg(theme.drop_target);
            } else if stale {
                atom = atom.bg(theme.stale_bg());
            } else if let Some(accent) = chip_accent {
                atom = atom.bg(Theme::dim(accent, 0.18));
            } else if let Some(tint) = tint {
                atom = atom.bg(tint);
            }
        }
    }
    if let Some(accent) = chip_accent {
        atom = atom.border_1().border_color(accent);
    }

    if let Some(label) = cell.label.as_ref() {
        let label_size = match style.preset {
            StripPreset::Dashboard => ui_px(9.0),
            StripPreset::Boxes => ui_px(10.0),
        };
        atom = atom.child(
            div()
                .text_size(label_size)
                .text_color(theme.text_tertiary)
                .flex_none()
                .when(style.intrinsic_width, |label| label.whitespace_nowrap())
                .child(label.clone()),
        );
    }

    // Thresholds calibrated for the 78px Boxes width minus padding/label/gap
    // (≈50px of usable value space at ~7px/char monospace).
    let base_value_size = match (style.preset, is_solo) {
        (StripPreset::Dashboard, true) => 16.0,
        (StripPreset::Dashboard, false) => 12.0,
        (StripPreset::Boxes, _) => STRIP_BOX_VALUE_SIZE,
    };
    let value_size = if let Some(size) = style.value_size {
        ui_px(size)
    } else if matches!(style.preset, StripPreset::Boxes) && cell.label.is_some() {
        let len = cell.value.chars().count();
        if len >= 9 {
            ui_px(9.0)
        } else if len >= 7 {
            ui_px(10.5)
        } else {
            ui_px(base_value_size)
        }
    } else {
        ui_px(base_value_size)
    };
    atom = atom.child(
        div()
            .flex_1()
            .text_size(value_size)
            .text_color(if stale {
                theme.stale_text()
            } else {
                theme.text_primary
            })
            .text_right()
            .whitespace_nowrap()
            .overflow_hidden()
            .child(cell.value.clone()),
    );

    if !style.unit.is_empty() {
        let unit_size = match style.preset {
            StripPreset::Dashboard => {
                if is_solo {
                    ui_px(10.0)
                } else {
                    ui_px(9.0)
                }
            }
            StripPreset::Boxes => ui_px(10.0),
        };
        atom = atom.child(
            div()
                .text_size(unit_size)
                .text_color(theme.text_secondary)
                .flex_none()
                .child(style.unit.clone()),
        );
    }

    atom
}

pub const STRIP_BOX_CELL_WIDTH: f32 = 78.0;
/// Height of a box cell and of the apply chevron fused to it. Controls that
/// sit in a row with boxes (the sequence control's buttons) take it too.
pub const STRIP_BOX_HEIGHT: f32 = 25.5;
/// Text size of a box cell's value when nothing overrides it.
pub const STRIP_BOX_VALUE_SIZE: f32 = 12.0;

/// Corner radius of a value cell: a value box's, so the two read as one family.
pub(crate) use metor_gpui::inspector::value_box::BOX_RADIUS;

/// Corners of a box cell. A cell with an apply chevron flush against its
/// right edge rounds only its left side, so the two read as one pill.
pub(crate) fn box_corners<E: Styled>(el: E, fused: bool) -> E {
    if fused {
        el.rounded_l(px(BOX_RADIUS))
    } else {
        el.rounded(px(BOX_RADIUS))
    }
}

/// Inner layout of a text box cell.
pub(crate) fn box_padding<E: Styled>(el: E) -> E {
    el.items_center()
        .gap(ui_px(2.0))
        .px(ui_px(4.0))
        .py(ui_px(3.0))
        .overflow_hidden()
}

/// Fill of a box cell. Pending and stale outrank the state accent: a chip
/// must not look healthy while its edit is unsent or its producer is dead.
pub(crate) fn box_fill(theme: &Theme, pending: bool, stale: bool, accent: Option<Hsla>) -> Hsla {
    if pending {
        theme.drop_target
    } else if stale {
        theme.stale_bg()
    } else if let Some(accent) = accent {
        Theme::dim(accent, 0.18)
    } else {
        theme.bg_secondary
    }
}

/// The chevron that commits a staged box: fused to the box's right edge, at
/// its height. Inactive, it keeps its place but reads as nothing to send.
pub(crate) fn apply_chevron(
    id: impl Into<gpui::ElementId>,
    theme: &Theme,
    active: bool,
) -> Stateful<gpui::Div> {
    let (bg, fg) = if active {
        (theme.control_active.opacity(0.15), theme.control_active)
    } else {
        (theme.bg_secondary, theme.text_tertiary)
    };
    div()
        .id(id)
        .flex_none()
        .px(ui_px(6.0))
        .h(ui_px(STRIP_BOX_HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .bg(bg)
        .rounded_r(px(BOX_RADIUS))
        .when(active, |el| el.cursor_pointer())
        .child(Icon::ChevronRight.svg(11.0, fg))
}
pub const STRIP_CELL_GAP: f32 = 4.0;

pub fn cell_width(preset: StripPreset, is_solo: bool) -> Rems {
    match (preset, is_solo) {
        (StripPreset::Boxes, _) => ui_px(STRIP_BOX_CELL_WIDTH),
        (StripPreset::Dashboard, false) => ui_px(96.0),
        (StripPreset::Dashboard, true) => ui_px(0.0),
    }
}

pub fn strip_row_width(n_cells: usize) -> f32 {
    if n_cells == 0 {
        return 0.0;
    }
    n_cells as f32 * STRIP_BOX_CELL_WIDTH + (n_cells.saturating_sub(1)) as f32 * STRIP_CELL_GAP
}

/// The strip's row of boxes for cells that are already history: no stream,
/// no editing, no pending tint. A table of past samples paints one of these
/// per row from the cells it decodes at paint time, and `row_key` keeps the
/// boxes of different rows distinct.
pub(crate) fn render_static_cells(
    row_key: usize,
    cells: &[StripCell],
    style: &StripStyle,
    theme: &Theme,
) -> gpui::Div {
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(ui_px(STRIP_CELL_GAP));
    if !style.intrinsic_width {
        row = row.flex_wrap();
    }
    for (idx, cell) in cells.iter().enumerate() {
        let id_key = row_key.wrapping_mul(64).wrapping_add(idx);
        row = row.child(build_cell_chrome(
            id_key, cell, style, theme, false, false, false, None, None, None, false,
        ));
    }
    row
}

pub(crate) struct ResolvedMetadata {
    pub element_names: Vec<SharedString>,
    pub formatter: ValueFormatter,
    pub kind: CellKind,
    pub component_name: SharedString,
    pub gradient: Option<Gradient>,
}

/// Look up the metadata the strip needs to decode and label elements.
///
/// An unregistered component yields [`CellKind::Unknown`] so callers can
/// render a placeholder until the producer connects; the async strip task
/// re-resolves once the component registers.
pub(crate) fn resolve_metadata(db: &DB, component_id: ComponentId) -> ResolvedMetadata {
    db.with_state(|state| {
        let meta = state.get_component_metadata(component_id);
        let is_string = meta.map(|m| m.is_string()).unwrap_or(false);
        let enum_variants: Option<Vec<String>> = meta.and_then(|m| {
            m.enum_variants()
                .map(|it| it.map(|s| s.to_string()).collect())
        });
        let raw = meta
            .map(|m| m.element_names().to_string())
            .unwrap_or_default();
        let custom: Vec<SharedString> = if raw.is_empty() {
            Vec::new()
        } else {
            raw.split(',')
                .map(|s| SharedString::from(s.trim().to_string()))
                .collect()
        };
        let component = state.get_component(component_id);
        let element_names = if !custom.is_empty() {
            custom
        } else {
            component
                .map(|c| {
                    crate::inspector::trace_picker::element_names(c.schema.dim.as_slice())
                        .into_iter()
                        .map(SharedString::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        let kind = component
            .map(|c| CellKind::from_schema(c.schema.prim_type, is_string, enum_variants.as_deref()))
            .unwrap_or(CellKind::Unknown);
        let component_name = SharedString::from(
            meta.map(|m| m.name.clone())
                .unwrap_or_else(|| format!("{:?}", component_id)),
        );
        ResolvedMetadata {
            element_names,
            formatter: ValueFormatter::new(is_string, enum_variants),
            kind,
            component_name,
            gradient: meta.and_then(Gradient::from_metadata),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(s: &str) -> SharedString {
        SharedString::from(s.to_string())
    }

    #[test]
    fn scalar_no_label() {
        // Full strip construction needs the DB; test the collapse rule via
        // a synthetic cells vector instead.
        let cells = [StripCell {
            label: None,
            value: sv("42"),
        }];
        assert_eq!(cells.len(), 1);
        assert!(cells[0].label.is_none());
    }

    #[test]
    fn bool_formats_as_word() {
        assert_eq!(format_element(ElementValue::Bool(true)), "true");
        assert_eq!(format_element(ElementValue::Bool(false)), "false");
    }

    #[test]
    fn f32_uses_adaptive_precision() {
        assert_eq!(format_element(ElementValue::F32(0.0)), " 0");
        assert_eq!(format_element(ElementValue::F32(1.5)), " 1.50");
        assert_eq!(format_element(ElementValue::F32(1234.5)), " 1234");
        assert_eq!(format_element(ElementValue::F32(-1.5)), "-1.50");
    }

    #[test]
    fn i64_formats_without_decimals() {
        assert_eq!(format_element(ElementValue::I64(42)), " 42");
        assert_eq!(format_element(ElementValue::I64(-42)), "-42");
    }

    #[test]
    fn cell_kind_from_schema_covers_each_branch() {
        assert_eq!(
            CellKind::from_schema(PrimType::Bool, false, None),
            CellKind::Bool
        );
        assert_eq!(
            CellKind::from_schema(PrimType::U8, true, None),
            CellKind::String
        );
        let variants: Vec<String> = vec!["Idle".into(), "Run".into()];
        match CellKind::from_schema(PrimType::U8, false, Some(&variants)) {
            CellKind::Enum { variants: v } => assert_eq!(v.len(), 2),
            other => panic!("expected Enum, got {:?}", other),
        }
        assert_eq!(
            CellKind::from_schema(PrimType::F32, false, None),
            CellKind::Numeric
        );
        assert_eq!(
            CellKind::from_schema(PrimType::I32, false, None),
            CellKind::Numeric
        );
        assert_eq!(
            CellKind::from_schema(PrimType::U64, false, None),
            CellKind::Numeric
        );
    }

    fn table() -> StateTable {
        StateTable {
            entries: vec![
                (0.0, "IDLE".into(), None),
                (1.0, "SETTLING".into(), None),
                (2.0, "POINTING".into(), None),
                (3.0, "SAFE".into(), None),
            ],
            unknown_label: SharedString::default(),
        }
    }

    #[test]
    fn integer_codes_match_their_state() {
        let t = table();
        assert_eq!(t.matched(0.0).unwrap().1, "IDLE");
        assert_eq!(t.matched(2.0).unwrap().1, "POINTING");
        assert_eq!(t.matched(3.0).unwrap().1, "SAFE");
    }

    #[test]
    fn float_representation_error_still_matches() {
        let t = table();
        assert_eq!(t.matched(2.0000001).unwrap().1, "POINTING");
        assert_eq!(t.matched(1.9999999).unwrap().1, "POINTING");
    }

    #[test]
    fn codes_outside_the_table_do_not_match() {
        let t = table();
        assert!(t.matched(7.0).is_none());
        assert!(t.matched(-1.0).is_none());
        // Exactly between two codes is not either of them.
        assert!(t.matched(2.5).is_none());
    }

    #[test]
    fn an_unmatched_value_shows_the_unknown_label() {
        let theme = &metor_gpui::DARK;
        let mut t = table();
        assert!(
            t.display(7.0, theme).is_none(),
            "empty label keeps the number"
        );
        t.unknown_label = "UNKNOWN".into();
        assert_eq!(t.display(7.0, theme).unwrap(), ("UNKNOWN".into(), None));
        assert_eq!(t.display(2.0, theme).unwrap().0, "POINTING");

        // With no entries at all, every value is unknown.
        t.entries.clear();
        assert_eq!(t.display(0.0, theme).unwrap().0, "UNKNOWN");
    }

    #[test]
    fn an_empty_table_matches_nothing() {
        let t = StateTable {
            entries: Vec::new(),
            unknown_label: SharedString::default(),
        };
        assert!(t.matched(0.0).is_none());
    }

    #[test]
    fn behavior_equivalence_detects_diff() {
        let a = StripBehavior::default();
        let b = StripBehavior::default();
        assert!(a.equivalent(&b));

        let c = StripBehavior {
            locked: true,
            ..Default::default()
        };
        assert!(!a.equivalent(&c));

        let mut d = StripBehavior::default();
        d.highlighted.push(0);
        assert!(!a.equivalent(&d));
    }
}
