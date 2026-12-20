//! A pan-and-zoom view of a directed graph, laid out left to right in layers.
//!
//! [`GraphView`] is generic over what it draws: the app hands it a [`GraphModel`] of labelled
//! nodes, groups and edges, and hears back through [`GraphEvent`]. Layout runs on the UI thread,
//! since the web has no threads, and only when the set of nodes, sizes, edges or collapsed groups
//! changes; a change of state or label only repaints.
//!
//! A [`GraphGroup`] is a box with a header and a sub-graph of its own, such as a CI job and its
//! tasks. Layout is recursive: each expanded group's sub-graph is laid out first, and the box it
//! needs is then one node of the outer graph.
//!
//! An [`editable`](GraphView::editable) view also lets the user draw and delete edges and delete
//! nodes, and so does the inside of a group whose [`editable`](GraphGroup::editable) is set.
//!
//! On a touch screen a tap selects as a click does and a long press opens the menu a right-click
//! would. A one-finger pan moves the view and a pinch zooms it; the mouse wheel zooms instead.
//! In an editable view a touch that lands on a port draws a connection from it.

mod edit;
mod layout;
mod route;

use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{
    App, Bounds, Context, DispatchPhase, EventEmitter, FocusHandle, Focusable, HitboxBehavior,
    Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, PinchEvent,
    Pixels, Point, Render, ScrollEvent, ScrollSource, SharedString, Size, TouchDragEvent,
    TouchPhase, Window, canvas, div, point, prelude::*, px, size,
};

pub use edit::GraphItem;
pub use layout::{Arrow, EdgeSpec, Layout, NodeSpec, Placement, Route, Segment, Spacing};

use crate::viewport::{Viewport, Zoomed, wheel_zoom_factor};
use crate::{CONTROL_RADIUS, StateTone, Theme, theme, ui_px};

/// Smallest zoom a graph reaches, so a 500-node graph still fits a window.
const MIN_ZOOM: f32 = 0.05;
/// Largest zoom a graph reaches.
const MAX_ZOOM: f32 = 2.0;
/// Length of an edge's arrowhead at zoom 1.
const ARROW: f32 = 7.0;
/// Height of a group's header at zoom 1.
const HEADER: f32 = 32.0;
/// Room around a group's sub-graph, inside its box. More than the box's radius, so the corners
/// of the nodes inside stay clear of the box's.
const PAD: f32 = 10.0;
/// Where a group's sub-graph starts, below its top edge: the header, then the same room the
/// box leaves below it, so the header's hover fill stops short of the nodes.
const BODY_TOP: f32 = HEADER + PAD;
/// Narrowest a group's box gets, so a collapsed one still shows its label.
const GROUP_MIN_WIDTH: f32 = 220.0;
/// Height of a group's footer at zoom 1.
const FOOTER: f32 = 36.0;
/// Narrowest a box with a footer gets, so its buttons leave room for a note.
const FOOTER_MIN_WIDTH: f32 = 360.0;
/// Width of the header's collapse toggle, from the box's left edge.
const TOGGLE: f32 = 28.0;
/// Corner radius of a group's box: a card's (metor-panel STYLE.md).
const GROUP_RADIUS: f32 = 6.0;

/// One node: what it shows and how much room it takes at zoom 1.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphNode {
    /// The app's id for the node, unique within a model.
    pub id: u64,
    pub label: SharedString,
    /// The state dot's tone, or no dot.
    pub state: Option<StateTone>,
    /// Secondary text after the label, such as a duration.
    pub detail: Option<SharedString>,
    pub size: Size<Pixels>,
}

impl GraphNode {
    /// The size nodes take unless the app picks one.
    pub const DEFAULT_SIZE: Size<Pixels> = Size {
        width: px(180.0),
        height: px(32.0),
    };

    /// A node of [`DEFAULT_SIZE`](Self::DEFAULT_SIZE) with no state or detail.
    pub fn new(id: u64, label: impl Into<SharedString>) -> Self {
        Self {
            id,
            label: label.into(),
            state: None,
            detail: None,
            size: Self::DEFAULT_SIZE,
        }
    }
}

/// How an edge is stroked, so a graph can show two kinds of link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EdgeStyle {
    #[default]
    Solid,
    /// For a weaker link, such as parent to child.
    Dashed,
}

impl EdgeStyle {
    /// The layout's bundle key for edges of this style, so edges merge only with their own
    /// style (D255).
    fn bundle(self) -> u32 {
        self as u32
    }
}

/// An edge from one node id to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GraphEdge {
    pub from: u64,
    pub to: u64,
    pub style: EdgeStyle,
}

/// A box with a header and a sub-graph inside, drawn as one node of the outer graph.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphGroup {
    /// The app's id for the group, unique among the model's nodes and groups.
    pub id: u64,
    pub label: SharedString,
    /// The state dot's tone and the box's border, or neither.
    pub state: Option<StateTone>,
    /// Short text after the label, such as a progress count.
    pub badge: Option<SharedString>,
    /// Secondary text at the header's right, such as a duration.
    pub detail: Option<SharedString>,
    /// Draws the header alone. The app flips it on [`GraphEvent::GroupToggled`].
    pub collapsed: bool,
    /// The sub-graph's nodes, with ids unique in the whole model.
    pub nodes: Vec<GraphNode>,
    /// Edges between this group's nodes. Edges to anything outside the group are skipped.
    pub edges: Vec<GraphEdge>,
    /// Lets the user edit the sub-graph, as [`GraphView::editable`] does the top level.
    pub editable: bool,
    /// A row of buttons under the sub-graph, shown while the group is expanded.
    pub footer: Option<GroupFooter>,
}

/// The row of controls at the bottom of a [`GraphGroup`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GroupFooter {
    pub start: Vec<GroupButton>,
    /// One line between the buttons, cut off where it doesn't fit and whole in its tooltip.
    pub note: Option<(StateTone, SharedString)>,
    pub end: Vec<GroupButton>,
}

/// A button in a [`GroupFooter`]: an icon, a label or both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GroupButton {
    /// Names it in [`GraphEvent::GroupAction`], unique in its footer.
    pub id: u32,
    pub icon: Option<crate::Icon>,
    pub label: Option<SharedString>,
    pub tooltip: Option<SharedString>,
    /// Whether it opens a menu, which a chevron shows.
    pub menu: bool,
    /// Whether it stands out as the main thing to do.
    pub primary: bool,
}

impl GraphGroup {
    /// An expanded, empty group.
    pub fn new(id: u64, label: impl Into<SharedString>) -> Self {
        Self {
            id,
            label: label.into(),
            state: None,
            badge: None,
            detail: None,
            collapsed: false,
            nodes: Vec::new(),
            edges: Vec::new(),
            editable: false,
            footer: None,
        }
    }

