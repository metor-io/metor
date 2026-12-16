//! Orthogonal routing of a placed layered graph (plan 24, D253).
//!
//! This follows Sander's routing of hyperedges between layers (*Layout of Directed Hypergraphs
//! with Orthogonal Hyperedges*, GD 2003), which ELK Layered's orthogonal router also uses.
//! Every bend happens in the gap between two layers, so each gap is routed on its own:
//!
//! 1. The edges crossing a gap are grouped into buses. A bus joins sources on the left to
//!    targets on the right through one vertical trunk, and never implies an edge that doesn't
//!    exist (D254).
//! 2. Each bus gets a track, an x position in the gap. Buses whose trunks overlap in height take
//!    different tracks, ordered to cross as little as possible (D262).
//! 3. The gap widens to fit its tracks (D256), which fixes every column's x.
//!
//! Edges reversed to break a cycle loop around the drawing through a channel above or below it
//! (D267). The result is one route per edge and the shared geometry as deduplicated pieces,
//! with corner and tee pieces for rounding (D264, D266).

use std::collections::{BTreeMap, BTreeSet};

use super::layout::{Chain, Graph, Segment, Spacing};

/// Coordinates closer than this are equal.
const EPS: f32 = 1e-3;

/// Cost of laying one bus's stub on top of another's, which reads as a false connection. ELK
/// calls this a critical conflict.
const CRITICAL: f32 = 1000.0;

/// Half the break a vertical line leaves where a horizontal one crosses it without joining
/// (D272).
const CROSSING_GAP: f32 = 3.5;

/// Room a gap keeps beyond its outermost tracks, beside a corner: an arrowhead and a little air.
const ARROW_ROOM: f32 = 10.0;

/// The routed edges of a layout, before the drawing is shifted to start at 0.
pub(super) struct Routed {
    /// Each layer's left edge.
    pub column: Vec<f32>,
    /// One polyline per chain, in chain order.
    pub routes: Vec<Vec<(f32, f32)>>,
    pub segments: Vec<Segment>,
    /// The target node, the arrow's tip and its bundle.
    pub arrows: Vec<(usize, (f32, f32), u32)>,
    pub width: f32,
}

/// What a stub connects a trunk to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// A node's port, or a lane's.
    Node(usize),
    /// Back edge `i`'s channel.
    Channel(usize),
}

/// A horizontal line from a trunk to one of its ends.
#[derive(Clone, Copy, Debug)]
struct Stub {
    end: End,
    y: f32,
}

/// The edges of one gap and bundle that share a trunk.
#[derive(Debug)]
struct Bus {
    bundle: u32,
    /// Stubs leaving the trunk leftwards: sources, and channels heading back.
    left: Vec<Stub>,
    /// Stubs leaving the trunk rightwards: targets, and channels arriving from the right.
    right: Vec<Stub>,
    lo: f32,
    hi: f32,
    slot: usize,
}

impl Bus {
    fn new(bundle: u32, left: Vec<Stub>, right: Vec<Stub>) -> Bus {
        let ys = left.iter().chain(&right).map(|s| s.y);
        let (lo, hi) = ys.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), y| {
            (lo.min(y), hi.max(y))
        });
        Bus {
            bundle,
            left,
            right,
            lo,
            hi,
            slot: 0,
        }
    }

    /// A bus whose ends are all at one height is a straight line and needs no track.
    fn is_straight(&self) -> bool {
        self.hi - self.lo < EPS
    }

    fn spans(&self, y: f32) -> bool {
        y > self.lo - EPS && y < self.hi + EPS
    }

    fn overlaps(&self, other: &Bus) -> bool {
        self.lo < other.hi + EPS && other.lo < self.hi + EPS
    }

    /// Crossings, and critical conflicts, if this bus's trunk is left of `other`'s.
    ///
    /// This bus's right stubs cross `other`'s trunk where they're within its span, and `other`'s
    /// left stubs cross this trunk where they're within this span. A stub both buses share
    /// meets each trunk instead of crossing it.
    fn cost_left_of(&self, other: &Bus) -> f32 {
        let shared = |stubs: &[Stub], end: End| stubs.iter().any(|s| s.end == end);
        let mut cost = 0.0;
        for r in &self.right {
            if !shared(&other.right, r.end) && other.spans(r.y) {
                cost += 1.0;
            }
            for l in &other.left {
                if (r.y - l.y).abs() < EPS {
                    cost += CRITICAL;
                }
            }
        }
        for l in &other.left {
            if !shared(&self.left, l.end) && self.spans(l.y) {
                cost += 1.0;
            }
        }
        cost
    }
}

