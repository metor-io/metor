//! Layered (Sugiyama-style) layout of a directed graph, with layers running left to right.
//!
//! The pipeline is: resolve and deduplicate edges, reverse DFS back edges, longest-path
//! layering, dummy nodes for long edges (one shared lane per source and bundle), barycenter
//! crossing reduction, vertical placement by repeated least-squares alignment of ports under
//! separation constraints, a pass that straightens small jogs, then orthogonal routing (see
//! [`route`](super::route)). Everything is index based and iterates in input order, so equal
//! input gives bit-identical output.

use std::collections::BTreeMap;

use super::route;

/// One node to place: its caller id, its drawn size and where its edges attach.
#[derive(Clone, Copy, Debug)]
pub struct NodeSpec {
    pub id: u64,
    pub width: f32,
    pub height: f32,
    /// Height of the node's ports below its top: edges leave its right side and enter its left
    /// side here. Clamped to the node's height.
    pub port: f32,
}

/// One edge to route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EdgeSpec {
    pub from: u64,
    pub to: u64,
    /// Edges share a bus or a lane only when their keys match, such as edges drawn in the same
    /// style (D255).
    pub bundle: u32,
}

/// Gaps, track spacing and corner radius, all in canvas units.
#[derive(Clone, Copy, Debug)]
pub struct Spacing {
    /// The narrowest gap between two layers; a gap widens to fit its tracks (D256).
    pub layer_gap: f32,
    /// Room between nodes in a layer.
    pub node_gap: f32,
    /// Room between neighbouring vertical tracks in one gap (D257).
    pub track_gap: f32,
    /// Largest radius of a rounded corner (D258).
    pub corner: f32,
}

impl Default for Spacing {
    fn default() -> Self {
        Self {
            layer_gap: 48.0,
            node_gap: 16.0,
            track_gap: 8.0,
            corner: 6.0,
        }
    }
}

/// Where one node landed: its top-left corner, its size, its layer and its rank in that layer.
///
/// `order` counts only real nodes, top to bottom, so it is dense within a layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub layer: usize,
    pub order: usize,
}

/// One edge's own path, used to highlight it and to navigate along it. The drawn geometry,
/// shared between edges, is in [`Layout::segments`].
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub from: u64,
    pub to: u64,
    /// The corners of an orthogonal polyline from the source's port to the target's, unrounded.
    pub points: Vec<(f32, f32)>,
    /// True when the edge was reversed to break a cycle, so it loops around the nodes between
    /// its ends (D267).
    pub reversed: bool,
}

/// One piece of drawn edge geometry: an orthogonal polyline, painted once with its corners
/// rounded (D264). A corner piece is an L whose legs are as long as its radius.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub points: Vec<(f32, f32)>,
    pub bundle: u32,
}

/// Where an arrowhead goes: the tip, at a target's port, pointing right. One per target and
/// bundle, however many edges arrive there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrow {
    pub at: (f32, f32),
    pub bundle: u32,
    /// The target's id.
    pub to: u64,
}

/// A computed drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// One placement per input node, in input order.
    pub nodes: Vec<Placement>,
    /// One route per kept input edge, in input order.
    pub routes: Vec<Route>,
    /// The edges' geometry, each shared piece once.
    pub segments: Vec<Segment>,
    pub arrows: Vec<Arrow>,
    pub width: f32,
    pub height: f32,
}

/// Barycenter sweeps in crossing reduction; alternating down and up.
const ORDER_SWEEPS: usize = 8;

/// Down-and-up passes of vertical placement before the final two-sided pass.
const PLACE_PASSES: usize = 6;

/// Pull of a dummy towards its neighbour, relative to a real node, so long edges run straight.
const DUMMY_WEIGHT: f32 = 8.0;

/// Pull of a node with no neighbour on the side being aligned, so it mostly stays put.
const LONE_WEIGHT: f32 = 0.05;

/// Height differences below this are equal.
const EPS: f32 = 1e-3;

