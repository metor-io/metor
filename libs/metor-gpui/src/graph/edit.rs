//! Editing a graph in place: selecting edges, drawing new ones from a node's ports, and asking
//! for what is selected to be deleted.
//!
//! The app owns the model. The view says what the user wants through [`GraphEvent`], and the app
//! answers with a new model, so an edit the app refuses leaves nothing to take back. Either the
//! top level can be edited, or the inside of some groups.

use std::collections::HashSet;

use gpui::{
    Context, CursorStyle, KeyDownEvent, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    TouchDragEvent, TouchPhase, point, prelude::*, px,
};

use super::{
    ArrowMark, EdgePaint, GraphEdge, GraphEvent, GraphModel, GraphNode, GraphView, Hit, Layout,
    Rect, Stroke,
};
use crate::{Theme, ui_px};

/// Radius around a port that grabs it, in screen pixels at zoom 1 or more.
const PORT_REACH: f32 = 10.0;
/// Radius around a port that a touch grabs, in screen pixels at any zoom: a fingertip covers more
/// than a pointer and can't aim at a port drawn smaller as the graph zooms out.
const TOUCH_PORT_REACH: f32 = 22.0;
/// Diameter of a port's mark at zoom 1.
const PORT_SIZE: f32 = 10.0;
/// How far from an edge a click still picks it, in screen pixels.
const EDGE_REACH: f32 = 6.0;
/// How far the pointer moves before a press is a drag, in screen pixels.
const SLOP: f32 = 3.0;
/// How far a touch moves before a press on a port is a drag, in screen pixels: fingers jitter more.
const TOUCH_SLOP: f32 = 8.0;
/// Room left around a node scrolled into view, in screen pixels.
pub(super) const REVEAL_MARGIN: f32 = 16.0;
/// The furthest an editable graph zooms out to fit, so its labels stay readable. A larger one
/// scrolls to what is selected instead.
pub(super) const MIN_FIT: f32 = 0.6;
/// Opacity of the nodes a connection being drawn can't reach.
pub(super) const REFUSED_OPACITY: f32 = 0.4;

/// Something an editable graph can select: a node, or an edge by its ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphItem {
    Node(u64),
    Edge { from: u64, to: u64 },
}

/// The side of a node a connection is drawn from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Port {
    /// The left side, where edges enter.
    In,
    /// The right side, where edges leave.
    Out,
}

/// A connection being drawn.
#[derive(Clone, Copy, Debug)]
struct Link {
    node: u64,
    port: Port,
    /// Where the press began and where the pointer is, in window coordinates.
    start: Point<Pixels>,
    pointer: Point<Pixels>,
    /// How far the pointer moves before the press is a drag.
    slop: f32,
    /// Whether the pointer has left the press's slop, which makes it a drag and not a click.
    dragged: bool,
    /// The node under the pointer, if it can be the other end.
    target: Option<u64>,
}

impl Link {
    /// A connection pressed out of `node`'s `port` at `start`, not yet dragged past `slop`.
    fn new(node: u64, port: Port, start: Point<Pixels>, slop: f32) -> Self {
        Self {
            node,
            port,
            start,
            pointer: start,
            slop,
            dragged: false,
            target: None,
        }
    }

    /// The edge between the drawn node and `other`, as `(from, to)`.
    fn ends(&self, other: u64) -> (u64, u64) {
        match self.port {
            Port::Out => (self.node, other),
            Port::In => (other, self.node),
        }
    }
}

/// The state of a view that edits its graph.
#[derive(Clone, Debug, Default)]
pub(super) struct Editing {
    /// The selected edge. A selected node is the view's own.
    edge: Option<(u64, u64)>,
    hovered_edge: Option<(u64, u64)>,
    over_port: bool,
    link: Option<Link>,
    /// Where a press on the background began, until it moves far enough to pan.
    press: Option<Point<Pixels>>,
}

/// Whether `b` is further from `a` than `slop`, a press's jitter.
fn past_slop(a: Point<Pixels>, b: Point<Pixels>, slop: f32) -> bool {
    let d = b - a;
    f32::from(d.x).hypot(d.y.into()) > slop
}

/// Distance from `p` to the nearest point of a polyline.
fn distance(points: &[(f32, f32)], p: (f32, f32)) -> f32 {
    points
        .windows(2)
        .map(|w| {
            let ((ax, ay), (bx, by)) = (w[0], w[1]);
            let (dx, dy) = (bx - ax, by - ay);
            let length = dx * dx + dy * dy;
            let t = if length > 0.0 {
                (((p.0 - ax) * dx + (p.1 - ay) * dy) / length).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (p.0 - ax - t * dx).hypot(p.1 - ay - t * dy)
        })
        .fold(f32::INFINITY, f32::min)
}

/// A part of the graph that can be edited: the top level, or the inside of a group.
struct Scope<'a> {
    nodes: &'a [GraphNode],
    layout: &'a Layout,
    /// Where its layout starts on the canvas.
    origin: (f32, f32),
}

impl GraphModel {
    /// Whether the inside of some group can be edited.
    pub(super) fn has_editable_group(&self) -> bool {
        self.groups.iter().any(|g| g.editable)
    }

    /// The nodes beside node `id` and the edges between them: the top level's, or its group's.
    fn level_of(&self, id: u64) -> Option<(&[GraphNode], &[GraphEdge])> {
        std::iter::once((&self.nodes, &self.edges))
            .chain(self.groups.iter().map(|g| (&g.nodes, &g.edges)))
            .find(|(nodes, _)| nodes.iter().any(|n| n.id == id))
            .map(|(nodes, edges)| (nodes.as_slice(), edges.as_slice()))
    }