    /// The box this needs around its laid-out sub-graph, or for its header alone.
    fn size(&self, inner: Option<&Layout>) -> (f32, f32) {
        let (width, height) = match inner {
            Some(l) => (l.width + 2.0 * PAD, BODY_TOP + l.height + PAD),
            None => (0.0, HEADER),
        };
        match self.has_footer() {
            true => (width.max(FOOTER_MIN_WIDTH), height + FOOTER),
            false => (width.max(GROUP_MIN_WIDTH), height),
        }
    }

    /// Whether its footer shows.
    fn has_footer(&self) -> bool {
        !self.collapsed && self.footer.is_some()
    }
}

/// The nodes, groups and edges a [`GraphView`] draws. `edges` connect top-level nodes and
/// groups; each group holds its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphModel {
    pub nodes: Vec<GraphNode>,
    pub groups: Vec<GraphGroup>,
    pub edges: Vec<GraphEdge>,
}

/// Hashes the parts of a graph that layout depends on.
fn hash_graph(nodes: &[GraphNode], edges: &[GraphEdge], hasher: &mut DefaultHasher) {
    nodes.len().hash(hasher);
    for node in nodes {
        node.id.hash(hasher);
        f32::from(node.size.width).to_bits().hash(hasher);
        f32::from(node.size.height).to_bits().hash(hasher);
    }
    edges.len().hash(hasher);
    for edge in edges {
        (edge.from, edge.to, edge.style).hash(hasher);
    }
}

/// A node's layout spec: its size, with edges attached at its middle.
fn node_spec(node: &GraphNode) -> NodeSpec {
    let height = node.size.height.into();
    NodeSpec {
        id: node.id,
        width: node.size.width.into(),
        height,
        port: height / 2.0,
    }
}

/// The layout's edges, bundled by style.
fn edge_specs(edges: &[GraphEdge]) -> Vec<EdgeSpec> {
    edges
        .iter()
        .map(|e| EdgeSpec {
            from: e.from,
            to: e.to,
            bundle: e.style.bundle(),
        })
        .collect()
}

/// Lays out one flat graph.
fn layout_graph(nodes: &[GraphNode], edges: &[GraphEdge]) -> Layout {
    let nodes: Vec<NodeSpec> = nodes.iter().map(node_spec).collect();
    Layout::compute(&nodes, &edge_specs(edges), Spacing::default())
}

impl GraphModel {
    /// A hash of everything layout depends on: ids, sizes, edges and which groups are collapsed,
    /// but not labels or states.
    fn structure_hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        hash_graph(&self.nodes, &self.edges, &mut hasher);
        for group in &self.groups {
            (group.id, group.collapsed, group.has_footer()).hash(&mut hasher);
            if !group.collapsed {
                hash_graph(&group.nodes, &group.edges, &mut hasher);
            }
        }
        hasher.finish()
    }

    /// Lays out each expanded group's sub-graph, then the outer graph of nodes and group boxes.
    fn drawing(&self) -> Drawing {
        let inner: Vec<Option<Layout>> = self
            .groups
            .iter()
            .map(|g| {
                (!g.collapsed && !g.nodes.is_empty()).then(|| layout_graph(&g.nodes, &g.edges))
            })
            .collect();
        let specs: Vec<NodeSpec> = self
            .nodes
            .iter()
            .map(node_spec)
            .chain(self.groups.iter().zip(&inner).map(|(g, inner)| {
                let (width, height) = g.size(inner.as_ref());
                // Edges meet a box in its header row, which stays put as the box expands (D259).
                NodeSpec {
                    id: g.id,
                    width,
                    height,
                    port: HEADER / 2.0,
                }
            }))
            .collect();
        Drawing {
            outer: Layout::compute(&specs, &edge_specs(&self.edges), Spacing::default()),
            inner,
        }
    }

    /// Every edge's style, top-level and inside groups, by its ends.
    fn edge_styles(&self) -> std::collections::HashMap<(u64, u64), EdgeStyle> {
        self.edges
            .iter()
            .chain(self.groups.iter().flat_map(|g| &g.edges))
            .map(|edge| ((edge.from, edge.to), edge.style))
            .collect()
    }
}

/// A laid-out model.
#[derive(Clone, Debug, PartialEq)]
struct Drawing {
    /// The top-level nodes, then the groups, in model order.
    outer: Layout,
    /// Each group's sub-graph, in the group's own coordinates; `None` while collapsed or empty.
    inner: Vec<Option<Layout>>,
}

/// What a point of the graph falls on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    /// A top-level node or a node inside a group.
    Node(u64),
    /// A group's header, outside its toggle.
    Header(u64),
    /// A group's collapse toggle.
    Toggle(u64),
}

/// One drawn rect, in canvas units.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Rect {
    fn contains(&self, (px, py): (f32, f32)) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }
}

impl From<Placement> for Rect {
    fn from(p: Placement) -> Self {
        Self {
            x: p.x,
            y: p.y,
            width: p.width,
            height: p.height,
        }
    }
}

impl Drawing {
    /// The offset of group `g`'s sub-graph from the canvas origin.
    fn inner_origin(&self, nodes: usize, g: usize) -> (f32, f32) {
        let p = self.outer.nodes[nodes + g];
        (p.x + PAD, p.y + BODY_TOP)
    }

    /// The rect of node `n` of group `g`, in canvas units.
    fn member_rect(&self, nodes: usize, g: usize, n: usize) -> Option<Rect> {
        let inner = self.inner[g].as_ref()?;
        let (ox, oy) = self.inner_origin(nodes, g);
        let p = inner.nodes[n];
        Some(Rect {
            x: ox + p.x,
            y: oy + p.y,
            ..Rect::from(p)
        })
    }

    /// What `point`, in canvas units, falls on; the innermost thing wins.
    fn hit(&self, model: &GraphModel, point: (f32, f32)) -> Option<Hit> {
        let top = model.nodes.len();
        for (g, group) in model.groups.iter().enumerate() {
            let rect = Rect::from(self.outer.nodes[top + g]);
            if !rect.contains(point) {
                continue;
            }
            for (n, node) in group.nodes.iter().enumerate() {
                if self
                    .member_rect(top, g, n)
                    .is_some_and(|r| r.contains(point))
                {
                    return Some(Hit::Node(node.id));
                }
            }
            if point.1 <= rect.y + HEADER {
                return Some(if point.0 <= rect.x + TOGGLE {
                    Hit::Toggle(group.id)
                } else {
                    Hit::Header(group.id)
                });
            }
            return None;
        }
        let index = self.outer.node_at(point)?;
        (index < top).then(|| Hit::Node(model.nodes[index].id))
    }
}