/// The buses of the gap left of one layer, or right of the last.
#[derive(Debug, Default)]
struct Gap {
    buses: Vec<Bus>,
    slots: usize,
    start: f32,
    width: f32,
}

impl Gap {
    /// The x of bus `b`'s trunk: the block of tracks is centred in the gap (D263).
    fn track(&self, b: usize, spacing: Spacing) -> f32 {
        let block = self.slots.saturating_sub(1) as f32 * spacing.track_gap;
        self.start + (self.width - block) / 2.0 + self.buses[b].slot as f32 * spacing.track_gap
    }
}

/// A back edge's loop: the side it takes and its channel's height.
struct Loop {
    channel: f32,
    /// Its bus in the gap right of its source, then in the gap left of its target.
    out_bus: (usize, usize),
    in_bus: (usize, usize),
}

/// Routes every chain of a placed graph whose ports sit at `y`.
pub(super) fn route(
    g: &Graph,
    layers: &[Vec<usize>],
    y: &[f32],
    chains: &[Chain],
    spacing: Spacing,
) -> Routed {
    let count = layers.len();
    // Gap k is left of layer k; gap `count` is right of the last layer.
    let mut gaps: Vec<Gap> = (0..=count).map(|_| Gap::default()).collect();

    // Forward edges: each step of a chain crosses the gap left of its second node.
    let mut crossing: Vec<BTreeSet<(u32, usize, usize)>> = vec![BTreeSet::new(); count + 1];
    for c in chains.iter().filter(|c| !c.reversed) {
        for w in c.nodes.windows(2) {
            crossing[g.layer[w[1]]].insert((c.bundle, w[0], w[1]));
        }
    }
    let mut bus_of: BTreeMap<(u32, usize, usize), usize> = BTreeMap::new();
    for (k, edges) in crossing.iter().enumerate() {
        let mut bundles: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
        for &(bundle, a, b) in edges {
            bundles.entry(bundle).or_default().push((a, b));
        }
        for (bundle, edges) in bundles {
            for (sources, targets) in cover(&edges) {
                let b = gaps[k].buses.len();
                for &s in &sources {
                    for &t in &targets {
                        bus_of.insert((bundle, s, t), b);
                    }
                }
                let stub = |v: usize| Stub {
                    end: End::Node(v),
                    y: y[v],
                };
                let left = sources.into_iter().map(stub).collect();
                let right = targets.into_iter().map(stub).collect();
                gaps[k].buses.push(Bus::new(bundle, left, right));
            }
        }
    }

    let loops = route_loops(g, layers, y, chains, spacing, &crossing, &mut gaps);

    for gap in &mut gaps {
        assign_slots(gap);
    }

    // Columns and gap widths, left to right.
    let widest: Vec<f32> = layers
        .iter()
        .map(|l| l.iter().map(|&v| g.width[v]).fold(0.0, f32::max))
        .collect();
    let margin = spacing.corner + ARROW_ROOM;
    let mut column = vec![0.0; count];
    let mut x = 0.0;
    for (k, gap) in gaps.iter_mut().enumerate() {
        let needed = match gap.slots {
            0 => 0.0,
            n => 2.0 * margin + (n - 1) as f32 * spacing.track_gap,
        };
        let outer = k == 0 || k == count;
        gap.start = x;
        gap.width = if outer {
            needed
        } else {
            needed.max(spacing.layer_gap)
        };
        x += gap.width;
        if k < count {
            column[k] = x;
            x += widest[k];
        }
    }
    let width = x;
    // A source's stub starts at its right edge; a lane's at the right of its column.
    let out_x = |v: usize| {
        let l = g.layer[v];
        column[l] + if g.is_dummy(v) { widest[l] } else { g.width[v] }
    };
    let in_x = |v: usize| column[g.layer[v]];

    // The drawn pieces.
    let lane_bundle: BTreeMap<usize, u32> = chains
        .iter()
        .flat_map(|c| {
            c.nodes
                .iter()
                .filter(|&&v| g.is_dummy(v))
                .map(|&v| (v, c.bundle))
        })
        .collect();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut arrows: BTreeSet<(usize, u32)> = BTreeSet::new();
    for (k, gap) in gaps.iter().enumerate() {
        for (b, bus) in gap.buses.iter().enumerate() {
            for stub in &bus.right {
                if let End::Node(v) = stub.end
                    && !g.is_dummy(v)
                {
                    arrows.insert((v, bus.bundle));
                }
            }
            if bus.is_straight() {
                for (l, r) in bus.left.iter().zip(&bus.right) {
                    if let (End::Node(s), End::Node(t)) = (l.end, r.end) {
                        pieces.push(Piece::horizontal(bus.bundle, l.y, out_x(s), in_x(t)));
                    }
                }
                continue;
            }
            let tx = gap.track(b, spacing);
            pieces.push(Piece::vertical(bus.bundle, tx, bus.lo, bus.hi));
            for stub in &bus.left {
                if let End::Node(v) = stub.end {
                    pieces.push(Piece::horizontal(bus.bundle, stub.y, out_x(v), tx));
                }
            }
            for stub in &bus.right {
                if let End::Node(v) = stub.end {
                    pieces.push(Piece::horizontal(bus.bundle, stub.y, tx, in_x(v)));
                }
            }
        }
        if k < count {
            // Lanes run straight through their column.
            for &v in layers[k].iter().filter(|&&v| g.is_dummy(v)) {
                let bundle = lane_bundle.get(&v).copied().unwrap_or(0);
                let right = column[k] + widest[k];
                pieces.push(Piece::horizontal(bundle, y[v], column[k], right));
            }
        }
    }
    let track = |(k, b): (usize, usize)| gaps[k].track(b, spacing);
    let mut back = loops.iter();
    for c in chains.iter().filter(|c| c.reversed) {
        let Some(l) = back.next() else { break };
        let (from, to) = (track(l.out_bus), track(l.in_bus));
        pieces.push(Piece::horizontal(c.bundle, l.channel, to, from));
    }

    // One route per chain.
    let mut back = loops.iter();
    let routes: Vec<Vec<(f32, f32)>> = chains
        .iter()
        .map(|c| {
            let (s, t) = (c.nodes[0], c.nodes[c.nodes.len() - 1]);
            let mut points = vec![(out_x(s), y[s])];
            if c.reversed {
                if let Some(l) = back.next() {
                    let (from, to) = (track(l.out_bus), track(l.in_bus));
                    points.extend([(from, y[s]), (from, l.channel), (to, l.channel), (to, y[t])]);
                }
            } else {
                for w in c.nodes.windows(2) {
                    let (a, b) = (w[0], w[1]);
                    let k = g.layer[b];
                    let bus = bus_of[&(c.bundle, a, b)];
                    if !gaps[k].buses[bus].is_straight() {
                        let tx = gaps[k].track(bus, spacing);
                        points.extend([(tx, y[a]), (tx, y[b])]);
                    }
                }
            }
            points.push((in_x(t), y[t]));
            simplify(points)
        })
        .collect();

    let arrows = arrows
        .into_iter()
        .map(|(v, bundle)| (v, (in_x(v), y[v]), bundle))
        .collect();
    // Where an edge turns, the pieces it turns between join; anywhere else they only cross.
    let joins: BTreeSet<(u32, (i64, i64))> = chains
        .iter()
        .zip(&routes)
        .flat_map(|(c, points): (&Chain, &Vec<(f32, f32)>)| {
            let corners = points.get(1..points.len().saturating_sub(1)).unwrap_or(&[]);
            corners.iter().map(move |&p| (c.bundle, key(p)))
        })
        .collect();
    Routed {
        column,
        segments: segments(pieces, spacing.corner, CROSSING_GAP, &joins),
        routes,
        arrows,
        width,
    }
}