    /// Whether an edge from `from` to `to` can be added: both are top-level nodes or in the same
    /// group, it isn't there already, and it makes no cycle.
    pub fn can_connect(&self, from: u64, to: u64) -> bool {
        let Some((nodes, edges)) = self.level_of(from) else {
            return false;
        };
        if !nodes.iter().any(|n| n.id == to) || edges.iter().any(|e| (e.from, e.to) == (from, to)) {
            return false;
        }
        // It makes a cycle when `from` can already be reached from `to`.
        let mut seen = HashSet::new();
        let mut stack = vec![to];
        while let Some(at) = stack.pop() {
            if at == from {
                return false;
            }
            if seen.insert(at) {
                stack.extend(edges.iter().filter(|e| e.from == at).map(|e| e.to));
            }
        }
        true
    }
}

impl GraphView {
    /// Lets the user edit the graph. Nodes show ports to draw edges from, edges can be selected,
    /// and the view emits [`GraphEvent::Selected`], [`GraphEvent::Connect`] and
    /// [`GraphEvent::Delete`].
    ///
    /// The view also follows the graph as it grows: it fits it again after each change of
    /// structure until the user pans or zooms. Once the graph doesn't fit, or the user has moved
    /// the view, it scrolls to what is selected.
    pub fn editable(mut self) -> Self {
        self.whole = true;
        self.editing = Some(Editing::default());
        self
    }