/// What a [`GraphView`] tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphEvent {
    /// A node was clicked, or `enter` was pressed on the selected one.
    NodeClicked(u64),
    /// The pointer moved onto a node or a group's header, or off them.
    NodeHovered(Option<u64>),
    /// A group's header was clicked outside its toggle, or `enter` was pressed on the selected
    /// group.
    GroupClicked(u64),
    /// A group's collapse toggle was clicked. The app flips [`GraphGroup::collapsed`].
    GroupToggled(u64),
    /// A group's header was right-clicked at this window position, for a context menu.
    GroupMenu(u64, Point<Pixels>),
    /// Button `action` of a group's footer was clicked, pressed at this window position.
    GroupAction {
        group: u64,
        action: u32,
        at: Point<Pixels>,
    },
    /// In a view where anything can be edited, the user selected something else, or nothing.
    Selected(Option<GraphItem>),
    /// In an editable view, the user drew an edge that [`GraphModel::can_connect`]. The app adds
    /// it.
    Connect { from: u64, to: u64 },
    /// In an editable view, this was right-clicked at this window position, for a context menu. It
    /// is selected first.
    ItemMenu(GraphItem, Point<Pixels>),
    /// In an editable view, the user pressed `delete` with this selected. The app removes it.
    Delete(GraphItem),
}

/// A graph laid out left to right, with drag to pan, wheel or pinch to zoom around the cursor,
/// and arrow keys to move the selection along edges.
///
/// It fits the whole graph into view the first time it is drawn, whenever its view changes
/// size until the user pans or zooms, and again on [`fit`].
///
/// [`fit`]: GraphView::fit
pub struct GraphView {
    model: GraphModel,
    drawing: Drawing,
    structure: u64,
    viewport: Viewport,
    /// The view's bounds from the last paint, in window coordinates.
    bounds: Option<Bounds<Pixels>>,
    needs_fit: bool,
    /// The user has panned or zoomed since the last fit, so resizing keeps their view.
    moved: bool,
    selected: Option<u64>,
    hovered: Option<u64>,
    highlighted: Option<u64>,
    /// The pointer position of an ongoing pan.
    pan: Option<Point<Pixels>>,
    /// Whether the top level can be edited.
    whole: bool,
    /// Set while the user can edit some of the graph.
    editing: Option<edit::Editing>,
    /// What to bring into view once the view has been measured.
    focus_next: Option<u64>,
    /// Where the last press on a footer's button was.
    pressed: Point<Pixels>,
    focus: FocusHandle,
}

impl EventEmitter<GraphEvent> for GraphView {}

impl Focusable for GraphView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl GraphView {
    /// A view of `model`, laid out now and fitted to the view when first drawn.
    pub fn new(model: GraphModel, cx: &mut Context<Self>) -> Self {
        Self {
            drawing: model.drawing(),
            structure: model.structure_hash(),
            editing: model.has_editable_group().then(Default::default),
            model,
            viewport: Viewport::with_zoom_range(MIN_ZOOM, MAX_ZOOM),
            bounds: None,
            needs_fit: true,
            moved: false,
            selected: None,
            hovered: None,
            highlighted: None,
            pan: None,
            whole: false,
            focus_next: None,
            pressed: Point::default(),
            focus: cx.focus_handle(),
        }
    }