/// Gives every reversed chain a loop through a channel above or below the drawing, and a bus in
/// the gap on each side to reach it.
///
/// The side is the one whose two trunks pass fewer forward stubs, and below on ties. Channels
/// stack outwards from the drawing, one track apart, in input order.
fn route_loops(
    g: &Graph,
    layers: &[Vec<usize>],
    y: &[f32],
    chains: &[Chain],
    spacing: Spacing,
    crossing: &[BTreeSet<(u32, usize, usize)>],
    gaps: &mut [Gap],
) -> Vec<Loop> {
    let bottom = layers
        .iter()
        .flatten()
        .map(|&v| g.bottom(v, y[v]))
        .fold(0.0, f32::max);
    // The heights of each gap's forward stubs.
    let stubs: Vec<Vec<f32>> = crossing
        .iter()
        .map(|edges| {
            let ends: BTreeSet<usize> = edges.iter().flat_map(|&(_, a, b)| [a, b]).collect();
            ends.into_iter().map(|v| y[v]).collect()
        })
        .collect();
    let (mut above, mut below) = (0usize, 0usize);
    let mut loops = Vec::new();
    for (i, c) in chains.iter().filter(|c| c.reversed).enumerate() {
        let (s, t) = (c.nodes[0], c.nodes[1]);
        let out_gap = g.layer[s] + 1;
        let in_gap = g.layer[t];
        let passed = |gap: usize, from: f32, up: bool| {
            stubs[gap]
                .iter()
                .filter(|&&h| if up { h < from } else { h > from })
                .count()
        };
        let cost_up = passed(out_gap, y[s], true) + passed(in_gap, y[t], true);
        let cost_down = passed(out_gap, y[s], false) + passed(in_gap, y[t], false);
        let channel = if cost_up < cost_down {
            above += 1;
            -(spacing.node_gap + (above - 1) as f32 * spacing.track_gap)
        } else {
            below += 1;
            bottom + spacing.node_gap + (below - 1) as f32 * spacing.track_gap
        };
        let way = Stub {
            end: End::Channel(i),
            y: channel,
        };
        let node = |v: usize| Stub {
            end: End::Node(v),
            y: y[v],
        };
        let out_bus = (out_gap, gaps[out_gap].buses.len());
        gaps[out_gap]
            .buses
            .push(Bus::new(c.bundle, vec![node(s), way], Vec::new()));
        let in_bus = (in_gap, gaps[in_gap].buses.len());
        gaps[in_gap]
            .buses
            .push(Bus::new(c.bundle, Vec::new(), vec![node(t), way]));
        loops.push(Loop {
            channel,
            out_bus,
            in_bus,
        });
    }
    loops
}