    /// The parts of the graph that can be edited now.
    fn scopes(&self) -> Vec<Scope<'_>> {
        let mut scopes = Vec::new();
        if self.whole {
            scopes.push(Scope {
                nodes: &self.model.nodes,
                layout: &self.drawing.outer,
                origin: (0.0, 0.0),
            });
        }
        let top = self.model.nodes.len();
        for (g, group) in self.model.groups.iter().enumerate() {
            if let (true, Some(layout)) = (group.editable, &self.drawing.inner[g]) {
                scopes.push(Scope {
                    nodes: &group.nodes,
                    layout,
                    origin: self.drawing.inner_origin(top, g),
                });
            }
        }
        scopes
    }

    /// Whether node `id` can be edited.
    fn can_edit(&self, id: u64) -> bool {
        self.scopes()
            .iter()
            .any(|s| s.nodes.iter().any(|n| n.id == id))
    }

    /// The route of edge `ends` on the canvas, if it can be edited.
    fn edge_route(&self, ends: (u64, u64)) -> Option<Vec<(f32, f32)>> {
        self.scopes().iter().find_map(|s| {
            let route = s.layout.routes.iter().find(|r| (r.from, r.to) == ends)?;
            Some(s.place(&route.points))
        })
    }

    /// The group to keep in place as the model changes to `next`: the editable one that the
    /// selection is in, or else the first.
    pub(super) fn held_group(&self, next: &GraphModel) -> Option<u64> {
        let mut editable = self
            .model
            .groups
            .iter()
            .filter(|g| g.editable && next.contains(g.id));
        let first = editable.clone().next()?;
        let selected = self
            .selected
            .and_then(|id| editable.find(|g| g.id == id || g.nodes.iter().any(|n| n.id == id)));
        Some(selected.unwrap_or(first).id)
    }

    /// The selected node or edge.
    pub fn selection(&self) -> Option<GraphItem> {
        let edge = self.editing.as_ref().and_then(|e| e.edge);
        edge.map(|(from, to)| GraphItem::Edge { from, to })
            .or(self.selected.map(GraphItem::Node))
    }

    /// Selects `item`, or nothing, and scrolls a selected node into view. Emits no event.
    ///
    /// Edges can be selected only in an [`editable`](Self::editable) view.
    pub fn select_item(&mut self, item: Option<GraphItem>, cx: &mut Context<Self>) {
        let (node, edge) = match item {
            Some(GraphItem::Node(id)) => (Some(id), None),
            Some(GraphItem::Edge { from, to }) => (None, Some((from, to))),
            None => (None, None),
        };
        self.selected = node;
        if let Some(editing) = &mut self.editing {
            editing.edge = edge;
        }
        if let Some(id) = node {
            self.reveal(id);
        }
        cx.notify();
    }

    /// Selects `item` for the user, and says so if it wasn't selected.
    pub(super) fn pick(&mut self, item: Option<GraphItem>, cx: &mut Context<Self>) {
        if self.selection() != item {
            self.select_item(item, cx);
            cx.emit(GraphEvent::Selected(item));
        }
    }

    /// Scrolls node or group `id` into view, if it isn't there.
    pub(super) fn reveal(&mut self, id: u64) {
        let (Some(bounds), Some(rect)) = (self.bounds, self.rect_of(id)) else {
            return;
        };
        let zoom = self.viewport.zoom;
        let extent = self.extent();
        let fits = extent.x * zoom <= bounds.size.width.into()
            && extent.y * zoom <= bounds.size.height.into();
        if self.whole && fits && !self.moved {
            return;
        }
        let at = self.viewport.to_screen(point(rect.x, rect.y));
        // A node larger than the view shows its start.
        let shift = |at: f32, size: f32, view: f32| {
            let end = (view - REVEAL_MARGIN - at - size).min(0.0);
            end.max(REVEAL_MARGIN - at)
                .min((REVEAL_MARGIN - at).max(0.0))
        };
        self.viewport.scroll.x += shift(at.x, rect.width * zoom, bounds.size.width.into());
        self.viewport.scroll.y += shift(at.y, rect.height * zoom, bounds.size.height.into());
    }

    /// The canvas rect of node or group `id`, unless it is inside a collapsed group.
    pub(super) fn rect_of(&self, id: u64) -> Option<Rect> {
        if let Some(index) = self.top_ids().iter().position(|&i| i == id) {
            return Some(Rect::from(self.drawing.outer.nodes[index]));
        }
        let top = self.model.nodes.len();
        self.model.groups.iter().enumerate().find_map(|(g, group)| {
            let n = group.nodes.iter().position(|n| n.id == id)?;
            self.drawing.member_rect(top, g, n)
        })
    }

    /// Where `port` of node `id` is, in view-local screen pixels.
    fn port_at(&self, id: u64, port: Port) -> Option<Point<f32>> {
        let rect = self.rect_of(id)?;
        let x = match port {
            Port::In => rect.x,
            Port::Out => rect.x + rect.width,
        };
        Some(
            self.viewport
                .to_screen(point(x, rect.y + rect.height / 2.0)),
        )
    }

    /// `position`, in window coordinates, relative to the view.
    fn local(&self, position: Point<Pixels>) -> Option<Point<f32>> {
        let local = position - self.bounds?.origin;
        Some(point(local.x.into(), local.y.into()))
    }

    /// How far from a port the pointer still grabs it, in screen pixels: less as the graph zooms
    /// out, so neighbouring ports stay apart.
    fn pointer_reach(&self) -> f32 {
        PORT_REACH * self.viewport.zoom.min(1.0)
    }

    /// The port within `reach` screen pixels of `position`. The nearest wins.
    fn port_under(&self, position: Point<Pixels>, reach: f32) -> Option<(u64, Port)> {
        let local = self.local(position)?;
        self.scopes()
            .iter()
            .flat_map(|s| s.nodes)
            .flat_map(|n| [(n.id, Port::In), (n.id, Port::Out)])
            .filter_map(|(id, port)| {
                let at = self.port_at(id, port)?;
                let away = (at.x - local.x).hypot(at.y - local.y);
                (away <= reach).then_some(((id, port), away))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(port, _)| port)
    }

    /// The edge under `position`. Where edges share a line, the one after the selected edge, so
    /// clicking again reaches each of them.
    fn edge_under(&self, position: Point<Pixels>) -> Option<(u64, u64)> {
        let local = self.local(position)?;
        let at = self.viewport.to_canvas(local);
        let reach = EDGE_REACH / self.viewport.zoom;
        let near: Vec<(u64, u64)> = self
            .scopes()
            .iter()
            .flat_map(|s| s.layout.routes.iter().map(move |r| (s, r)))
            .filter(|(s, r)| distance(&s.place(&r.points), (at.x, at.y)) <= reach)
            .map(|(_, r)| (r.from, r.to))
            .collect();
        let selected = self.editing.as_ref().and_then(|e| e.edge);
        let next = near
            .iter()
            .position(|e| Some(*e) == selected)
            .map_or(0, |i| (i + 1) % near.len());
        near.get(next).copied()
    }

    /// The node under `position` that can be edited.
    fn node_under(&self, position: Point<Pixels>) -> Option<u64> {
        match self.hit_at(position)? {
            Hit::Node(id) => self.can_edit(id).then_some(id),
            Hit::Header(_) | Hit::Toggle(_) => None,
        }
    }

    /// Starts a connection at a port, or selects an edge. Returns whether the press was either.
    pub(super) fn edit_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing.is_none() {
            return false;
        }
        let port = self.port_under(event.position, self.pointer_reach());
        let hit = self.hit_at(event.position);
        let edge = (port.is_none() && hit.is_none())
            .then(|| self.edge_under(event.position))
            .flatten();
        let Some(editing) = &mut self.editing else {
            return false;
        };
        if let Some((node, port)) = port {
            editing.link = Some(Link::new(node, port, event.position, SLOP));
        } else if let Some((from, to)) = edge {
            self.pick(Some(GraphItem::Edge { from, to }), cx);
        } else {
            editing.press = hit.is_none().then_some(event.position);
            return false;
        }
        cx.notify();
        true
    }

    /// Asks for the menu of the node or edge under the pointer. Returns whether there was one.
    pub(super) fn edit_secondary_down(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing.is_none() {
            return false;
        }
        let node = self
            .node_under(event.position)
            .or(self.hovered_by_port(event.position));
        let item = match node {
            Some(id) => Some(GraphItem::Node(id)),
            None if self.hit_at(event.position).is_some() => None,
            None => self
                .edge_under(event.position)
                .map(|(from, to)| GraphItem::Edge { from, to }),
        };
        let Some(item) = item else {
            return false;
        };
        self.pick(Some(item), cx);
        cx.emit(GraphEvent::ItemMenu(item, event.position));
        cx.stop_propagation();
        true
    }

    /// Moves the connection being drawn, or tracks what the pointer is over. Returns whether the
    /// view should do nothing more with the event.
    pub(super) fn edit_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editing) = &mut self.editing else {
            return false;
        };
        if let Some(press) = editing.press {
            if event.dragging() && !past_slop(press, event.position, SLOP) {
                return true;
            }
            editing.press = None;
            return false;
        }
        if editing.link.is_none() {
            if self.pan.is_none() {
                self.hover(event.position, cx);
            }
            return false;
        }
        // The button came up outside the view.
        if !event.dragging() {
            editing.link = None;
            cx.notify();
            return false;
        }
        self.drag_link(event.position, cx);
        true
    }

    /// Moves the end of the connection being drawn to `position`, and finds what it would join.
    fn drag_link(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(mut link) = self.editing.as_ref().and_then(|e| e.link) else {
            return;
        };
        link.pointer = position;
        link.dragged |= past_slop(link.start, position, link.slop);
        link.target = self.node_under(position).filter(|&other| {
            let (from, to) = link.ends(other);
            self.model.can_connect(from, to)
        });
        if let Some(editing) = &mut self.editing {
            editing.link = Some(link);
        }
        cx.notify();
    }

    /// Handles a direct touch drag. One that starts on a port draws a connection, as a mouse
    /// drag from the port does, and a release without a drag is a tap on its node. Returns
    /// whether the view claims the touch: one anywhere else is left to pan the view.
    ///
    /// Only ports claim a touch. gpui offers the drag when the finger lands, before it can be a
    /// long press, so claiming a touch on a node would take away the long press that opens its
    /// menu; a node's body is also where a pan most often starts. A long press on a port opens
    /// nothing, which its node's long press makes up for.
    pub(super) fn edit_touch_drag(
        &mut self,
        event: &TouchDragEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing.is_none() {
            return false;
        }
        let drawing = self.editing.as_ref().is_some_and(|e| e.link.is_some());
        match event.phase {
            TouchPhase::Started => {
                let Some((node, port)) = self.port_under(event.start_position, TOUCH_PORT_REACH)
                else {
                    return false;
                };
                if let Some(editing) = &mut self.editing {
                    editing.press = None;
                    editing.link = Some(Link::new(node, port, event.start_position, TOUCH_SLOP));
                }
                cx.notify();
                true
            }
            TouchPhase::Moved if drawing => {
                self.drag_link(event.position, cx);
                true
            }
            TouchPhase::Ended if drawing => {
                self.drag_link(event.position, cx);
                self.edit_mouse_up(cx);
                true
            }
            TouchPhase::Cancelled if drawing => {
                if let Some(editing) = &mut self.editing {
                    editing.link = None;
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// Tracks the port or edge under the pointer.
    fn hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let over_port = self.port_under(position, self.pointer_reach()).is_some();
        let edge = (!over_port && self.hit_at(position).is_none())
            .then(|| self.edge_under(position))
            .flatten();
        if let Some(editing) = &mut self.editing
            && (editing.over_port, editing.hovered_edge) != (over_port, edge)
        {
            (editing.over_port, editing.hovered_edge) = (over_port, edge);
            cx.notify();
        }
    }

    /// Finishes the connection being drawn, or the click that began one or a pan.
    pub(super) fn edit_mouse_up(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        let (link, press) = (editing.link.take(), editing.press.take());
        match link {
            Some(link) if link.dragged => {
                if let Some(target) = link.target {
                    let (from, to) = link.ends(target);
                    cx.emit(GraphEvent::Connect { from, to });
                }
            }
            Some(link) => {
                self.pick(Some(GraphItem::Node(link.node)), cx);
                cx.emit(GraphEvent::NodeClicked(link.node));
            }
            None if press.is_some() => self.pick(None, cx),
            None => {}
        }
        cx.notify();
    }

    /// Handles `delete` and `escape`. Returns whether the key did something.
    pub(super) fn edit_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        // What can't be edited is selected too, but keeps these keys for the app.
        let selection = self.selection().filter(|item| match *item {
            GraphItem::Node(id) => self.can_edit(id),
            GraphItem::Edge { .. } => true,
        });
        let Some(editing) = &mut self.editing else {
            return false;
        };
        match (event.keystroke.key.as_str(), selection) {
            ("escape", _) if editing.link.is_some() => {
                editing.link = None;
                cx.notify();
            }
            ("escape", Some(_)) => self.pick(None, cx),
            ("delete" | "backspace", Some(item)) => cx.emit(GraphEvent::Delete(item)),
            _ => return false,
        }
        true
    }

    /// Drops what the model no longer has from the editing state, after a new one is set.
    pub(super) fn prune_editing(&mut self) {
        let model = &self.model;
        if !self.whole && !model.has_editable_group() {
            self.editing = None;
        } else {
            self.editing.get_or_insert_default();
        }
        let styles = model.edge_styles();
        let has = |edge: &(u64, u64)| styles.contains_key(edge);
        if let Some(editing) = &mut self.editing {
            editing.edge = editing.edge.filter(has);
            editing.hovered_edge = editing.hovered_edge.filter(has);
            editing.link = editing.link.filter(|l| model.contains(l.node));
            if let Some(link) = &mut editing.link {
                link.target = None;
            }
        }
    }

    /// The node a port's reach keeps hovered, as a port sticks out of its node.
    pub(super) fn hovered_by_port(&self, position: Point<Pixels>) -> Option<u64> {
        self.editing.as_ref()?;
        self.port_under(position, self.pointer_reach())
            .map(|(id, _)| id)
    }

    /// The pointer's shape over the view.
    pub(super) fn edit_cursor(&self) -> Option<CursorStyle> {
        let editing = self.editing.as_ref()?;
        let link = editing.link.filter(|l| l.dragged);
        Some(if link.is_some_and(|l| l.target.is_none()) {
            CursorStyle::OperationNotAllowed
        } else if link.is_some() || editing.over_port {
            CursorStyle::Crosshair
        } else if self.hovered.is_some() || editing.hovered_edge.is_some() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Arrow
        })
    }

    /// Whether the connection being drawn would end on node `id`, or can't.
    pub(super) fn link_state(&self, id: u64) -> LinkState {
        let link = self.editing.as_ref().and_then(|e| e.link);
        let Some(link) = link.filter(|l| l.dragged) else {
            return LinkState::None;
        };
        let (from, to) = link.ends(id);
        if link.target == Some(id) {
            LinkState::Target
        } else if link.node == id || self.model.can_connect(from, to) {
            LinkState::None
        } else {
            LinkState::Refused
        }
    }

    /// The ports of the node under the pointer, or of the one a connection is drawn from.
    pub(super) fn render_ports(&self, theme: &Theme) -> Vec<gpui::Div> {
        let Some(editing) = &self.editing else {
            return Vec::new();
        };
        let ports = match &editing.link {
            Some(link) => vec![(link.node, link.port)],
            None => self
                .hovered
                .or(self.selected)
                .filter(|&id| self.can_edit(id))
                .map(|id| vec![(id, Port::In), (id, Port::Out)])
                .unwrap_or_default(),
        };
        let size = PORT_SIZE * self.viewport.zoom;
        ports
            .into_iter()
            .filter_map(|(id, port)| self.port_at(id, port))
            .map(|at| {
                gpui::div()
                    .absolute()
                    .left(px(at.x - size / 2.0))
                    .top(px(at.y - size / 2.0))
                    .size(ui_px(PORT_SIZE))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.line_color)
                    .bg(theme.bg_elevated)
            })
            .collect()
    }

    /// Adds the hovered and selected edges, then the connection being drawn, to `paint`.
    pub(super) fn paint_editing(&self, theme: &Theme, paint: &mut EdgePaint) {
        let Some(editing) = &self.editing else {
            return;
        };
        let marked = [
            (editing.hovered_edge, theme.text_secondary),
            (editing.edge, theme.line_color),
        ];
        for (edge, color) in marked {
            let Some(route) = edge.and_then(|ends| self.edge_route(ends)) else {
                continue;
            };
            let points = route
                .iter()
                .map(|&(x, y)| self.viewport.to_screen(point(x, y)))
                .collect();
            paint.focus.push_route(points, color);
        }
        let Some(link) = editing.link.filter(|l| l.dragged) else {
            return;
        };
        let other = match link.port {
            Port::Out => Port::In,
            Port::In => Port::Out,
        };
        let near = self.port_at(link.node, link.port);
        // It snaps to the port of a node it can end on.
        let far = match link.target {
            Some(id) => self.port_at(id, other),
            None => self.local(link.pointer),
        };
        let (Some(near), Some(far)) = (near, far) else {
            return;
        };
        let (start, end) = match link.port {
            Port::Out => (near, far),
            Port::In => (far, near),
        };
        let middle = (start.x + end.x) / 2.0;
        let points = vec![start, point(middle, start.y), point(middle, end.y), end];
        let color = match link.target {
            Some(_) => theme.line_color,
            None => theme.text_secondary,
        };
        paint.focus.push_route(points, color);
    }
}