    /// Where the view was last painted, in window coordinates.
    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.bounds
    }

    /// The model being drawn.
    pub fn model(&self) -> &GraphModel {
        &self.model
    }

    /// The layout of the current model's top level, in unzoomed canvas units: its nodes, then
    /// its groups' boxes.
    pub fn layout(&self) -> &Layout {
        &self.drawing.outer
    }

    /// The layout of group `id`'s sub-graph, relative to the group's content origin, or `None`
    /// while it is collapsed or empty.
    pub fn group_layout(&self, id: u64) -> Option<&Layout> {
        let g = self.model.groups.iter().position(|g| g.id == id)?;
        self.drawing.inner[g].as_ref()
    }

    /// Replaces the model. Layout reruns only when ids, sizes, edges or collapsed groups
    /// changed.
    pub fn set_model(&mut self, model: GraphModel, cx: &mut Context<Self>) {
        let structure = model.structure_hash();
        let relaid = structure != self.structure;
        // Panning or zooming an empty view showed nothing, so it wasn't a choice of view.
        self.moved &= !self.model.is_empty();
        // The box being worked in stays where it is on the screen as the graph around it changes.
        let held = self.held_group(&model).and_then(|id| {
            let rect = self.rect_of(id)?;
            Some((id, rect))
        });
        if relaid {
            self.drawing = model.drawing();
            self.structure = structure;
        }
        self.model = model;
        if let Some((id, old)) = held
            && let Some(new) = self.rect_of(id)
        {
            self.viewport.scroll.x -= (new.x - old.x) * self.viewport.zoom;
            self.viewport.scroll.y -= (new.y - old.y) * self.viewport.zoom;
        }
        let model = &self.model;
        let known = |id: Option<u64>| id.filter(|id| model.contains(*id));
        let (selected, hovered, highlighted) = (
            known(self.selected),
            known(self.hovered),
            known(self.highlighted),
        );
        self.selected = selected;
        self.hovered = hovered;
        self.highlighted = highlighted;
        self.prune_editing();
        // Fitted here and not on the next paint, which would blank the graph for a frame.
        if let (Some(bounds), true) = (self.bounds, relaid && self.whole && !self.moved) {
            self.apply_fit(size(bounds.size.width.into(), bounds.size.height.into()));
            if let Some(id) = self.selected {
                self.reveal(id);
            }
        }
        cx.notify();
    }

    /// The id of the selected node.
    pub fn selected(&self) -> Option<u64> {
        self.selected
    }

    /// Selects the node with `id`, or clears the selection. Emits no event.
    pub fn select(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        self.selected = id;
        cx.notify();
    }

    /// Marks one node, such as the anchor of a neighbourhood, with an accent border.
    pub fn highlight(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        self.highlighted = id;
        cx.notify();
    }

    /// Zooms and scrolls so the whole graph shows.
    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.needs_fit = true;
        self.moved = false;
        cx.notify();
    }

    /// Brings node or group `id` into view at a size that can be read, if it isn't so already.
    pub fn focus_on(&mut self, id: u64, cx: &mut Context<Self>) {
        self.focus_next = Some(id);
        cx.notify();
    }

    /// Does what [`focus_on`](Self::focus_on) asked for.
    fn apply_focus(&mut self, id: u64, view: Size<f32>) {
        let Some(rect) = self.rect_of(id) else {
            return;
        };
        let margin = edit::REVEAL_MARGIN;
        let at = self.viewport.to_screen(point(rect.x, rect.y));
        let zoom = self.viewport.zoom;
        let inside = |at: f32, size: f32, view: f32| at >= 0.0 && at + size * zoom <= view;
        if zoom >= edit::MIN_FIT
            && inside(at.x, rect.width, view.width)
            && inside(at.y, rect.height, view.height)
        {
            return;
        }
        let zoom = ((view.width - 2.0 * margin) / rect.width)
            .min((view.height - 2.0 * margin) / rect.height)
            .clamp(edit::MIN_FIT, 1.0);
        // Centered, or from its start if it is larger than the view.
        let place =
            |at: f32, size: f32, view: f32| ((view - size * zoom) / 2.0).max(margin) - at * zoom;
        self.viewport.zoom = zoom;
        self.viewport.scroll = point(
            place(rect.x, rect.width, view.width),
            place(rect.y, rect.height, view.height),
        );
        self.moved = true;
    }

    fn extent(&self) -> Point<f32> {
        point(self.drawing.outer.width, self.drawing.outer.height)
    }

    fn apply_fit(&mut self, view: Size<f32>) {
        let mut fitted = self.viewport.fitted(self.extent(), view);
        if self.whole {
            fitted.zoom = fitted.zoom.max(edit::MIN_FIT);
        }
        // Center the graph in whatever room the fit leaves.
        fitted.scroll = point(
            ((view.width - self.drawing.outer.width * fitted.zoom) / 2.0).max(0.0),
            ((view.height - self.drawing.outer.height * fitted.zoom) / 2.0).max(0.0),
        );
        self.viewport = fitted;
        self.needs_fit = false;
    }

    /// What is under `position`, in window coordinates.
    fn hit_at(&self, position: Point<Pixels>) -> Option<Hit> {
        let local = position - self.bounds?.origin;
        let canvas = self
            .viewport
            .to_canvas(point(local.x.into(), local.y.into()));
        self.drawing.hit(&self.model, (canvas.x, canvas.y))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        if self.edit_mouse_down(event, cx) {
            return;
        }
        let event = match self.hit_at(event.position) {
            Some(Hit::Node(id)) => {
                self.choose(id, cx);
                GraphEvent::NodeClicked(id)
            }
            Some(Hit::Header(id)) => {
                self.choose(id, cx);
                GraphEvent::GroupClicked(id)
            }
            Some(Hit::Toggle(id)) => GraphEvent::GroupToggled(id),
            None => {
                self.pan = Some(event.position);
                return;
            }
        };
        cx.emit(event);
        cx.notify();
    }

    /// Selects node or group `id` for the user. Only an editable view says so.
    fn choose(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.pick(Some(GraphItem::Node(id)), cx);
        } else {
            self.selected = Some(id);
        }
    }

    /// A right-click on a group's header asks for its menu; elsewhere it does nothing.
    fn on_secondary_down(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_secondary_down(event, cx) {
            return;
        }
        if let Some(Hit::Header(id) | Hit::Toggle(id)) = self.hit_at(event.position) {
            self.selected = Some(id);
            cx.emit(GraphEvent::GroupMenu(id, event.position));
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.edit_mouse_move(event, cx) {
            return;
        }
        if let Some(last) = self.pan {
            if event.pressed_button != Some(MouseButton::Left) {
                self.pan = None;
                return;
            }
            let delta = event.position - last;
            self.viewport.scroll.x += f32::from(delta.x);
            self.viewport.scroll.y += f32::from(delta.y);
            self.moved |= delta != Point::default();
            self.pan = Some(event.position);
            cx.notify();
            return;
        }
        let hovered = self.hit_at(event.position).map(|hit| match hit {
            Hit::Node(id) | Hit::Header(id) | Hit::Toggle(id) => id,
        });
        let hovered = self.hovered_by_port(event.position).or(hovered);
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.emit(GraphEvent::NodeHovered(hovered));
            cx.notify();
        }
    }

    fn zoom_at(&mut self, factor: f32, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.bounds else {
            return;
        };
        let anchor = position - bounds.origin;
        self.moved = true;
        self.viewport.zoom_around(
            self.viewport.zoom * factor,
            point(anchor.x.into(), anchor.y.into()),
        );
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        // A finger's pan moves the view with it, as a drag with the mouse does; zooming is the
        // pinch's.
        if matches!(event.source, ScrollSource::Touch) {
            self.viewport.scroll.x += f32::from(delta.x);
            self.viewport.scroll.y += f32::from(delta.y);
            self.moved |= delta != Point::default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.zoom_at(wheel_zoom_factor(delta.y.into()), event.position, cx);
        // The wheel zooms the graph, so whatever it sits in doesn't scroll as well.
        cx.stop_propagation();
    }

    fn on_pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_at(1.0 + event.delta, event.position, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.edit_key_down(event, cx) {
            cx.stop_propagation();
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "enter" {
            if let Some(id) = self.selected {
                let is_group = self.model.groups.iter().any(|g| g.id == id);
                cx.emit(if is_group {
                    GraphEvent::GroupClicked(id)
                } else {
                    GraphEvent::NodeClicked(id)
                });
            }
            return;
        }
        let Some(direction) = Step::from_key(key) else {
            return;
        };
        let next = match self.selected {
            // Moves within whichever layout holds the selection: the top level, or a group's.
            Some(id) => {
                let (layout, ids) = self.scope_of(id);
                ids.iter()
                    .position(|&i| i == id)
                    .and_then(|from| step(layout, &ids, from, direction))
                    .map(|to| ids[to])
            }
            None => self.top_ids().first().copied(),
        };
        if let Some(next) = next {
            self.choose(next, cx);
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// The ids of the top level, in layout order: nodes, then groups.
    fn top_ids(&self) -> Vec<u64> {
        self.model
            .nodes
            .iter()
            .map(|n| n.id)
            .chain(self.model.groups.iter().map(|g| g.id))
            .collect()
    }

    /// The layout holding `id` and the ids of that layout, in its order.
    fn scope_of(&self, id: u64) -> (&Layout, Vec<u64>) {
        for (g, group) in self.model.groups.iter().enumerate() {
            if let Some(inner) = &self.drawing.inner[g]
                && group.nodes.iter().any(|n| n.id == id)
            {
                return (inner, group.nodes.iter().map(|n| n.id).collect());
            }
        }
        (&self.drawing.outer, self.top_ids())
    }

    /// The screen rect of `rect`, if any of it is in view.
    fn on_screen(&self, rect: Rect) -> Option<(Point<f32>, Size<f32>)> {
        let zoom = self.viewport.zoom;
        let at = self.viewport.to_screen(point(rect.x, rect.y));
        let size = size(rect.width * zoom, rect.height * zoom);
        if let Some(bounds) = self.bounds {
            let view = bounds.size;
            let off = at.x >= f32::from(view.width)
                || at.y >= f32::from(view.height)
                || at.x + size.width <= 0.0
                || at.y + size.height <= 0.0;
            if off {
                return None;
            }
        }
        Some((at, size))
    }

    /// Every node to draw, top-level and inside expanded groups, with its canvas rect.
    fn node_rects(&self) -> Vec<(&GraphNode, Rect)> {
        let top = self.model.nodes.len();
        let mut out: Vec<(&GraphNode, Rect)> = self
            .model
            .nodes
            .iter()
            .zip(&self.drawing.outer.nodes)
            .map(|(node, p)| (node, Rect::from(*p)))
            .collect();
        for (g, group) in self.model.groups.iter().enumerate() {
            for (n, node) in group.nodes.iter().enumerate() {
                if let Some(rect) = self.drawing.member_rect(top, g, n) {
                    out.push((node, rect));
                }
            }
        }
        out
    }

    fn render_node(&self, node: &GraphNode, rect: Rect, theme: &Theme) -> Option<gpui::Div> {
        let (at, size) = self.on_screen(rect)?;
        let selected = self.selected == Some(node.id);
        let link = self.link_state(node.id);
        let border = if self.highlighted == Some(node.id) || link == edit::LinkState::Target {
            theme.line_color
        } else if selected {
            theme.text_secondary
        } else {
            theme.border_primary
        };
        let bg = if selected || self.hovered == Some(node.id) {
            theme.selection_bg
        } else {
            theme.bg_elevated
        };
        let node_div = div()
            .absolute()
            .left(px(at.x))
            .top(px(at.y))
            .w(px(size.width))
            .h(px(size.height))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(6.0))
            .px(ui_px(8.0))
            .rounded(ui_px(CONTROL_RADIUS))
            .border_1()
            .border_color(border)
            .bg(bg)
            .when(link == edit::LinkState::Refused, |node| {
                node.opacity(edit::REFUSED_OPACITY)
            })
            .overflow_hidden()
            .text_size(ui_px(12.0))
            .text_color(theme.text_primary)
            .when_some(node.state, |row, tone| {
                row.child(
                    div()
                        .flex_none()
                        .size(ui_px(8.0))
                        .rounded_full()
                        .bg(theme.state_color(tone)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(node.label.clone()),
            )
            .when_some(node.detail.clone(), |row, detail| {
                row.child(
                    div()
                        .flex_none()
                        // A long detail leaves the label some room.
                        .max_w(gpui::relative(0.6))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(ui_px(11.0))
                        .text_color(theme.text_tertiary)
                        .child(detail),
                )
            });
        Some(node_div)
    }

    /// The border color of an item, by focus and then by `state`.
    fn border(&self, id: u64, state: Option<StateTone>, theme: &Theme) -> Hsla {
        if self.highlighted == Some(id) {
            theme.focus_ring()
        } else if self.selected == Some(id) {
            theme.text_tertiary
        } else if let Some(tone) = state {
            theme.state_color(tone)
        } else {
            theme.border_primary
        }
    }

    /// A group's footer: its buttons, with the note between them.
    fn render_footer(
        &self,
        group: &GraphGroup,
        footer: &GroupFooter,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let button = |b: &GroupButton| {
            let (group, action) = (group.id, b.id);
            let (bg, border, hover) = match b.primary {
                true => {
                    let accent = theme.line_color;
                    (Theme::dim(accent, 0.15), accent, Theme::dim(accent, 0.3))
                }
                false => (theme.bg_elevated, theme.border_primary, theme.selection_bg),
            };
            div()
                .id(SharedString::from(format!("group-{group}-{action}")))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(ui_px(6.0))
                .h(ui_px(24.0))
                .min_w(ui_px(24.0))
                .when(b.label.is_some(), |d| d.px(ui_px(8.0)))
                .rounded(ui_px(CONTROL_RADIUS))
                .border_1()
                .border_color(border)
                .bg(bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .text_size(ui_px(12.0))
                .text_color(theme.text_primary)
                .children(b.icon.map(|i| i.svg(12.0, theme.text_secondary)))
                .children(b.label.clone())
                .when(b.menu, |d| {
                    d.child(crate::Icon::ChevronDown.svg(10.0, theme.text_tertiary))
                })
                .when_some(b.tooltip.clone(), |d, tip| {
                    d.tooltip(move |_, cx| crate::TooltipText::build(tip.clone(), cx))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        // Neither a pan nor a click on the graph, which would clear the selection.
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        this.pressed = event.position;
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let at = this.pressed;
                    cx.emit(GraphEvent::GroupAction { group, action, at });
                }))
        };
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(FOOTER * self.viewport.zoom))
            .px(ui_px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(6.0))
            .border_t_1()
            .border_color(theme.border_primary)
            .children(footer.start.iter().map(button))
            .child(
                div()
                    .id(SharedString::from(format!("group-{}-note", group.id)))
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(ui_px(11.0))
                    .when_some(footer.note.clone(), |d, (tone, note)| {
                        let tip = note.clone();
                        d.text_color(theme.state_color(tone))
                            .child(note)
                            .tooltip(move |_, cx| crate::TooltipText::build(tip.clone(), cx))
                    }),
            )
            .children(footer.end.iter().map(button))
    }

    /// A group's border, header and footer. Its fill is painted under the edges, with them.
    fn render_group(&self, g: usize, theme: &Theme, cx: &Context<Self>) -> Option<gpui::Div> {
        let group = &self.model.groups[g];
        let rect = Rect::from(self.drawing.outer.nodes[self.model.nodes.len() + g]);
        let (at, size) = self.on_screen(rect)?;
        let zoom = self.viewport.zoom;
        let header_bg = if self.hovered == Some(group.id) {
            theme.selection_bg
        } else {
            gpui::transparent_black()
        };
        let chevron = if group.collapsed {
            crate::Icon::ChevronRight
        } else {
            crate::Icon::ChevronDown
        };
        let header = div()
            .w_full()
            .h(px(HEADER * zoom))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(6.0))
            .pr(ui_px(8.0))
            .rounded_t(ui_px(GROUP_RADIUS))
            .bg(header_bg)
            .text_size(ui_px(12.0))
            .text_color(theme.text_primary)
            .child(
                div()
                    .flex_none()
                    .w(px(TOGGLE * zoom))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(chevron.svg(12.0, theme.text_secondary)),
            )
            .when_some(group.state, |row, tone| {
                row.child(
                    div()
                        .flex_none()
                        .size(ui_px(8.0))
                        .rounded_full()
                        .bg(theme.state_color(tone)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(group.label.clone()),
            )
            .when_some(group.badge.clone(), |row, badge| {
                row.child(
                    div()
                        .flex_none()
                        .px(ui_px(6.0))
                        .rounded(ui_px(crate::row::PILL_RADIUS))
                        .border_1()
                        .border_color(theme.border_primary)
                        .text_size(ui_px(11.0))
                        .text_color(theme.text_secondary)
                        .child(badge),
                )
            })
            .when_some(group.detail.clone(), |row, detail| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(ui_px(11.0))
                        .text_color(theme.text_tertiary)
                        .child(detail),
                )
            });
        Some(
            div()
                .absolute()
                .left(px(at.x))
                .top(px(at.y))
                .w(px(size.width))
                .h(px(size.height))
                .rounded(ui_px(GROUP_RADIUS))
                .border_1()
                .border_color(self.border(group.id, group.state, theme))
                .overflow_hidden()
                .child(header)
                .children(
                    group
                        .footer
                        .as_ref()
                        .filter(|_| group.has_footer())
                        .map(|f| self.render_footer(group, f, theme, cx)),
                ),
        )
    }

    /// Each group's fill, painted under the edges so the edges inside it show.
    fn group_fills(&self, theme: &Theme) -> Vec<(Bounds<f32>, Hsla)> {
        let top = self.model.nodes.len();
        self.model
            .groups
            .iter()
            .enumerate()
            .filter_map(|(g, group)| {
                let (at, size) = self.on_screen(Rect::from(self.drawing.outer.nodes[top + g]))?;
                let fill = match group.state {
                    Some(tone) => Theme::dim(theme.state_color(tone), 0.06),
                    None => theme.bg_primary,
                };
                Some((Bounds::new(at, size), fill))
            })
            .collect()
    }

    /// The edges as they are painted, in view-local screen pixels: every layout's segments and
    /// arrows once, dim, then the full routes of the edges touching the focus on top, brighter
    /// (D264, D265). The top level comes first, then each expanded group's, offset into its box.
    fn edge_paint(&self, theme: &Theme) -> EdgePaint {
        let styles = self.model.edge_styles();
        let focus = self.hovered.or(self.selected);
        let top = self.model.nodes.len();
        let offset = |g: usize| self.drawing.inner_origin(top, g);
        let layouts: Vec<(&Layout, (f32, f32))> =
            std::iter::once((&self.drawing.outer, (0.0, 0.0)))
                .chain(
                    self.drawing
                        .inner
                        .iter()
                        .enumerate()
                        .filter_map(|(g, inner)| Some((inner.as_ref()?, offset(g)))),
                )
                .collect();
        let screen = |points: &[(f32, f32)], (dx, dy): (f32, f32)| {
            points
                .iter()
                .map(|&(x, y)| self.viewport.to_screen(point(x + dx, y + dy)))
                .collect::<Vec<_>>()
        };
        let dashed = |bundle: u32| bundle == EdgeStyle::Dashed.bundle();
        let mut paint = EdgePaint::default();
        for &(layout, at) in &layouts {
            paint
                .dim
                .lines
                .extend(layout.segments.iter().map(|s| Stroke {
                    points: screen(&s.points, at),
                    dashed: dashed(s.bundle),
                    color: theme.axis_color,
                }));
            paint
                .dim
                .arrows
                .extend(layout.arrows.iter().map(|a| ArrowMark {
                    tip: screen(&[a.at], at)[0],
                    color: theme.axis_color,
                }));
        }
        self.paint_editing(theme, &mut paint);
        let Some(focus) = focus else {
            return paint;
        };
        for &(layout, at) in &layouts {
            for route in layout
                .routes
                .iter()
                .filter(|r| r.from == focus || r.to == focus)
            {
                let style = styles
                    .get(&(route.from, route.to))
                    .copied()
                    .unwrap_or_default();
                let points = screen(&route.points, at);
                if let Some(&tip) = points.last() {
                    paint.focus.arrows.push(ArrowMark {
                        tip,
                        color: theme.text_secondary,
                    });
                }
                paint.focus.lines.push(Stroke {
                    points,
                    dashed: style == EdgeStyle::Dashed,
                    color: theme.text_secondary,
                });
            }
        }
        paint
    }
}

impl GraphModel {
    fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.groups.is_empty()
    }

    /// Whether a node or group has `id`.
    fn contains(&self, id: u64) -> bool {
        self.nodes.iter().any(|n| n.id == id)
            || self
                .groups
                .iter()
                .any(|g| g.id == id || g.nodes.iter().any(|n| n.id == id))
    }
}

/// The edges as they are painted: every edge dim, then the focused node's edges on top.
#[derive(Default)]
struct EdgePaint {
    dim: EdgeLayer,
    focus: EdgeLayer,
}

/// Lines, then the arrowheads over their ends.
#[derive(Default)]
struct EdgeLayer {
    lines: Vec<Stroke>,
    arrows: Vec<ArrowMark>,
}

/// One polyline as it is painted, in view-local screen pixels, its corners rounded.
struct Stroke {
    points: Vec<Point<f32>>,
    dashed: bool,
    color: Hsla,
}

/// An arrowhead pointing right, its tip on a target's port.
struct ArrowMark {
    tip: Point<f32>,
    color: Hsla,
}

/// The index of the node under `local`, a point relative to the view's origin.
pub fn hit_test(layout: &Layout, viewport: Viewport, local: Point<Pixels>) -> Option<usize> {
    let canvas = viewport.to_canvas(point(local.x.into(), local.y.into()));
    layout.node_at((canvas.x, canvas.y))
}

/// A direction the arrow keys move the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Along an outgoing edge.
    Forward,
    /// Along an incoming edge.
    Back,
    /// To the neighbour above in the same layer.
    Up,
    /// To the neighbour below in the same layer.
    Down,
}

impl Step {
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "right" => Some(Self::Forward),
            "left" => Some(Self::Back),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

/// The index of the node an arrow key moves the selection to from node `from`. `ids` are the
/// node ids in layout order. Along edges it picks the neighbour nearest in height, so the
/// selection follows what the eye follows.
fn step(layout: &Layout, ids: &[u64], from: usize, direction: Step) -> Option<usize> {
    let here = layout.nodes[from];
    let center = |p: &Placement| p.y + p.height / 2.0;
    match direction {
        Step::Up | Step::Down => {
            let order = match direction {
                Step::Up => here.order.checked_sub(1)?,
                _ => here.order + 1,
            };
            layout
                .nodes
                .iter()
                .position(|p| p.layer == here.layer && p.order == order)
        }
        Step::Forward | Step::Back => {
            let neighbours = layout.routes.iter().filter_map(|route| {
                let (near, far) = match direction {
                    Step::Forward => (route.from, route.to),
                    _ => (route.to, route.from),
                };
                (near == ids[from]).then_some(far)
            });
            neighbours
                .filter_map(|id| ids.iter().position(|&candidate| candidate == id))
                .min_by(|&a, &b| {
                    let da = (center(&layout.nodes[a]) - center(&here)).abs();
                    let db = (center(&layout.nodes[b]) - center(&here)).abs();
                    da.total_cmp(&db)
                })
        }
    }
}

/// How far along a quarter circle's tangent its cubic Bézier control points sit, as a fraction
/// of the radius.
const ARC_HANDLE: f32 = 0.5523;

/// Paints `lines` offset by `origin`, batching neighbours of one look into one path.
fn paint_lines(lines: &[Stroke], origin: Point<Pixels>, zoom: f32, window: &mut Window) {
    let width = px((1.5 * zoom).clamp(1.0, 2.0));
    let radius = Spacing::default().corner * zoom;
    for batch in lines.chunk_by(|a, b| a.dashed == b.dashed && a.color == b.color) {
        let mut path = PathBuilder::stroke(width);
        if batch[0].dashed {
            path = path.dash_array(&[px(4.0), px(3.0)]);
        }
        for line in batch {
            trace(&mut path, &line.points, radius, origin);
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, batch[0].color);
        }
    }
}

/// Adds an orthogonal polyline to `path`, each corner an arc of up to `radius` (D258).
///
/// An arc takes at most half of a piece that has corners at both ends, and all of an end piece,
/// so a corner piece whose legs are its radius rounds fully.
fn trace(path: &mut PathBuilder, points: &[Point<f32>], radius: f32, origin: Point<Pixels>) {
    let [first, .., last] = points else {
        return;
    };
    let at = |p: Point<f32>| origin + point(px(p.x), px(p.y));
    let length = |a: Point<f32>, b: Point<f32>| (b.x - a.x).abs() + (b.y - a.y).abs();
    let toward = |a: Point<f32>, b: Point<f32>| {
        let l = length(a, b).max(f32::EPSILON);
        point((b.x - a.x) / l, (b.y - a.y) / l)
    };
    path.move_to(at(*first));
    let n = points.len();
    for i in 1..n - 1 {
        let (prev, here, next) = (points[i - 1], points[i], points[i + 1]);
        let share = |end: bool| if end { 1.0 } else { 0.5 };
        let r = radius
            .min(length(prev, here) * share(i == 1))
            .min(length(here, next) * share(i + 1 == n - 1));
        let (din, dout) = (toward(prev, here), toward(here, next));
        let a = point(here.x - din.x * r, here.y - din.y * r);
        let b = point(here.x + dout.x * r, here.y + dout.y * r);
        path.line_to(at(a));
        let k = r * ARC_HANDLE;
        path.cubic_bezier_to(
            at(b),
            at(point(a.x + din.x * k, a.y + din.y * k)),
            at(point(b.x - dout.x * k, b.y - dout.y * k)),
        );
    }
    path.line_to(at(*last));
}

/// Paints an arrowhead pointing right with its tip at `mark.tip`, offset by `origin`.
fn paint_arrow(mark: &ArrowMark, origin: Point<Pixels>, zoom: f32, window: &mut Window) {
    let at = |p: Point<f32>| origin + point(px(p.x), px(p.y));
    let length = ARROW * zoom.clamp(0.5, 1.0);
    let tip = mark.tip;
    let mut head = PathBuilder::fill();
    head.add_polygon(
        &[
            at(tip),
            at(point(tip.x - length, tip.y - length / 2.0)),
            at(point(tip.x - length, tip.y + length / 2.0)),
        ],
        true,
    );
    if let Ok(head) = head.build() {
        window.paint_path(head, mark.color);
    }
}

impl Render for GraphView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let zoom = self.viewport.zoom;
        // Until the canvas has measured the view and fitted the graph to it, the viewport is a
        // placeholder: drawing with it would flash the graph in the corner for a frame.
        let (edges, fills, groups, nodes, ports) = if self.needs_fit {
            Default::default()
        } else {
            // Group boxes first, so the nodes inside them draw on top.
            let groups: Vec<_> = (0..self.model.groups.len())
                .filter_map(|g| self.render_group(g, &theme, cx))
                .collect();
            let nodes: Vec<_> = self
                .node_rects()
                .into_iter()
                .filter_map(|(node, rect)| self.render_node(node, rect, &theme))
                .collect();
            (
                self.edge_paint(&theme),
                self.group_fills(&theme),
                groups,
                nodes,
                self.render_ports(&theme),
            )
        };
        let view = cx.entity().downgrade();
        let touch_view = view.clone();
        div()
            .id("graph-view")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.bg_secondary)
            .when_some(self.edit_cursor(), |view, cursor| view.cursor(cursor))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_secondary_down))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.pan = None;
                    this.edit_mouse_up(cx);
                }),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let redraw = view
                            .update(cx, |view, _| {
                                let size =
                                    size(bounds.size.width.into(), bounds.size.height.into());
                                let resized = view.bounds.map(|b| b.size) != Some(bounds.size);
                                view.bounds = Some(bounds);
                                // A window resize or a panel opening beside the graph fits it
                                // again, unless the user has moved the view since.
                                if resized && !view.moved && (view.whole || view.editing.is_none())
                                {
                                    view.needs_fit = true;
                                }
                                let fit = view.needs_fit && size.width > 0.0;
                                if fit {
                                    view.apply_fit(size);
                                }
                                // What opens beside an editor is about its selection, so it
                                // mustn't cover it.
                                if resized
                                    && view.editing.is_some()
                                    && let Some(id) = view.selected
                                {
                                    view.reveal(id);
                                }
                                let focus =
                                    (size.width > 0.0).then(|| view.focus_next.take()).flatten();
                                if let Some(id) = focus {
                                    view.apply_focus(id, size);
                                }
                                fit || resized || focus.is_some()
                            })
                            .unwrap_or(false);
                        // A notify while the window draws is dropped, which left a fresh fit
                        // waiting for some unrelated event to show; ask for the next frame.
                        if redraw {
                            let view = view.clone();
                            window.on_next_frame(move |_, cx| {
                                view.update(cx, |_, cx| cx.notify()).ok();
                            });
                        }
                        (
                            bounds.origin,
                            window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        )
                    },
                    move |_, (origin, hitbox), window, _| {
                        // A touch drag is offered to the whole window; only one that lands on
                        // this view, with nothing over it, is the view's to take.
                        let view = touch_view.clone();
                        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble
                                || (event.phase == TouchPhase::Started
                                    && !hitbox.is_hovered(window))
                            {
                                return;
                            }
                            let claimed = view
                                .update(cx, |view, cx| view.edit_touch_drag(event, cx))
                                .unwrap_or(false);
                            if claimed {
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                        });
                        let radius = px(GROUP_RADIUS * zoom);
                        for (bounds, color) in &fills {
                            let bounds = Bounds::new(
                                origin + point(px(bounds.origin.x), px(bounds.origin.y)),
                                size(px(bounds.size.width), px(bounds.size.height)),
                            );
                            window.paint_quad(gpui::fill(bounds, *color).corner_radii(radius));
                        }
                        for layer in [&edges.dim, &edges.focus] {
                            paint_lines(&layer.lines, origin, zoom, window);
                            for arrow in &layer.arrows {
                                paint_arrow(arrow, origin, zoom, window);
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(Zoomed::new(
                zoom,
                div()
                    .absolute()
                    .size_full()
                    .children(groups)
                    .children(nodes)
                    .children(ports),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain() -> Layout {
        let nodes: Vec<NodeSpec> = [10, 20, 30, 40]
            .map(|id| NodeSpec {
                id,
                width: 100.0,
                height: 30.0,
                port: 15.0,
            })
            .to_vec();
        // 10 -> 20 -> 40 and 10 -> 30 -> 40: two nodes share the middle layer.
        let edges = [(10, 20), (10, 30), (20, 40), (30, 40)].map(|(from, to)| EdgeSpec {
            from,
            to,
            bundle: 0,
        });
        Layout::compute(&nodes, &edges, Spacing::default())
    }

    fn edge(from: u64, to: u64) -> GraphEdge {
        GraphEdge {
            from,
            to,
            style: EdgeStyle::Solid,
        }
    }

    /// A lone node feeding an expanded group of two tasks, which feeds a collapsed group.
    fn grouped() -> GraphModel {
        GraphModel {
            nodes: vec![GraphNode::new(1, "solo")],
            groups: vec![
                GraphGroup {
                    nodes: vec![GraphNode::new(10, "a"), GraphNode::new(11, "b")],
                    edges: vec![edge(10, 11)],
                    ..GraphGroup::new(2, "job")
                },
                GraphGroup {
                    collapsed: true,
                    nodes: vec![GraphNode::new(20, "hidden")],
                    ..GraphGroup::new(3, "other")
                },
            ],
            edges: vec![edge(1, 2), edge(2, 3)],
        }
    }

    #[test]
    fn groups_are_boxes_around_their_sub_graph() {
        let model = grouped();
        let d = model.drawing();
        let (solo, job, other) = (d.outer.nodes[0], d.outer.nodes[1], d.outer.nodes[2]);
        assert_eq!((solo.layer, job.layer, other.layer), (0, 1, 2));
        let inner = d.inner[0].as_ref().unwrap();
        assert_eq!(job.width, (inner.width + 2.0 * PAD).max(GROUP_MIN_WIDTH));
        assert_eq!(job.height, BODY_TOP + inner.height + PAD);
        // Both tasks sit inside the box, below its header, laid out left to right.
        let (a, b) = (
            d.member_rect(1, 0, 0).unwrap(),
            d.member_rect(1, 0, 1).unwrap(),
        );
        for r in [a, b] {
            assert!(r.x >= job.x + PAD && r.x + r.width <= job.x + job.width);
            assert!(r.y >= job.y + BODY_TOP && r.y + r.height <= job.y + job.height);
        }
        assert!(b.x > a.x);
        // A collapsed group is its header alone, and lays nothing out inside.
        assert!(d.inner[1].is_none());
        assert_eq!((other.width, other.height), (GROUP_MIN_WIDTH, HEADER));
        assert_eq!(d.member_rect(1, 1, 0), None);
    }

    #[test]
    fn hits_prefer_the_innermost_item() {
        let model = grouped();
        let d = model.drawing();
        let center = |r: Rect| (r.x + r.width / 2.0, r.y + r.height / 2.0);
        let job = Rect::from(d.outer.nodes[1]);
        assert_eq!(
            d.hit(&model, center(d.member_rect(1, 0, 0).unwrap())),
            Some(Hit::Node(10))
        );
        assert_eq!(
            d.hit(&model, (job.x + TOGGLE / 2.0, job.y + HEADER / 2.0)),
            Some(Hit::Toggle(2))
        );
        assert_eq!(
            d.hit(&model, (job.x + job.width - 4.0, job.y + HEADER / 2.0)),
            Some(Hit::Header(2))
        );
        // Empty room inside the box is background, so a drag there pans.
        assert_eq!(d.hit(&model, (job.x + 2.0, job.y + job.height - 2.0)), None);
        assert_eq!(
            d.hit(&model, center(Rect::from(d.outer.nodes[0]))),
            Some(Hit::Node(1))
        );
        // The collapsed group's hidden node can't be hit.
        let other = Rect::from(d.outer.nodes[2]);
        assert_eq!(
            d.hit(&model, (other.x + other.width - 4.0, other.y + 4.0)),
            Some(Hit::Header(3))
        );
    }

    #[test]
    fn collapsing_relays_out_but_relabelling_does_not() {
        let model = grouped();
        let mut relabelled = model.clone();
        relabelled.groups[0].label = "renamed".into();
        relabelled.groups[0].state = Some(StateTone::Failure);
        assert_eq!(model.structure_hash(), relabelled.structure_hash());
        let mut collapsed = model.clone();
        collapsed.groups[0].collapsed = true;
        assert_ne!(model.structure_hash(), collapsed.structure_hash());
        assert!(
            collapsed.contains(11),
            "a collapsed group's nodes still belong to it"
        );
    }

    #[test]
    fn hit_testing_goes_through_the_viewport() {
        let layout = chain();
        let first = layout.nodes[0];
        let viewport = Viewport {
            zoom: 0.5,
            scroll: point(20.0, 10.0),
            ..Viewport::with_zoom_range(MIN_ZOOM, MAX_ZOOM)
        };
        let center = viewport.to_screen(point(
            first.x + first.width / 2.0,
            first.y + first.height / 2.0,
        ));
        assert_eq!(
            hit_test(&layout, viewport, point(px(center.x), px(center.y))),
            Some(0)
        );
        assert_eq!(hit_test(&layout, viewport, point(px(5.0), px(1.0))), None);
    }
}