/// Covers one gap and bundle's edges with buses: fan-outs from one source and fan-ins to one
/// target (D271). A bus with branches on both sides would make every point of its trunk a
/// junction, which reads poorly however it's drawn.
///
/// Each round takes the source or target with the most uncovered edges, so an edge between a
/// big fan-out and a big fan-in joins the bigger one. Ties go to sources, then to the first
/// in input order.
fn cover(edges: &[(usize, usize)]) -> Vec<(Vec<usize>, Vec<usize>)> {
    let mut sources: Vec<usize> = Vec::new();
    let mut targets: Vec<usize> = Vec::new();
    let mut out: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    let mut into: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for &(a, b) in edges {
        if !out.contains_key(&a) {
            sources.push(a);
        }
        if !into.contains_key(&b) {
            targets.push(b);
        }
        out.entry(a).or_default().insert(b);
        into.entry(b).or_default().insert(a);
    }
    let mut buses = Vec::new();
    loop {
        // The largest star; on equal sizes the first, since `max_by` keeps the last maximum.
        let largest = |ends: &[usize], set: &BTreeMap<usize, BTreeSet<usize>>| {
            (0..ends.len())
                .max_by(|&i, &j| {
                    set[&ends[i]]
                        .len()
                        .cmp(&set[&ends[j]].len())
                        .then(j.cmp(&i))
                })
                .map(|i| (ends[i], set[&ends[i]].len()))
                .unwrap_or((0, 0))
        };
        let (a, out_size) = largest(&sources, &out);
        let (b, in_size) = largest(&targets, &into);
        if out_size == 0 && in_size == 0 {
            break;
        }
        let (s, t): (Vec<usize>, Vec<usize>) = if out_size >= in_size {
            (vec![a], out[&a].iter().copied().collect())
        } else {
            (into[&b].iter().copied().collect(), vec![b])
        };
        for a in &s {
            for b in &t {
                out.get_mut(a).map(|set| set.remove(b));
                into.get_mut(b).map(|set| set.remove(a));
            }
        }
        buses.push((s, t));
    }
    buses
}