impl Layout {
    /// Lays out `nodes` and `edges` with the given spacing.
    ///
    /// Edges naming an unknown id, self-loops and repeats of an earlier edge between the same
    /// nodes are skipped. When two nodes share an id, edges attach to the first.
    pub fn compute(nodes: &[NodeSpec], edges: &[EdgeSpec], spacing: Spacing) -> Layout {
        if nodes.is_empty() {
            return Layout {
                nodes: Vec::new(),
                routes: Vec::new(),
                segments: Vec::new(),
                arrows: Vec::new(),
                width: 0.0,
                height: 0.0,
            };
        }
        let kept = resolve_edges(nodes, edges);
        let reversed = break_cycles(nodes.len(), &kept);
        let dag: Vec<(usize, usize)> = kept
            .iter()
            .zip(&reversed)
            .map(|(&(_, u, v), &r)| if r { (v, u) } else { (u, v) })
            .collect();
        let layer = assign_layers(nodes.len(), &dag);
        let (graph, chains) = Graph::build(nodes, edges, &layer, &kept, &reversed);
        let layers = order_layers(&graph);
        let mut y = place_vertically(&graph, &layers, spacing.node_gap);
        straighten_lanes(&graph, &layers, &chains, &mut y, spacing.node_gap);
        straighten(&graph, &layers, &mut y, spacing);
        assemble(nodes, edges, spacing, &graph, &layers, &y, &chains)
    }

    /// Index into `nodes` of the node at `point`, if any.
    pub fn node_at(&self, point: (f32, f32)) -> Option<usize> {
        let (px, py) = point;
        self.nodes
            .iter()
            .position(|n| px >= n.x && px <= n.x + n.width && py >= n.y && py <= n.y + n.height)
    }
}

/// Maps edges to node indices, keeping the first of each distinct pair, as
/// `(input edge index, source, target)` in input order.
fn resolve_edges(nodes: &[NodeSpec], edges: &[EdgeSpec]) -> Vec<(usize, usize, usize)> {
    // Sorted lookup instead of a HashMap; the stable sort puts the first of equal ids first.
    let mut ids: Vec<(u64, usize)> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    ids.sort_by_key(|&(id, _)| id);
    let find = |id: u64| {
        let at = ids.partition_point(|&(x, _)| x < id);
        ids.get(at).filter(|&&(x, _)| x == id).map(|&(_, i)| i)
    };
    let resolved: Vec<(usize, usize, usize)> = edges
        .iter()
        .enumerate()
        .filter_map(|(k, e)| Some((k, find(e.from)?, find(e.to)?)))
        .filter(|&(_, u, v)| u != v)
        .collect();
    let mut first: Vec<usize> = (0..resolved.len()).collect();
    first.sort_by_key(|&i| (resolved[i].1, resolved[i].2, i));
    first.dedup_by_key(|i| (resolved[*i].1, resolved[*i].2));
    first.sort_unstable();
    first.into_iter().map(|i| resolved[i]).collect()
}

/// Marks the edges a DFS in input order finds pointing back into its stack.
fn break_cycles(n: usize, edges: &[(usize, usize, usize)]) -> Vec<bool> {
    let mut out = vec![Vec::new(); n];
    for (e, &(_, u, _)) in edges.iter().enumerate() {
        out[u].push(e);
    }
    // 0 unvisited, 1 on the stack, 2 finished.
    let mut state = vec![0u8; n];
    let mut reversed = vec![false; edges.len()];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some(&mut (u, ref mut next)) = stack.last_mut() {
            let Some(&e) = out[u].get(*next) else {
                state[u] = 2;
                stack.pop();
                continue;
            };
            *next += 1;
            let v = edges[e].2;
            match state[v] {
                0 => {
                    state[v] = 1;
                    stack.push((v, 0));
                }
                1 => reversed[e] = true,
                _ => {}
            }
        }
    }
    reversed
}

/// Longest-path layers from the sources, with nodes that feed more than they consume pulled
/// right towards their successors, and empty layers removed.
fn assign_layers(n: usize, dag: &[(usize, usize)]) -> Vec<usize> {
    let mut succ = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for &(u, v) in dag {
        succ[u].push(v);
        indeg[v] += 1;
    }
    let mut topo: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    let mut remaining = indeg.clone();
    let mut head = 0;
    while head < topo.len() {
        let u = topo[head];
        head += 1;
        for &v in &succ[u] {
            remaining[v] -= 1;
            if remaining[v] == 0 {
                topo.push(v);
            }
        }
    }
    let mut layer = vec![0usize; n];
    for &u in &topo {
        for &v in &succ[u] {
            layer[v] = layer[v].max(layer[u] + 1);
        }
    }
    // Moving a node right by one shortens each out-edge and lengthens each in-edge by a layer.
    for &u in topo.iter().rev() {
        if succ[u].len() > indeg[u] {
            let limit = succ[u].iter().map(|&v| layer[v]).min().unwrap_or(0);
            layer[u] = layer[u].max(limit.saturating_sub(1));
        }
    }
    let mut used = vec![false; n];
    for &l in &layer {
        used[l] = true;
    }
    let mut remap = vec![0usize; n];
    let mut next = 0;
    for (l, &u) in used.iter().enumerate() {
        remap[l] = next;
        next += usize::from(u);
    }
    layer.iter().map(|&l| remap[l]).collect()
}