impl Scope<'_> {
    /// `points` of its layout on the canvas.
    fn place(&self, points: &[(f32, f32)]) -> Vec<(f32, f32)> {
        let (dx, dy) = self.origin;
        points.iter().map(|&(x, y)| (x + dx, y + dy)).collect()
    }
}

/// How a node takes part in the connection being drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkState {
    None,
    Target,
    /// It can't be the other end.
    Refused,
}

impl super::EdgeLayer {
    /// Adds a whole solid route with its arrowhead.
    fn push_route(&mut self, points: Vec<Point<f32>>, color: gpui::Hsla) {
        if let Some(&tip) = points.last() {
            self.arrows.push(ArrowMark { tip, color });
        }
        self.lines.push(Stroke {
            points,
            dashed: false,
            color,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{
        Entity, Modifiers, MouseButton, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext,
        TouchEvent, TouchId, VisualTestContext,
    };

    use super::super::{EdgeStyle, GraphEdge, GraphGroup, GraphNode, GroupButton, GroupFooter};
    use super::*;

    fn model(nodes: u64, edges: &[(u64, u64)]) -> GraphModel {
        GraphModel {
            nodes: (1..=nodes)
                .map(|id| GraphNode::new(id, format!("n{id}")))
                .collect(),
            edges: edges
                .iter()
                .map(|&(from, to)| GraphEdge {
                    from,
                    to,
                    style: EdgeStyle::Solid,
                })
                .collect(),
            ..GraphModel::default()
        }
    }

    type Events = Rc<RefCell<Vec<GraphEvent>>>;

    /// An editable view of `model` in a window, and the events it emits, without the hovers.
    fn editor(
        model: GraphModel,
        cx: &mut TestAppContext,
    ) -> (Entity<GraphView>, Events, &mut VisualTestContext) {
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, cx| GraphView::new(model, cx).editable());
        let events = Events::default();
        let log = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &GraphEvent, _| {
                if !matches!(event, GraphEvent::NodeHovered(_)) {
                    log.borrow_mut().push(*event);
                }
            })
            .detach()
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (view, events, cx)
    }

    fn window_point(view: &GraphView, local: Point<f32>) -> Point<Pixels> {
        view.bounds.unwrap().origin + point(px(local.x), px(local.y))
    }

    fn port(
        view: &Entity<GraphView>,
        id: u64,
        port: Port,
        cx: &mut VisualTestContext,
    ) -> Point<Pixels> {
        view.read_with(cx, |v, _| window_point(v, v.port_at(id, port).unwrap()))
    }

    fn center(view: &Entity<GraphView>, id: u64, cx: &mut VisualTestContext) -> Point<Pixels> {
        view.read_with(cx, |v, _| {
            let r = v.rect_of(id).unwrap();
            let middle = point(r.x + r.width / 2.0, r.y + r.height / 2.0);
            window_point(v, v.viewport.to_screen(middle))
        })
    }

    fn drag(from: Point<Pixels>, to: Point<Pixels>, cx: &mut VisualTestContext) {
        cx.simulate_mouse_move(from, None, Modifiers::default());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    }

    /// Finger `id` down at `from`, moved to `to` in two steps, then lifted there.
    fn swipe(id: u64, from: Point<Pixels>, to: Point<Pixels>, cx: &mut VisualTestContext) {
        let steps = [
            (TouchPhase::Started, from),
            (TouchPhase::Moved, from + (to - from) / 2.0),
            (TouchPhase::Moved, to),
            (TouchPhase::Ended, to),
        ];
        for (phase, position) in steps {
            cx.simulate_event(TouchEvent {
                id: TouchId(id),
                phase,
                position,
                predicted_position: None,
                force: None,
            });
        }
    }

    /// The view's scroll and zoom.
    fn view_of(view: &Entity<GraphView>, cx: &mut VisualTestContext) -> (Point<f32>, f32) {
        view.read_with(cx, |v, _| (v.viewport.scroll, v.viewport.zoom))
    }

    #[test]
    fn connections_that_repeat_or_make_a_cycle_are_refused() {
        let m = model(4, &[(1, 2), (2, 3)]);
        assert!(m.can_connect(1, 3));
        assert!(m.can_connect(3, 4) && m.can_connect(4, 1));
        assert!(!m.can_connect(1, 2), "there already");
        assert!(!m.can_connect(1, 1), "itself");
        assert!(!m.can_connect(3, 1), "a cycle");
        assert!(!m.can_connect(1, 9), "unknown");
    }

    #[test]
    fn distance_is_to_the_nearest_piece() {
        let l = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)];
        assert_eq!(distance(&l, (5.0, 3.0)), 3.0);
        assert_eq!(distance(&l, (12.0, 5.0)), 2.0);
        assert_eq!(distance(&l, (10.0, 14.0)), 4.0);
    }

    #[gpui::test]
    fn dragging_between_ports_asks_for_an_edge(cx: &mut TestAppContext) {
        let (view, events, cx) = editor(model(3, &[(1, 2)]), cx);
        // From the right side of 2 to anywhere on 3, then from the left side of 3 back to 1.
        let (from, to) = (port(&view, 2, Port::Out, cx), center(&view, 3, cx));
        drag(from, to, cx);
        let (from, to) = (port(&view, 3, Port::In, cx), center(&view, 1, cx));
        drag(from, to, cx);
        assert_eq!(
            events.take(),
            [
                GraphEvent::Connect { from: 2, to: 3 },
                GraphEvent::Connect { from: 1, to: 3 }
            ]
        );
        // One that would make a cycle, and one dropped on nothing.
        let (from, to) = (port(&view, 2, Port::Out, cx), center(&view, 1, cx));
        drag(from, to, cx);
        drag(from, from + point(px(5.0), px(150.0)), cx);
        assert_eq!(events.take(), []);
    }

    #[gpui::test]
    fn clicks_and_keys_move_the_selection(cx: &mut TestAppContext) {
        let (view, events, cx) = editor(model(2, &[(1, 2)]), cx);
        let edge = GraphItem::Edge { from: 1, to: 2 };
        let (a, b) = (port(&view, 1, Port::Out, cx), port(&view, 2, Port::In, cx));
        cx.simulate_click(a + (b - a) / 2.0, Modifiers::default());
        assert_eq!(events.take(), [GraphEvent::Selected(Some(edge))]);
        cx.simulate_keystrokes("delete");
        assert_eq!(events.take(), [GraphEvent::Delete(edge)]);
        // A press on a port without a drag is a click on its node.
        cx.simulate_click(a, Modifiers::default());
        assert_eq!(
            events.take(),
            [
                GraphEvent::Selected(Some(GraphItem::Node(1))),
                GraphEvent::NodeClicked(1)
            ]
        );
        cx.simulate_keystrokes("right");
        assert_eq!(
            events.take(),
            [GraphEvent::Selected(Some(GraphItem::Node(2)))]
        );
        cx.simulate_keystrokes("escape escape");
        assert_eq!(events.take(), [GraphEvent::Selected(None)]);
        // A click on the background clears the selection; a pan doesn't.
        let node = center(&view, 1, cx);
        cx.simulate_click(node, Modifiers::default());
        events.take();
        let empty = node + point(px(0.0), px(120.0));
        drag(empty, empty + point(px(40.0), px(0.0)), cx);
        assert_eq!(events.take(), []);
        cx.simulate_click(empty, Modifiers::default());
        assert_eq!(events.take(), [GraphEvent::Selected(None)]);
    }

    #[gpui::test]
    fn a_touch_from_a_port_draws_a_connection(cx: &mut TestAppContext) {
        let (view, events, cx) = editor(model(3, &[(1, 2)]), cx);
        let (from, to) = (port(&view, 2, Port::Out, cx), center(&view, 3, cx));
        let before = view_of(&view, cx);
        swipe(1, from, to, cx);
        assert_eq!(events.take(), [GraphEvent::Connect { from: 2, to: 3 }]);
        assert_eq!(view_of(&view, cx), before, "a claimed touch doesn't pan");
        // A finger is less precise than a pointer: a touch a little off the port still takes it,
        // and lifting it without a drag taps the node.
        let near = port(&view, 1, Port::Out, cx) + point(px(12.0), px(4.0));
        swipe(2, near, near + point(px(2.0), px(1.0)), cx);
        assert_eq!(
            events.take(),
            [
                GraphEvent::Selected(Some(GraphItem::Node(1))),
                GraphEvent::NodeClicked(1)
            ]
        );
    }

    #[gpui::test]
    fn a_touch_elsewhere_pans_and_the_wheel_zooms(cx: &mut TestAppContext) {
        let (view, events, cx) = editor(model(3, &[(1, 2)]), cx);
        let node = center(&view, 1, cx);
        let empty = node + point(px(0.0), px(120.0));
        for (id, from) in [(1, empty), (2, node)] {
            let (scroll, zoom) = view_of(&view, cx);
            swipe(id, from, from + point(px(60.0), px(0.0)), cx);
            let (moved, zoomed) = view_of(&view, cx);
            assert!(moved.x > scroll.x, "{moved:?} after {scroll:?}");
            assert_eq!(zoomed, zoom, "a pan doesn't zoom");
        }
        assert_eq!(events.take(), []);
        let (_, zoom) = view_of(&view, cx);
        cx.simulate_event(ScrollEvent {
            position: empty,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-50.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        assert_ne!(view_of(&view, cx).1, zoom, "the wheel zooms");
    }

    #[gpui::test]
    fn a_read_only_graph_never_claims_a_touch(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, cx| GraphView::new(model(2, &[(1, 2)]), cx));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let from = view.read_with(cx, |v, _| window_point(v, v.port_at(1, Port::Out).unwrap()));
        let (scroll, _) = view_of(&view, cx);
        swipe(1, from, from + point(px(60.0), px(0.0)), cx);
        assert!(view_of(&view, cx).0.x > scroll.x, "the touch pans");
    }

    #[gpui::test]
    fn right_clicks_ask_for_a_menu(cx: &mut TestAppContext) {
        let (view, events, cx) = editor(model(2, &[(1, 2)]), cx);
        let node = center(&view, 2, cx);
        let (a, b) = (port(&view, 1, Port::Out, cx), port(&view, 2, Port::In, cx));
        let right = |at, cx: &mut VisualTestContext| {
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        };
        right(node, cx);
        let item = GraphItem::Node(2);
        assert_eq!(
            events.take(),
            [
                GraphEvent::Selected(Some(item)),
                GraphEvent::ItemMenu(item, node)
            ]
        );
        let middle = a + (b - a) / 2.0;
        right(middle, cx);
        let item = GraphItem::Edge { from: 1, to: 2 };
        assert_eq!(
            events.take(),
            [
                GraphEvent::Selected(Some(item)),
                GraphEvent::ItemMenu(item, middle)
            ]
        );
        right(node + point(px(0.0), px(120.0)), cx);
        assert_eq!(events.take(), []);
    }

    /// A job of two tasks, then an editable group of `stages`, then another job.
    fn plan(stages: u64, edges: &[(u64, u64)]) -> GraphModel {
        let group = |id: u64, inside: GraphModel| GraphGroup {
            nodes: inside.nodes,
            edges: inside.edges,
            ..GraphGroup::new(id, format!("g{id}"))
        };
        let mut job = group(100, model(2, &[]));
        job.nodes[0].id = 101;
        job.nodes[1].id = 102;
        let submit = GroupButton {
            id: 7,
            label: Some("Submit".into()),
            ..GroupButton::default()
        };
        let gate = GraphGroup {
            editable: true,
            footer: Some(GroupFooter {
                end: vec![submit],
                ..GroupFooter::default()
            }),
            ..group(200, model(stages, edges))
        };
        GraphModel {
            groups: vec![job, gate, GraphGroup::new(300, "after")],
            edges: model(0, &[(100, 200), (200, 300)]).edges,
            ..GraphModel::default()
        }
    }

    fn grouped(
        model: GraphModel,
        cx: &mut TestAppContext,
    ) -> (Entity<GraphView>, Events, &mut VisualTestContext) {
        let (view, events, cx) = editor(model, cx);
        view.update(cx, |v, cx| {
            v.whole = false;
            v.fit(cx);
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (view, events, cx)
    }

    #[gpui::test]
    fn only_the_editable_group_can_be_edited(cx: &mut TestAppContext) {
        let (view, events, cx) = grouped(plan(3, &[(1, 2)]), cx);
        let (from, to) = (port(&view, 2, Port::Out, cx), center(&view, 3, cx));
        drag(from, to, cx);
        assert_eq!(events.take(), [GraphEvent::Connect { from: 2, to: 3 }]);
        // Not to another group, nor between its nodes.
        let outside = center(&view, 101, cx);
        drag(from, outside, cx);
        assert_eq!(events.take(), []);
        view.read_with(cx, |v, _| assert!(!v.can_edit(101) && !v.can_edit(200)));

        let (a, b) = (port(&view, 1, Port::Out, cx), port(&view, 2, Port::In, cx));
        cx.simulate_click(a + (b - a) / 2.0, Modifiers::default());
        let edge = GraphItem::Edge { from: 1, to: 2 };
        assert_eq!(events.take(), [GraphEvent::Selected(Some(edge))]);
        cx.simulate_keystrokes("delete");
        assert_eq!(events.take(), [GraphEvent::Delete(edge)]);

        // A task is selected as it is clicked, but isn't for this to delete.
        cx.simulate_click(outside, Modifiers::default());
        cx.simulate_keystrokes("delete escape");
        assert_eq!(
            events.take(),
            [
                GraphEvent::Selected(Some(GraphItem::Node(101))),
                GraphEvent::NodeClicked(101)
            ]
        );
    }

    #[gpui::test]
    fn footer_buttons_are_clicks_of_their_own(cx: &mut TestAppContext) {
        let (view, events, cx) = grouped(plan(1, &[]), cx);
        let at = view.read_with(cx, |v, _| {
            let r = v.rect_of(200).unwrap();
            let corner = point(r.x + r.width - 20.0, r.y + r.height - 18.0);
            window_point(v, v.viewport.to_screen(corner))
        });
        cx.simulate_click(at, Modifiers::default());
        assert_eq!(
            events.take(),
            [GraphEvent::GroupAction {
                group: 200,
                action: 7,
                at
            }]
        );
    }

    /// Working in a group doesn't move it, though the graph around it is laid out again.
    #[gpui::test]
    fn the_edited_group_stays_in_place(cx: &mut TestAppContext) {
        let (view, _, cx) = grouped(plan(1, &[]), cx);
        let corner = |v: &GraphView| {
            let r = v.rect_of(200).unwrap();
            v.viewport.to_screen(point(r.x, r.y))
        };
        view.update(cx, |v, cx| {
            let (before, zoom) = (corner(v), v.viewport.zoom);
            let mut next = plan(4, &[(1, 2), (2, 3)]);
            next.groups[0]
                .nodes
                .extend(model(12, &[]).nodes.into_iter().map(|n| GraphNode {
                    id: n.id + 110,
                    ..n
                }));
            let tall = v.rect_of(200).unwrap();
            v.set_model(next.clone(), cx);
            assert_ne!(v.rect_of(200).unwrap(), tall);
            let after = corner(v);
            assert!((after.x - before.x).abs() < 0.01 && (after.y - before.y).abs() < 0.01);
            assert_eq!(v.viewport.zoom, zoom);
            // So too when it can't be edited any more.
            next.groups[1].editable = false;
            next.groups[1].collapsed = true;
            v.set_model(next, cx);
            assert!((corner(v).y - before.y).abs() < 0.01);
            assert!(v.editing.is_none());
        });
    }

    #[gpui::test]
    fn focus_brings_a_group_into_view(cx: &mut TestAppContext) {
        let (view, _, cx) = grouped(plan(3, &[(1, 2), (2, 3)]), cx);
        view.update(cx, |v, cx| {
            let middle = v.bounds.unwrap().center();
            v.zoom_at(0.1, middle, cx);
            v.focus_on(200, cx);
        });
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            let zoom = v.viewport.zoom;
            assert!((MIN_FIT..=1.0).contains(&zoom), "{zoom}");
            let at = v.port_at(1, Port::In).unwrap();
            assert!(at.x > 0.0 && at.y > 0.0);
            v.focus_on(200, cx);
        });
        let before = view.read_with(cx, |v, _| v.viewport.scroll);
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.viewport.scroll, before, "already there")
        });
    }

    /// Scrolling a page moves the wheel over the view, which zoomed it out with nothing to see.
    #[gpui::test]
    fn zooming_an_empty_view_is_forgotten(cx: &mut TestAppContext) {
        let (view, _, cx) = editor(GraphModel::default(), cx);
        view.update(cx, |v, cx| {
            let middle = v.bounds.unwrap().center();
            v.zoom_at(0.1, middle, cx);
            v.set_model(model(2, &[(1, 2)]), cx);
            assert_eq!(v.viewport.zoom, 1.0);
            // With something to see, it is the user's choice.
            v.zoom_at(0.5, middle, cx);
            v.set_model(model(3, &[(1, 2)]), cx);
            assert_eq!(v.viewport.zoom, 0.5);
        });
    }

    #[gpui::test]
    fn the_view_follows_a_growing_graph(cx: &mut TestAppContext) {
        let chain = |n: u64| {
            let edges: Vec<_> = (1..n).map(|i| (i, i + 1)).collect();
            model(n, &edges)
        };
        let (view, _, cx) = editor(chain(1), cx);
        let shown = |view: &GraphView, id: u64| {
            let (at, view_size) = (
                view.port_at(id, Port::Out).unwrap(),
                view.bounds.unwrap().size,
            );
            at.x > 0.0 && at.x <= f32::from(view_size.width)
        };
        view.update(cx, |v, cx| {
            v.set_model(chain(3), cx);
            assert!(!v.needs_fit, "it refits without a blank frame");
            assert!(shown(v, 1) && shown(v, 3));
            // Too long to fit and still be read.
            v.set_model(chain(20), cx);
            assert_eq!(v.viewport.zoom, MIN_FIT);
            assert!(!shown(v, 20));
            v.select_item(Some(GraphItem::Node(20)), cx);
            assert!(shown(v, 20));
            // Once the user has moved the view, only the selection is followed.
            v.zoom_at(4.0, v.bounds.unwrap().origin, cx);
            v.set_model(chain(21), cx);
            assert!(!shown(v, 21));
            v.select_item(Some(GraphItem::Node(21)), cx);
            assert!(shown(v, 21));
            v.select_item(Some(GraphItem::Node(1)), cx);
            assert!(shown(v, 1));
        });
    }
}