/// Orders the gap's trunks and gives each a slot (D262).
///
/// Every pair of buses whose trunks overlap in height needs different tracks, so it becomes an
/// arc from the bus that is cheaper on the left to the other, weighted by how much cheaper.
/// Eades–Lin–Smyth orders the buses, arcs pointing backwards are flipped, and each bus's slot is
/// its longest-path depth, so buses that don't overlap can share a slot.
fn assign_slots(gap: &mut Gap) {
    let routed: Vec<usize> = (0..gap.buses.len())
        .filter(|&b| !gap.buses[b].is_straight())
        .collect();
    let n = routed.len();
    if n == 0 {
        gap.slots = 0;
        return;
    }
    let mut arcs: Vec<(usize, usize, f32)> = Vec::new();
    for i in 0..n {
        for j in i + 1..n {
            let (u, v) = (&gap.buses[routed[i]], &gap.buses[routed[j]]);
            if !u.overlaps(v) {
                continue;
            }
            let (uv, vu) = (u.cost_left_of(v), v.cost_left_of(u));
            if vu < uv {
                arcs.push((j, i, uv - vu));
            } else {
                arcs.push((i, j, vu - uv));
            }
        }
    }
    let position = eades_lin_smyth(n, &arcs);
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&v| position[v]);
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v, _) in &arcs {
        if position[u] < position[v] {
            before[v].push(u);
        } else {
            before[u].push(v);
        }
    }
    let mut slot = vec![0usize; n];
    for &v in &order {
        slot[v] = before[v].iter().map(|&u| slot[u] + 1).max().unwrap_or(0);
    }
    for (i, &b) in routed.iter().enumerate() {
        gap.buses[b].slot = slot[i];
    }
    gap.slots = slot.iter().max().map_or(0, |&s| s + 1);
}