/// One kept input edge and the nodes it runs through.
pub(super) struct Chain {
    /// Its index in the input.
    pub edge: usize,
    pub bundle: u32,
    /// True when it was reversed to break a cycle.
    pub reversed: bool,
    /// A forward edge's nodes in layer order, lanes included. A reversed edge has no lanes: just
    /// its source and target, as drawn.
    pub nodes: Vec<usize>,
}

/// The layered graph: real nodes first, then one dummy per layer crossed by a lane.
pub(super) struct Graph {
    pub real: usize,
    pub layer_count: usize,
    pub layer: Vec<usize>,
    pub width: Vec<f32>,
    pub height: Vec<f32>,
    /// Each node's port, below its top; 0 for dummies.
    pub port: Vec<f32>,
    pub up: Vec<Vec<usize>>,
    pub down: Vec<Vec<usize>>,
}

impl Graph {
    /// Builds the layered graph and a chain per kept edge.
    ///
    /// Long edges from one source with one bundle key share a lane: one dummy per layer they
    /// cross, for as long as they run together (D261). Reversed edges get no dummies and stay out
    /// of the adjacency, since they loop around the drawing instead of running through it.
    fn build(
        nodes: &[NodeSpec],
        edges: &[EdgeSpec],
        layer: &[usize],
        kept: &[(usize, usize, usize)],
        reversed: &[bool],
    ) -> (Graph, Vec<Chain>) {
        let n = nodes.len();
        let mut g = Graph {
            real: n,
            layer_count: layer.iter().max().map_or(0, |&l| l + 1),
            layer: layer.to_vec(),
            width: nodes.iter().map(|s| s.width.max(0.0)).collect(),
            height: nodes.iter().map(|s| s.height.max(0.0)).collect(),
            port: nodes
                .iter()
                .map(|s| s.port.clamp(0.0, s.height.max(0.0)))
                .collect(),
            up: vec![Vec::new(); n],
            down: vec![Vec::new(); n],
        };
        let mut lanes: BTreeMap<(usize, u32, usize), usize> = BTreeMap::new();
        let chains = kept
            .iter()
            .zip(reversed)
            .map(|(&(edge, u, v), &reversed)| {
                let bundle = edges[edge].bundle;
                if reversed {
                    return Chain {
                        edge,
                        bundle,
                        reversed,
                        nodes: vec![u, v],
                    };
                }
                let mut chain = vec![u];
                for l in layer[u] + 1..layer[v] {
                    let d = *lanes
                        .entry((u, bundle, l))
                        .or_insert_with(|| g.add_dummy(l));
                    chain.push(d);
                }
                chain.push(v);
                for w in chain.windows(2) {
                    if !g.down[w[0]].contains(&w[1]) {
                        g.down[w[0]].push(w[1]);
                        g.up[w[1]].push(w[0]);
                    }
                }
                Chain {
                    edge,
                    bundle,
                    reversed,
                    nodes: chain,
                }
            })
            .collect();
        (g, chains)
    }

    fn add_dummy(&mut self, layer: usize) -> usize {
        self.layer.push(layer);
        self.width.push(0.0);
        self.height.push(0.0);
        self.port.push(0.0);
        self.up.push(Vec::new());
        self.down.push(Vec::new());
        self.layer.len() - 1
    }

    pub fn is_dummy(&self, v: usize) -> bool {
        v >= self.real
    }

    /// The top of node `v`'s box when its port is at `y`.
    pub fn top(&self, v: usize, y: f32) -> f32 {
        y - self.port[v]
    }

    /// The bottom of node `v`'s box when its port is at `y`.
    pub fn bottom(&self, v: usize, y: f32) -> f32 {
        y - self.port[v] + self.height[v]
    }
}

