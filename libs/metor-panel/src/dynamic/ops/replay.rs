//! Run a compiled expression over its inputs' stored history.
//!
//! The live runtime in [`program`](super::program) evaluates an expression at
//! each sample of its first input as it arrives and stamps the output with that
//! sample's own timestamp, so the same rule run over samples read back from the
//! database produces the history the expression would have published had it been
//! running then. That is what a plot over a window older than the expression
//! needs, and it costs nothing in the language: the only clock an expression
//! sees is the timestamp handed to each evaluation.
//!
//! A replay is a cold start. State the live instance carries — a `window`'s
//! samples, the generator's word — begins from its defaults at the range's
//! start, and the generator is seeded from the range so two replays of one
//! stretch agree with each other, if not with the live run.

use std::ops::Range;
use std::sync::Arc;

use metor_db::Component;
use metor_db::time_series::TimeSeriesNodeSlice;
use metor_proto::types::{ComponentId, Timestamp};

use crate::dynamic::BuildError;
use crate::dynamic::ops::db_source;
use crate::dynamic::ops::program::{Compiled, Held, Running};

/// Where an expression's replay reads and what it publishes: the wiring
/// `program::spawn` is given, minus the tasks.
///
/// Inputs are the components themselves rather than their ids because a
/// replay reads their schemas and time series, and a plot reads the same time
/// series to size its window — resolving them once here serves both.
#[derive(Clone)]
pub struct ReplayPlan {
    pub compiled: Arc<Compiled>,
    /// One component per input, in the program's order. There is at least one:
    /// an expression that reads nothing has no history to compute.
    pub inputs: Vec<Component>,
    /// The component the expression publishes into.
    pub output: ComponentId,
}

impl ReplayPlan {
    /// The input whose samples the expression computes at.
    pub fn driving(&self) -> &Component {
        &self.inputs[0]
    }

    /// Roughly how many samples replaying `range` touches: every input
    /// sample there, wherever it lives. Counted from manifests rather than by
    /// reading, so a view can weigh it every frame before deciding to pull the
    /// inputs at all.
    pub fn estimate_samples(&self, range: Range<Timestamp>) -> u64 {
        self.inputs
            .iter()
            .map(|input| input.time_series.estimate_samples(range.clone()))
            .sum()
    }
}

/// What a replay got through before it returned.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReplayStats {
    /// Input samples read across every input.
    pub read: usize,
    /// Values handed to the sink.
    pub emitted: usize,
    /// Whether the sink asked to stop before the range was exhausted.
    pub stopped: bool,
}

/// Replay `range` of the plan's inputs through a fresh instance, handing each
/// value to `sink` in timestamp order, in its component's bytes. The sink
/// returns `false` to stop early.
///
/// Synchronous and self-contained: it spawns nothing and touches no ring, so
/// it belongs on a background thread, never on the node worker.
pub fn replay(
    plan: &ReplayPlan,
    range: Range<Timestamp>,
    fuel: u64,
    sink: &mut dyn FnMut(Timestamp, &[u8]) -> bool,
) -> Result<ReplayStats, BuildError> {
    let schemas: Vec<_> = plan.inputs.iter().map(|c| c.schema.clone()).collect();
    let mut held = Held::new(&plan.compiled.program, &schemas)?;
    let ids: Vec<_> = plan
        .inputs
        .iter()
        .map(|c| db_source::from_db_id(c.component_id))
        .collect();
    let seed = plan.compiled.id(&ids).0 ^ range.start.0 as u64;
    let mut instance = Running::new(&plan.compiled, seed, fuel)?;

    let mut stats = ReplayStats::default();
    let mut cursors = Vec::with_capacity(plan.inputs.len());
    for (i, input) in plan.inputs.iter().enumerate() {
        // A held input begins with what it last said before the range, as a
        // live expression begins with what the host already knows.
        if i > 0
            && let Some((ts, value)) = last_before(input, range.start)
        {
            held.hold(i, ts, &value);
        }
        cursors.push(Cursor::new(input, range.clone()));
    }

    // At equal timestamps, update the held inputs before the first one causes
    // an evaluation.
    while let Some((ts, _, input)) = cursors
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.peek().map(|ts| (ts, i == 0, i)))
        .min()
    {
        stats.read += 1;
        if input > 0 {
            held.hold(input, ts, cursors[input].current());
            cursors[input].advance();
            continue;
        }
        let value = held
            .fire(&mut instance, ts, cursors[0].current())
            .map_err(BuildError::Expr)?;
        cursors[0].advance();
        if let Some(value) = value {
            stats.emitted += 1;
            if !sink(ts, value) {
                stats.stopped = true;
                break;
            }
        }
    }
    Ok(stats)
}

/// The last sample a component holds from strictly before `ts`.
fn last_before(component: &Component, ts: Timestamp) -> Option<(Timestamp, Vec<u8>)> {
    let size = component.schema.size();
    // Newest node first, so the first one with anything older is the answer.
    for node in component.time_series.iter_node_slices() {
        let timestamps = node.timestamps();
        let at = timestamps.partition_point(|t| t.0 < ts.0);
        if at == 0 {
            continue;
        }
        let data = node.data();
        return data
            .get((at - 1) * size..at * size)
            .map(|bytes| (timestamps[at - 1], bytes.to_vec()));
    }
    None
}

/// One input's samples inside the range, oldest first.
struct Cursor {
    /// Node slices oldest-last, so the current one is always at the back.
    nodes: Vec<TimeSeriesNodeSlice>,
    at: usize,
    end: Timestamp,
    size: usize,
}

impl Cursor {
    fn new(component: &Component, range: Range<Timestamp>) -> Self {
        let mut nodes: Vec<_> = component
            .time_series
            .iter_node_slices()
            .filter(|node| {
                let timestamps = node.timestamps();
                match (timestamps.first(), timestamps.last()) {
                    (Some(first), Some(last)) => first.0 < range.end.0 && last.0 >= range.start.0,
                    _ => false,
                }
            })
            .collect();
        nodes.reverse();
        let at = nodes.last().map_or(0, |node| {
            node.timestamps().partition_point(|t| t.0 < range.start.0)
        });
        Cursor {
            nodes,
            at,
            end: range.end,
            size: component.schema.size(),
        }
    }

    fn peek(&self) -> Option<Timestamp> {
        let ts = *self.nodes.last()?.timestamps().get(self.at)?;
        (ts.0 < self.end.0).then_some(ts)
    }

    fn current(&self) -> &[u8] {
        let node = self.nodes.last().expect("peeked before reading");
        &node.data()[self.at * self.size..(self.at + 1) * self.size]
    }

    fn advance(&mut self) {
        self.at += 1;
        if let Some(node) = self.nodes.last()
            && self.at >= node.timestamps().len()
        {
            self.nodes.pop();
            self.at = 0;
        }
    }
}