/// Each vertex's position in a linear order with few, light backward arcs: Eades, Lin and
/// Smyth's greedy heuristic. Sinks go to the end, sources to the start, and otherwise the vertex
/// with the most outgoing minus incoming weight goes to the start. Ties take the lowest index.
fn eades_lin_smyth(n: usize, arcs: &[(usize, usize, f32)]) -> Vec<usize> {
    let mut out: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    let mut into: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    let (mut out_degree, mut in_degree) = (vec![0usize; n], vec![0usize; n]);
    let mut delta = vec![0.0f32; n];
    for &(a, b, w) in arcs {
        out[a].push((b, w));
        into[b].push((a, w));
        out_degree[a] += 1;
        in_degree[b] += 1;
        delta[a] += w;
        delta[b] -= w;
    }
    let mut done = vec![false; n];
    let mut head: Vec<usize> = Vec::new();
    let mut tail: Vec<usize> = Vec::new();
    let take = |v: usize,
                done: &mut Vec<bool>,
                out_degree: &mut Vec<usize>,
                in_degree: &mut Vec<usize>,
                delta: &mut Vec<f32>| {
        done[v] = true;
        for &(w, weight) in &out[v] {
            in_degree[w] -= 1;
            delta[w] += weight;
        }
        for &(u, weight) in &into[v] {
            out_degree[u] -= 1;
            delta[u] -= weight;
        }
    };
    while head.len() + tail.len() < n {
        let mut moved = false;
        for v in 0..n {
            if done[v] {
                continue;
            }
            if out_degree[v] == 0 {
                take(v, &mut done, &mut out_degree, &mut in_degree, &mut delta);
                tail.push(v);
                moved = true;
            } else if in_degree[v] == 0 {
                take(v, &mut done, &mut out_degree, &mut in_degree, &mut delta);
                head.push(v);
                moved = true;
            }
        }
        if moved {
            continue;
        }
        // On equal deltas, max_by keeps the later; comparing reversed indices keeps the first.
        let pick = (0..n)
            .filter(|&v| !done[v])
            .max_by(|&a, &b| delta[a].total_cmp(&delta[b]).then(b.cmp(&a)));
        if let Some(v) = pick {
            take(v, &mut done, &mut out_degree, &mut in_degree, &mut delta);
            head.push(v);
        }
    }
    let mut position = vec![0usize; n];
    for (i, &v) in head.iter().chain(tail.iter().rev()).enumerate() {
        position[v] = i;
    }
    position
}