/// Orders each layer: DFS preorder first, then barycenter sweeps, keeping the fewest crossings.
fn order_layers(g: &Graph) -> Vec<Vec<usize>> {
    let total = g.layer.len();
    let mut layers = vec![Vec::new(); g.layer_count];
    let mut seen = vec![false; total];
    let mut stack = Vec::new();
    for root in 0..g.real {
        stack.push(root);
        while let Some(v) = stack.pop() {
            if seen[v] {
                continue;
            }
            seen[v] = true;
            layers[g.layer[v]].push(v);
            stack.extend(g.down[v].iter().rev());
        }
    }
    let mut pos = vec![0usize; total];
    for layer in &layers {
        for (i, &v) in layer.iter().enumerate() {
            pos[v] = i;
        }
    }
    let mut best = layers.clone();
    let mut best_crossings = count_crossings(g, &layers, &pos);
    for sweep in 0..ORDER_SWEEPS {
        if best_crossings == 0 {
            break;
        }
        if sweep % 2 == 0 {
            for layer in layers.iter_mut().skip(1) {
                reorder(layer, &mut pos, &g.up);
            }
        } else {
            for layer in layers.iter_mut().rev().skip(1) {
                reorder(layer, &mut pos, &g.down);
            }
        }
        let crossings = count_crossings(g, &layers, &pos);
        if crossings < best_crossings {
            best_crossings = crossings;
            best.clone_from(&layers);
        }
    }
    best
}