/// Drops repeated points and the middle of three collinear points.
fn simplify(points: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    for p in points {
        if let Some(&last) = out.last()
            && (last.0 - p.0).abs() < EPS
            && (last.1 - p.1).abs() < EPS
        {
            continue;
        }
        if let [.., a, b] = out[..] {
            let vertical = (a.0 - b.0).abs() < EPS && (b.0 - p.0).abs() < EPS;
            let horizontal = (a.1 - b.1).abs() < EPS && (b.1 - p.1).abs() < EPS;
            if vertical || horizontal {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

/// One straight, axis-aligned piece of drawn geometry, `from <= to` along its axis.
#[derive(Clone, Copy, Debug)]
struct Piece {
    bundle: u32,
    vertical: bool,
    /// The fixed coordinate: x for a vertical piece, y for a horizontal one.
    at: f32,
    from: f32,
    to: f32,
}

impl Piece {
    fn horizontal(bundle: u32, y: f32, x0: f32, x1: f32) -> Piece {
        Piece {
            bundle,
            vertical: false,
            at: y,
            from: x0.min(x1),
            to: x0.max(x1),
        }
    }

    fn vertical(bundle: u32, x: f32, y0: f32, y1: f32) -> Piece {
        Piece {
            bundle,
            vertical: true,
            at: x,
            from: y0.min(y1),
            to: y0.max(y1),
        }
    }

    fn len(&self) -> f32 {
        self.to - self.from
    }

    /// The point at `t` along the piece's axis.
    fn point(&self, t: f32) -> (f32, f32) {
        if self.vertical {
            (self.at, t)
        } else {
            (t, self.at)
        }
    }

    /// Where this piece passes `point`'s position on its own axis, if it lies on the piece.
    fn meets(&self, (x, y): (f32, f32)) -> Option<f32> {
        let (across, along) = if self.vertical { (x, y) } else { (y, x) };
        ((across - self.at).abs() < EPS && along > self.from - EPS && along < self.to + EPS)
            .then_some(along)
    }
}

/// A point as an exact key, for coordinates that come from the same arithmetic.
fn key((x, y): (f32, f32)) -> (i64, i64) {
    ((x * 64.0).round() as i64, (y * 64.0).round() as i64)
}

/// Turns pieces into segments: collinear pieces of one bundle merge, corners round, and a
/// vertical piece breaks where it crosses a horizontal one it doesn't join.
///
/// A corner, where two pieces of one bundle end at one point, becomes an L whose legs are its
/// radius, at most `corner` and at most half of either piece. A tee, where one piece ends on
/// another's middle, stays a square T (D273). Where two pieces cross mid-way, they join only
/// if some edge of their bundle turns there (`joins`); otherwise the vertical one leaves a gap
/// (D272).
fn segments(
    mut pieces: Vec<Piece>,
    corner: f32,
    gap: f32,
    joins: &BTreeSet<(u32, (i64, i64))>,
) -> Vec<Segment> {
    pieces.retain(|p| p.len() > EPS);
    pieces.sort_by(|a, b| {
        (a.bundle, a.vertical)
            .cmp(&(b.bundle, b.vertical))
            .then(a.at.total_cmp(&b.at))
            .then(a.from.total_cmp(&b.from))
    });
    let mut merged: Vec<Piece> = Vec::with_capacity(pieces.len());
    for p in pieces {
        if let Some(last) = merged.last_mut()
            && (last.bundle, last.vertical) == (p.bundle, p.vertical)
            && (last.at - p.at).abs() < EPS
            && p.from < last.to + EPS
        {
            last.to = last.to.max(p.to);
            continue;
        }
        merged.push(p);
    }

    let mut trim = vec![[0.0f32; 2]; merged.len()];
    let mut out: Vec<Segment> = Vec::new();
    for (i, p) in merged.iter().enumerate().filter(|(_, p)| !p.vertical) {
        for (end, t) in [(0, p.from), (1, p.to)] {
            let point = p.point(t);
            let corner_with = merged.iter().enumerate().find_map(|(j, q)| {
                if q.bundle != p.bundle || !q.vertical {
                    return None;
                }
                let s = q.meets(point)?;
                let q_end = if (s - q.from).abs() < EPS {
                    0
                } else if (s - q.to).abs() < EPS {
                    1
                } else {
                    return None;
                };
                Some((j, s, q_end))
            });
            let Some((j, s, q_end)) = corner_with else {
                continue;
            };
            let q = &merged[j];
            // A step back from `point` along a piece, towards its other end.
            let inward = |p: &Piece, t: f32, r: f32| {
                let towards = if (t - p.from).abs() < EPS {
                    t + r
                } else {
                    t - r
                };
                p.point(towards)
            };
            let r = corner.min(p.len() / 2.0).min(q.len() / 2.0);
            trim[i][end] = r;
            trim[j][q_end] = r;
            out.push(Segment {
                points: vec![inward(p, t, r), point, inward(q, s, r)],
                bundle: p.bundle,
            });
        }
    }

    let horizontals: Vec<&Piece> = merged.iter().filter(|p| !p.vertical).collect();
    for (p, [a, b]) in merged.iter().zip(&trim) {
        let (from, to) = (p.from + a, p.to - b);
        let mut cuts: Vec<f32> = Vec::new();
        if p.vertical {
            for h in &horizontals {
                let crosses = h.from + EPS < p.at
                    && p.at < h.to - EPS
                    && from + gap < h.at
                    && h.at < to - gap;
                let joined = h.bundle == p.bundle && joins.contains(&(p.bundle, key((p.at, h.at))));
                if crosses && !joined {
                    cuts.push(h.at);
                }
            }
            cuts.sort_by(f32::total_cmp);
        }
        let mut start = from;
        for cut in cuts {
            if cut - gap > start + EPS {
                out.push(Segment {
                    points: vec![p.point(start), p.point(cut - gap)],
                    bundle: p.bundle,
                });
            }
            start = start.max(cut + gap);
        }
        if to - start > EPS {
            out.push(Segment {
                points: vec![p.point(start), p.point(to)],
                bundle: p.bundle,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A random bipartite edge set, deduplicated, in first-seen order.
    fn random_edges(seed: u64, n: usize) -> Vec<(usize, usize)> {
        let mut s = seed;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let mut seen = BTreeSet::new();
        (0..n)
            .map(|_| ((next() % 6) as usize, 100 + (next() % 6) as usize))
            .filter(|e| seen.insert(*e))
            .collect()
    }

    #[test]
    fn buses_cover_each_edge_once_and_imply_none() {
        for seed in 1..200u64 {
            let edges = random_edges(seed * 0x9E37_79B9, 14);
            let real: BTreeSet<_> = edges.iter().copied().collect();
            let mut covered = BTreeSet::new();
            for (s, t) in cover(&edges) {
                for a in &s {
                    for b in &t {
                        assert!(real.contains(&(*a, *b)), "bus implies {a} -> {b}");
                        assert!(covered.insert((*a, *b)), "{a} -> {b} is in two buses");
                    }
                }
            }
            assert_eq!(covered, real);
        }
    }

    #[test]
    fn buses_are_fan_outs_and_fan_ins() {
        // Two builds feeding three tests: each build's fan-out is a bus, never one bus for both.
        let edges = [(1, 10), (1, 11), (1, 12), (2, 10), (2, 11), (2, 12)];
        assert_eq!(
            cover(&edges),
            vec![(vec![1], vec![10, 11, 12]), (vec![2], vec![10, 11, 12])]
        );
        // Four lints into one report are one fan-in.
        let edges = [(1, 10), (2, 10), (3, 10), (4, 10), (4, 11)];
        assert_eq!(cover(&edges)[0], (vec![1, 2, 3, 4], vec![10]));
    }

    #[test]
    fn a_corner_is_an_l_of_its_radius() {
        let pieces = vec![
            Piece::horizontal(0, 0.0, 0.0, 20.0),
            Piece::vertical(0, 20.0, 0.0, 30.0),
        ];
        let out = segments(pieces, 6.0, 3.5, &BTreeSet::new());
        assert!(out.contains(&Segment {
            points: vec![(14.0, 0.0), (20.0, 0.0), (20.0, 6.0)],
            bundle: 0,
        }));
        assert!(out.contains(&Segment {
            points: vec![(0.0, 0.0), (14.0, 0.0)],
            bundle: 0,
        }));
        assert!(out.contains(&Segment {
            points: vec![(20.0, 6.0), (20.0, 30.0)],
            bundle: 0,
        }));
    }

    #[test]
    fn a_tee_is_square() {
        let pieces = vec![
            Piece::vertical(0, 20.0, 0.0, 40.0),
            Piece::horizontal(0, 20.0, 20.0, 50.0),
        ];
        let out = segments(pieces, 6.0, 3.5, &BTreeSet::new());
        assert_eq!(out.len(), 2);
        assert!(
            out.iter()
                .any(|s| s.points == vec![(20.0, 0.0), (20.0, 40.0)])
        );
        assert!(
            out.iter()
                .any(|s| s.points == vec![(20.0, 20.0), (50.0, 20.0)])
        );
    }

    #[test]
    fn a_crossing_breaks_the_vertical_unless_an_edge_turns_there() {
        let pieces = || {
            vec![
                Piece::vertical(0, 20.0, 0.0, 40.0),
                Piece::horizontal(0, 20.0, 0.0, 50.0),
            ]
        };
        let out = segments(pieces(), 6.0, 3.5, &BTreeSet::new());
        assert!(
            out.iter()
                .any(|s| s.points == vec![(20.0, 0.0), (20.0, 16.5)])
        );
        assert!(
            out.iter()
                .any(|s| s.points == vec![(20.0, 23.5), (20.0, 40.0)])
        );
        let joins = BTreeSet::from([(0, key((20.0, 20.0)))]);
        let out = segments(pieces(), 6.0, 3.5, &joins);
        assert!(
            out.iter()
                .any(|s| s.points == vec![(20.0, 0.0), (20.0, 40.0)])
        );
    }
}