/// Sorts one layer by the mean position of each node's neighbours in the adjacent layer.
///
/// A node without neighbours keys on its own position. The sort is stable, so ties keep the
/// previous order.
fn reorder(layer: &mut [usize], pos: &mut [usize], neighbours: &[Vec<usize>]) {
    let mut keyed: Vec<(f32, usize)> = layer
        .iter()
        .map(|&v| {
            let nb = &neighbours[v];
            let key = if nb.is_empty() {
                pos[v] as f32
            } else {
                nb.iter().map(|&w| pos[w] as f32).sum::<f32>() / nb.len() as f32
            };
            (key, v)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (i, (slot, &(_, v))) in layer.iter_mut().zip(&keyed).enumerate() {
        *slot = v;
        pos[v] = i;
    }
}

/// Counts edge crossings between every pair of adjacent layers.
fn count_crossings(g: &Graph, layers: &[Vec<usize>], pos: &[usize]) -> usize {
    let mut total = 0;
    let mut pairs = Vec::new();
    for l in 0..layers.len().saturating_sub(1) {
        pairs.clear();
        for &u in &layers[l] {
            pairs.extend(g.down[u].iter().map(|&w| (pos[u], pos[w])));
        }
        pairs.sort_unstable();
        // Fenwick tree over lower positions: each edge crosses the earlier edges that end below it.
        let size = layers[l + 1].len();
        let mut tree = vec![0usize; size + 1];
        for (seen, &(_, lower)) in pairs.iter().enumerate() {
            let mut at_or_above = 0;
            let mut i = lower + 1;
            while i > 0 {
                at_or_above += tree[i];
                i &= i - 1;
            }
            total += seen - at_or_above;
            let mut i = lower + 1;
            while i <= size {
                tree[i] += 1;
                i += i.isolate_lowest_one();
            }
        }
    }
    total
}

/// Port heights for every node, with the top of the drawing at 0.
fn place_vertically(g: &Graph, layers: &[Vec<usize>], gap: f32) -> Vec<f32> {
    let mut y = vec![0.0f32; g.layer.len()];
    for layer in layers {
        let mut top = 0.0;
        for &v in layer {
            y[v] = top + g.port[v];
            top += g.height[v] + gap;
        }
    }
    let none: Vec<Vec<usize>> = vec![Vec::new(); g.layer.len()];
    for _ in 0..PLACE_PASSES {
        for layer in layers.iter().skip(1) {
            align_layer(g, layer, &mut y, [&g.up, &none], gap);
        }
        for layer in layers.iter().rev().skip(1) {
            align_layer(g, layer, &mut y, [&g.down, &none], gap);
        }
    }
    for layer in layers {
        align_layer(g, layer, &mut y, [&g.up, &g.down], gap);
    }
    normalize(g, layers, &mut y);
    y
}

/// Shifts every port so the highest box starts at 0.
fn normalize(g: &Graph, layers: &[Vec<usize>], y: &mut [f32]) {
    let top = layers
        .iter()
        .flatten()
        .map(|&v| g.top(v, y[v]))
        .fold(f32::INFINITY, f32::min);
    for p in y {
        *p -= top;
    }
}

/// Moves one layer's ports to the weighted least-squares fit of their neighbours' mean port,
/// keeping the order and at least `gap` between boxes.
///
/// Ports rather than centres are aligned, so an edge between two nodes with different ports
/// still runs straight (D260).
fn align_layer(g: &Graph, layer: &[usize], y: &mut [f32], sides: [&Vec<Vec<usize>>; 2], gap: f32) {
    let mut targets = Vec::with_capacity(layer.len());
    let mut offset = 0.0;
    for (i, &v) in layer.iter().enumerate() {
        if i > 0 {
            let prev = layer[i - 1];
            offset += g.height[prev] - g.port[prev] + gap + g.port[v];
        }
        let nb = sides.iter().flat_map(|s| s[v].iter());
        let count = nb.clone().count();
        let (want, weight) = if count == 0 {
            (y[v], LONE_WEIGHT)
        } else {
            let mean = nb.map(|&w| y[w]).sum::<f32>() / count as f32;
            (mean, if g.is_dummy(v) { DUMMY_WEIGHT } else { 1.0 })
        };
        // Subtracting the minimum offset turns separation into plain monotonicity.
        targets.push((want - offset, weight, offset));
    }
    // Pool adjacent violators: merge blocks while a block's mean exceeds its successor's.
    let mut blocks: Vec<(f32, f32, usize)> = Vec::new();
    for &(t, w, _) in &targets {
        blocks.push((t * w, w, 1));
        while let [.., (s0, w0, n0), (s1, w1, n1)] = blocks[..] {
            if s0 / w0 <= s1 / w1 {
                break;
            }
            blocks.truncate(blocks.len() - 2);
            blocks.push((s0 + s1, w0 + w1, n0 + n1));
        }
    }
    let mut i = 0;
    for (sum, weight, len) in blocks {
        for _ in 0..len {
            y[layer[i]] = sum / weight + targets[i].2;
            i += 1;
        }
    }
}

/// The range of port heights node `v`, at index `i` of `layer`, can take without crowding its
/// neighbours there.
fn room(g: &Graph, layer: &[usize], i: usize, y: &[f32], gap: f32) -> (f32, f32) {
    let v = layer[i];
    let lo = match i.checked_sub(1).map(|p| layer[p]) {
        Some(p) => g.bottom(p, y[p]) + gap + g.port[v],
        None => f32::NEG_INFINITY,
    };
    let hi = match layer.get(i + 1) {
        Some(&n) => g.top(n, y[n]) - gap - (g.height[v] - g.port[v]),
        None => f32::INFINITY,
    };
    (lo, hi)
}

/// Runs each long edge's lane at one height where its layers have room: the source's port
/// height if possible, else the target's, else the lane's median, so a lane doesn't step at
/// every gap.
///
/// Lanes are shared by edges from one source, so a dummy settled by an earlier chain stays put,
/// and a later chain only levels the dummies past it, at their height first.
fn straighten_lanes(g: &Graph, layers: &[Vec<usize>], chains: &[Chain], y: &mut [f32], gap: f32) {
    let mut index = vec![0usize; g.layer.len()];
    for layer in layers {
        for (i, &v) in layer.iter().enumerate() {
            index[v] = i;
        }
    }
    let mut settled = vec![false; g.layer.len()];
    for c in chains.iter().filter(|c| !c.reversed && c.nodes.len() > 2) {
        let (s, t) = (c.nodes[0], c.nodes[c.nodes.len() - 1]);
        let lane = &c.nodes[1..c.nodes.len() - 1];
        let fixed = lane.iter().take_while(|&&d| settled[d]).count();
        let free = &lane[fixed..];
        if free.is_empty() {
            continue;
        }
        let mut wants = Vec::new();
        match fixed.checked_sub(1) {
            Some(last) => wants.push(y[lane[last]]),
            None => wants.push(y[s]),
        }
        wants.push(y[t]);
        let mut current: Vec<f32> = free.iter().map(|&d| y[d]).collect();
        current.sort_by(f32::total_cmp);
        wants.push(current[current.len() / 2]);
        let fits = |want: f32, y: &[f32]| {
            free.iter().all(|&d| {
                let (lo, hi) = room(g, &layers[g.layer[d]], index[d], y, gap);
                want > lo - EPS && want < hi + EPS
            })
        };
        if let Some(want) = wants.into_iter().find(|&w| fits(w, y)) {
            for &d in free {
                y[d] = want;
            }
        }
        for &d in free {
            settled[d] = true;
        }
    }
}

/// Straightens jogs: edges whose ends differ in height by less than two corner radii, which
/// would draw as a cramped S (D260).
///
/// A node moves to its neighbour's height only when it stays clear of the nodes above and
/// below it and opens no new jog on its other edges. Dummies go first, since a lane has nothing
/// else to line up with, then nodes with a single neighbour on the side being swept. One sweep
/// down and one up.
fn straighten(g: &Graph, layers: &[Vec<usize>], y: &mut [f32], spacing: Spacing) {
    let threshold = 2.0 * spacing.corner;
    let gap = spacing.node_gap;
    let is_jog = |d: f32| d > EPS && d < threshold;
    for down in [true, false] {
        for dummies_only in [true, false] {
            let order: Vec<&Vec<usize>> = if down {
                layers.iter().skip(1).collect()
            } else {
                layers.iter().rev().skip(1).collect()
            };
            for layer in order {
                for (i, &v) in layer.iter().enumerate() {
                    if dummies_only != g.is_dummy(v) {
                        continue;
                    }
                    let side = if down { &g.up[v] } else { &g.down[v] };
                    if !g.is_dummy(v) && side.len() != 1 {
                        continue;
                    }
                    let Some(&w) = side.iter().find(|&&w| is_jog((y[w] - y[v]).abs())) else {
                        continue;
                    };
                    let want = y[w];
                    let (lo, hi) = room(g, layer, i, y, gap);
                    if want < lo - EPS || want > hi + EPS {
                        continue;
                    }
                    let mut others = g.up[v].iter().chain(&g.down[v]).filter(|&&u| u != w);
                    let opens_jog = others
                        .any(|&u| is_jog((y[u] - want).abs()) && !is_jog((y[u] - y[v]).abs()));
                    if !opens_jog {
                        y[v] = want;
                    }
                }
            }
        }
    }
    round_ports(g, layers, y, gap);
    normalize(g, layers, y);
}

/// Rounds every port to a whole pixel, pushing a node down where rounding would crowd the one
/// above it, so two heights are either equal or at least a pixel apart. Least-squares placement
/// leaves near-equal heights that would otherwise draw as hairline jogs.
fn round_ports(g: &Graph, layers: &[Vec<usize>], y: &mut [f32], gap: f32) {
    for layer in layers {
        for (i, &v) in layer.iter().enumerate() {
            let rounded = y[v].round();
            y[v] = match i.checked_sub(1).map(|p| layer[p]) {
                Some(p) => rounded.max((g.bottom(p, y[p]) + gap + g.port[v] - EPS).ceil()),
                None => rounded,
            };
        }
    }
}

/// Turns ports and chains into placements, routes and the bounding size.
fn assemble(
    nodes: &[NodeSpec],
    edges: &[EdgeSpec],
    spacing: Spacing,
    g: &Graph,
    layers: &[Vec<usize>],
    y: &[f32],
    chains: &[Chain],
) -> Layout {
    let routed = route::route(g, layers, y, chains, spacing);
    let mut placements: Vec<Placement> = nodes
        .iter()
        .enumerate()
        .map(|(v, s)| Placement {
            x: routed.column[g.layer[v]],
            y: g.top(v, y[v]),
            width: s.width.max(0.0),
            height: g.height[v],
            layer: g.layer[v],
            order: 0,
        })
        .collect();
    for layer in layers {
        for (order, &v) in layer.iter().filter(|&&v| !g.is_dummy(v)).enumerate() {
            placements[v].order = order;
        }
    }
    let mut routes: Vec<Route> = chains
        .iter()
        .zip(routed.routes)
        .map(|(c, points)| Route {
            from: edges[c.edge].from,
            to: edges[c.edge].to,
            points,
            reversed: c.reversed,
        })
        .collect();
    let mut segments = routed.segments;
    let mut arrows: Vec<Arrow> = routed
        .arrows
        .into_iter()
        .map(|(v, at, bundle)| Arrow {
            at,
            bundle,
            to: nodes[v].id,
        })
        .collect();
    // Back-edge channels may run above the nodes, so the drawing's top is wherever anything is.
    let ys = placements
        .iter()
        .flat_map(|p| [p.y, p.y + p.height])
        .chain(segments.iter().flat_map(|s| s.points.iter().map(|p| p.1)))
        .chain(routes.iter().flat_map(|r| r.points.iter().map(|p| p.1)));
    let (top, bottom) = ys.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), y| {
        (lo.min(y), hi.max(y))
    });
    if top != 0.0 {
        for p in &mut placements {
            p.y -= top;
        }
        let points = segments
            .iter_mut()
            .flat_map(|s| s.points.iter_mut())
            .chain(routes.iter_mut().flat_map(|r| r.points.iter_mut()));
        for p in points {
            p.1 -= top;
        }
        for a in &mut arrows {
            a.at.1 -= top;
        }
    }
    Layout {
        nodes: placements,
        routes,
        segments,
        arrows,
        width: routed.width,
        height: bottom - top,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn boxes(ids: &[u64]) -> Vec<NodeSpec> {
        ids.iter()
            .map(|&id| {
                let height = 30.0 + (id % 4) as f32 * 10.0;
                NodeSpec {
                    id,
                    width: 100.0 + (id % 3) as f32 * 20.0,
                    height,
                    // Some nodes take their edges near the top, as group headers do.
                    port: if id % 5 == 0 { 12.0 } else { height / 2.0 },
                }
            })
            .collect()
    }

    /// A random graph with forward edges, back edges (cycles), self-loops, duplicates and two
    /// bundles.
    fn random_graph(n: u64, m: usize, seed: u64) -> (Vec<NodeSpec>, Vec<EdgeSpec>) {
        let mut s = seed;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let nodes = boxes(&(0..n).map(|i| i * 7 + 3).collect::<Vec<_>>());
        let edges = (0..m)
            .map(|_| {
                let a = next() % n;
                let b = if next() % 8 == 0 {
                    next() % n
                } else {
                    (a + 1 + next() % 6).min(n - 1)
                };
                EdgeSpec {
                    from: a * 7 + 3,
                    to: b * 7 + 3,
                    bundle: (next() % 4 == 0) as u32,
                }
            })
            .collect();
        (nodes, edges)
    }

    fn spacing() -> Spacing {
        Spacing {
            layer_gap: 30.0,
            node_gap: 10.0,
            ..Spacing::default()
        }
    }

    /// Each pair of consecutive points as a piece: `(vertical, at, from, to)`.
    fn pieces(points: &[(f32, f32)]) -> Vec<(bool, f32, f32, f32)> {
        points
            .windows(2)
            .map(|w| {
                let (a, b) = (w[0], w[1]);
                if (a.0 - b.0).abs() < EPS {
                    (true, a.0, a.1.min(b.1), a.1.max(b.1))
                } else {
                    (false, a.1, a.0.min(b.0), a.0.max(b.0))
                }
            })
            .collect()
    }

    fn assert_orthogonal(points: &[(f32, f32)], what: &str) {
        for w in points.windows(2) {
            let (a, b) = (w[0], w[1]);
            let (dx, dy) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
            assert!(
                dx < EPS || dy < EPS,
                "{what} has a diagonal piece {a:?} {b:?}"
            );
            assert!(dx + dy > EPS, "{what} has a zero-length piece at {a:?}");
        }
    }

    fn assert_well_formed(layout: &Layout, nodes: &[NodeSpec], spacing: Spacing) {
        let gap = spacing.node_gap;
        for (i, a) in layout.nodes.iter().enumerate() {
            assert!(
                a.x >= 0.0 && a.y >= -EPS,
                "node {i} at negative coordinates"
            );
            assert!(a.x + a.width <= layout.width + EPS);
            assert!(a.y + a.height <= layout.height + EPS);
            for b in &layout.nodes[i + 1..] {
                let apart_x = a.x + a.width <= b.x || b.x + b.width <= a.x;
                let apart_y =
                    a.y + a.height + gap <= b.y + EPS || b.y + b.height + gap <= a.y + EPS;
                assert!(apart_x || apart_y, "{a:?} overlaps {b:?}");
            }
        }
        // Each layer's column, where no edge may bend.
        let mut columns: BTreeMap<usize, (f32, f32)> = BTreeMap::new();
        for p in &layout.nodes {
            let c = columns.entry(p.layer).or_insert((p.x, p.x));
            c.1 = c.1.max(p.x + p.width);
        }
        let in_column = |x: f32| {
            columns
                .values()
                .any(|&(lo, hi)| x > lo + EPS && x < hi - EPS)
        };
        let index = |id: u64| nodes.iter().position(|n| n.id == id).unwrap();
        for r in &layout.routes {
            assert_orthogonal(&r.points, &format!("route {}->{}", r.from, r.to));
            let (s, t) = (index(r.from), index(r.to));
            let (ps, pt) = (layout.nodes[s], layout.nodes[t]);
            let port = |n: &NodeSpec| n.port.clamp(0.0, n.height);
            let start = (ps.x + ps.width, ps.y + port(&nodes[s]));
            let end = (pt.x, pt.y + port(&nodes[t]));
            let near =
                |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < EPS && (a.1 - b.1).abs() < EPS;
            assert!(near(r.points[0], start), "{r:?} doesn't leave {start:?}");
            assert!(
                near(*r.points.last().unwrap(), end),
                "{r:?} doesn't reach {end:?}"
            );
            for (vertical, at, from, to) in pieces(&r.points) {
                if vertical {
                    assert!(!in_column(at), "{r:?} bends inside a column at x = {at}");
                }
                // No piece enters a box other than its own ends'.
                for (k, b) in layout.nodes.iter().enumerate() {
                    if k == s || k == t {
                        continue;
                    }
                    let (x0, x1, y0, y1) = (
                        b.x + EPS,
                        b.x + b.width - EPS,
                        b.y + EPS,
                        b.y + b.height - EPS,
                    );
                    let hits = if vertical {
                        at > x0 && at < x1 && to > y0 && from < y1
                    } else {
                        at > y0 && at < y1 && to > x0 && from < x1
                    };
                    assert!(!hits, "{r:?} runs through {b:?}");
                }
            }
        }
        for s in &layout.segments {
            assert_orthogonal(&s.points, "a segment");
        }
        // Trunks that overlap in height keep a track apart.
        let trunks: Vec<(f32, f32, f32)> = layout
            .segments
            .iter()
            .filter(|s| s.points.len() == 2 && (s.points[0].0 - s.points[1].0).abs() < EPS)
            .map(|s| {
                (
                    s.points[0].0,
                    s.points[0].1.min(s.points[1].1),
                    s.points[0].1.max(s.points[1].1),
                )
            })
            .collect();
        for (i, a) in trunks.iter().enumerate() {
            for b in &trunks[i + 1..] {
                let dx = (a.0 - b.0).abs();
                let overlap = a.1 < b.2 - EPS && b.1 < a.2 - EPS;
                assert!(
                    !overlap || dx < EPS || dx > spacing.track_gap - EPS,
                    "trunks {a:?} and {b:?} are {dx} apart"
                );
            }
        }
    }

    #[test]
    fn random_graphs_are_well_formed() {
        for seed in 1..40 {
            let (nodes, edges) = random_graph(60, 140, seed * 0x9E37_79B9);
            let l = Layout::compute(&nodes, &edges, spacing());
            assert_eq!(l.nodes.len(), nodes.len());
            assert_well_formed(&l, &nodes, spacing());
            let left = l.nodes.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
            assert!(left >= 0.0);
            let top = l
                .nodes
                .iter()
                .map(|p| p.y)
                .chain(l.segments.iter().flat_map(|s| s.points.iter().map(|p| p.1)))
                .fold(f32::INFINITY, f32::min);
            assert!(top.abs() < EPS, "drawing starts at y = {top}");
        }
    }

    #[test]
    fn fan_out_shares_one_trunk() {
        let nodes = boxes(&[1, 2, 3, 6]);
        let edges: Vec<EdgeSpec> = [2, 3, 6]
            .map(|to| EdgeSpec {
                from: 1,
                to,
                bundle: 0,
            })
            .to_vec();
        let l = Layout::compute(&nodes, &edges, Spacing::default());
        let xs: BTreeSet<u32> = l
            .routes
            .iter()
            .flat_map(|r| pieces(&r.points))
            .filter(|p| p.0)
            .map(|p| p.1.to_bits())
            .collect();
        assert_eq!(xs.len(), 1, "a fan-out bends on one track");
        assert_eq!(l.arrows.len(), 3);
    }

    #[test]
    fn back_edges_loop_outside_the_nodes() {
        let nodes = boxes(&[1, 2, 6]);
        let e = |from, to| EdgeSpec {
            from,
            to,
            bundle: 0,
        };
        let l = Layout::compute(&nodes, &[e(1, 2), e(2, 6), e(6, 1)], Spacing::default());
        let back = l.routes.iter().find(|r| r.reversed).unwrap();
        let (top, bottom) = l.nodes.iter().fold((f32::INFINITY, 0.0f32), |(t, b), p| {
            (t.min(p.y), b.max(p.y + p.height))
        });
        let channel = back
            .points
            .windows(2)
            .find(|w| (w[0].1 - w[1].1).abs() < EPS && w[1].0 < w[0].0)
            .expect("a leftward run")[0]
            .1;
        assert!(
            channel < top || channel > bottom,
            "channel at {channel} crosses the nodes"
        );
        assert_well_formed(&l, &nodes, Spacing::default());
    }

    #[test]
    fn output_is_deterministic() {
        let (nodes, edges) = random_graph(200, 400, 42);
        let a = Layout::compute(&nodes, &edges, Spacing::default());
        // A second run on another thread gets fresh std hasher seeds, were any used.
        let b = std::thread::spawn(move || Layout::compute(&nodes, &edges, Spacing::default()))
            .join()
            .unwrap();
        assert_eq!(a, b);
    }
}
