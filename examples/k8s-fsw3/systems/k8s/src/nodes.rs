//! `nodes`: readiness, pressure, and how full each node is.

use std::collections::HashMap;
use std::sync::Arc;

use k8s_openapi::api::core::v1::{Node, Pod};
use kube::ResourceExt;
use metor_fsw_3::{Fields, Frame, FrameMap, FrameStr, MakeError, Output, Stop, Timestamp, system};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::client::{Client, Feed, Usage, UsageOf, Usages};
use crate::pods::{is_finished, requested};
use crate::quantity::{self, pct};
use crate::sample::{Pace, UsageParams, len, since, text};
use crate::table::{Entry, GONE, GONE_CODE, Row, Table, insert};

/// One node. CPU is in cores; usage that is unknown is NaN.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct NodeStats {
    pub status: FrameStr<32>,
    pub kubelet: FrameStr<32>,
    #[fsw(metadata(enum_variants = "Unknown,NotReady,Pressure,Ready,Cordoned,,,,Gone"))]
    pub status_code: u32,
    pub schedulable: u32,
    pub memory_pressure: u32,
    pub disk_pressure: u32,
    pub pid_pressure: u32,
    pub taints: u32,
    /// Pods on the node that haven't finished.
    pub pods: u32,
    pub pods_max: u32,
    #[fsw(unit = "%", metadata(gradient = "0..100"))]
    pub cpu_pct: f64,
    #[fsw(unit = "%", metadata(gradient = "0..100"))]
    pub mem_pct: f64,
    pub cpu: f64,
    /// CPU the node's pods request.
    pub cpu_requested: f64,
    pub cpu_allocatable: f64,
    #[fsw(unit = "B")]
    pub mem: f64,
    /// Memory the node's pods request.
    #[fsw(unit = "B")]
    pub mem_requested: f64,
    #[fsw(unit = "B")]
    pub mem_allocatable: f64,
    #[fsw(unit = "s")]
    pub age_s: f64,
}

impl Entry for NodeStats {
    fn gone(self) -> Self {
        Self {
            status: text(GONE),
            status_code: GONE_CODE,
            cpu_pct: f64::NAN,
            mem_pct: f64::NAN,
            cpu: f64::NAN,
            mem: f64::NAN,
            ..self
        }
    }
}

/// Every node, and the cluster's totals.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[frame(name = "nodes", max_len = 128 * 1024)]
#[repr(C)]
pub struct Nodes {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// 1 while the API server answers.
    pub connected: u32,
    /// 1 while metrics-server answers.
    pub metrics_ok: u32,
    pub total: u32,
    /// Nodes written after the cut to `max_items`.
    pub shown: u32,
    pub ready: u32,
    pub not_ready: u32,
    #[fsw(unit = "%", metadata(gradient = "0..100"))]
    pub cpu_pct: f64,
    #[fsw(unit = "%", metadata(gradient = "0..100"))]
    pub mem_pct: f64,
    pub cpu: f64,
    pub cpu_requested: f64,
    pub cpu_allocatable: f64,
    #[fsw(unit = "B")]
    pub mem: f64,
    #[fsw(unit = "B")]
    pub mem_requested: f64,
    #[fsw(unit = "B")]
    pub mem_allocatable: f64,
    pub nodes: FrameMap<String, NodeStats>,
}

/// The meaning of `status_code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Code {
    Unknown = 0,
    NotReady = 1,
    Pressure = 2,
    Ready = 3,
    Cordoned = 4,
}

/// What a node's unfinished pods ask for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Load {
    pods: u32,
    cpu: f64,
    mem: f64,
}

/// The load on each node, by name.
fn loads(pods: &[Arc<Pod>]) -> HashMap<&str, Load> {
    let mut loads = HashMap::<&str, Load>::new();
    for pod in pods.iter().filter(|pod| !is_finished(pod)) {
        let node = pod.spec.as_ref().and_then(|s| s.node_name.as_deref());
        let Some(node) = node else { continue };
        let load = loads.entry(node).or_default();
        load.pods += 1;
        load.cpu += requested(pod, "cpu").unwrap_or(0.0);
        load.mem += requested(pod, "memory").unwrap_or(0.0);
    }
    loads
}

/// The status of the node's condition `kind`, if it reports one.
fn condition(node: &Node, kind: &str) -> Option<bool> {
    let conditions = node.status.as_ref()?.conditions.as_ref()?;
    let condition = conditions.iter().find(|c| c.type_ == kind)?;
    Some(condition.status == "True")
}

/// Whether the node is ready, whatever else holds.
fn is_ready(node: &Node) -> bool {
    condition(node, "Ready") == Some(true)
}

fn state(node: &Node) -> (&'static str, Code) {
    let pressure = ["MemoryPressure", "DiskPressure", "PIDPressure"];
    let pressed = pressure
        .iter()
        .find(|kind| condition(node, kind) == Some(true));
    let cordoned = node.spec.as_ref().and_then(|s| s.unschedulable);
    match condition(node, "Ready") {
        None => ("Unknown", Code::Unknown),
        Some(false) => ("NotReady", Code::NotReady),
        Some(true) if cordoned == Some(true) => ("Cordoned", Code::Cordoned),
        Some(true) => pressed.map_or(("Ready", Code::Ready), |name| (name, Code::Pressure)),
    }
}

fn stats(node: &Node, load: Load, usage: Usage, now: Timestamp) -> NodeStats {
    let spec = node.spec.as_ref();
    let status = node.status.as_ref();
    let allocatable = |resource| {
        let resources = status.and_then(|s| s.allocatable.as_ref());
        quantity::get(resources, resource).unwrap_or(f64::NAN)
    };
    let kubelet = status.and_then(|s| s.node_info.as_ref());
    let (name, code) = state(node);
    let pressed = |kind| condition(node, kind).unwrap_or(false).into();
    let cordoned = spec.and_then(|s| s.unschedulable).unwrap_or(false);
    NodeStats {
        status: text(name),
        kubelet: text(kubelet.map_or("", |info| &info.kubelet_version)),
        status_code: code as u32,
        schedulable: (!cordoned).into(),
        memory_pressure: pressed("MemoryPressure"),
        disk_pressure: pressed("DiskPressure"),
        pid_pressure: pressed("PIDPressure"),
        taints: len(spec.and_then(|s| s.taints.as_ref()).map_or(0, Vec::len)),
        pods: load.pods,
        // The cast saturates, and NaN reads zero.
        pods_max: allocatable("pods") as u32,
        cpu_pct: pct(usage.cpu, allocatable("cpu")),
        mem_pct: pct(usage.mem, allocatable("memory")),
        cpu: usage.cpu,
        cpu_requested: load.cpu,
        cpu_allocatable: allocatable("cpu"),
        mem: usage.mem,
        mem_requested: load.mem,
        mem_allocatable: allocatable("memory"),
        age_s: since(node.metadata.creation_timestamp.as_ref(), now),
    }
}

/// The nodes system's state.
#[derive(Debug)]
pub struct NodesState {
    pace: Pace,
    client: Client,
    nodes: Feed<Node>,
    pods: Feed<Pod>,
    usages: Option<Usages>,
    table: Table<NodeStats>,
}

impl NodesState {
    pub fn new(p: UsageParams) -> Result<Self, MakeError> {
        let client = Client::start()?;
        Ok(Self {
            pace: Pace::new(p.rate_hz),
            nodes: client.watch(),
            pods: client.watch(),
            usages: p.metrics.then(|| client.poll_usage(UsageOf::Nodes)),
            table: Table::new("nodes", p.max_items),
            client,
        })
    }

    /// Reads the nodes, and returns the frame's fixed part once there is one.
    fn sample(&mut self, now: Timestamp) -> Option<Nodes> {
        self.client.log_reports();
        let nodes = self.nodes.objects()?;
        let pods = self.pods.objects()?;
        let loads = loads(&pods);
        let load = |node: &Node| loads.get(node.name_any().as_str()).copied();
        let usages = self.usages.clone().unwrap_or_default();
        let (rows, metrics_ok) = usages.with(|usage, known| {
            let stats = |node: &Node| stats(node, load(node).unwrap_or_default(), usage(node), now);
            let row = |node: &Node| Row::new(node, stats(node));
            let rows: Vec<_> = nodes.iter().map(|node| row(node)).collect();
            (rows, known)
        });
        let ready = len(nodes.iter().filter(|node| is_ready(node)).count());
        let fixed = totals(&rows);
        self.table.update(rows);
        Some(Nodes {
            timestamp: now,
            connected: self.client.connected().into(),
            metrics_ok: metrics_ok.into(),
            shown: len(self.table.shown()),
            ready,
            not_ready: fixed.total - ready,
            ..fixed
        })
    }

    fn write(&self, fixed: &Nodes, out: &mut Output<Nodes>) {
        let rows = self.table.rows();
        // A failed write is counted and logged by the runtime.
        let _ = out.write_with(fixed, |w| {
            w.map(|f| &f.nodes, rows.len(), |m| insert(m, rows))
        });
    }
}

/// The cluster's totals over `rows`.
fn totals(rows: &[Row<NodeStats>]) -> Nodes {
    let sum = |field: fn(&NodeStats) -> f64| rows.iter().map(|r| field(&r.value)).sum::<f64>();
    let (cpu, mem) = (sum(|n| n.cpu), sum(|n| n.mem));
    let (cpu_allocatable, mem_allocatable) =
        (sum(|n| n.cpu_allocatable), sum(|n| n.mem_allocatable));
    Nodes {
        timestamp: Timestamp(0),
        connected: 0,
        metrics_ok: 0,
        total: len(rows.len()),
        shown: 0,
        ready: 0,
        not_ready: 0,
        cpu_pct: pct(cpu, cpu_allocatable),
        mem_pct: pct(mem, mem_allocatable),
        cpu,
        cpu_requested: sum(|n| n.cpu_requested),
        cpu_allocatable,
        mem,
        mem_requested: sum(|n| n.mem_requested),
        mem_allocatable,
        nodes: FrameMap::EMPTY,
    }
}

#[system]
/// Writes every node `rate_hz` times a second.
pub async fn nodes(#[state] state: &mut NodesState, nodes: &mut Output<Nodes>, stop: Stop) {
    while state.pace.wait(&stop).await {
        if let Some(fixed) = state.sample(Timestamp::now()) {
            state.write(&fixed, nodes);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn node(unschedulable: bool, conditions: Value) -> Node {
        serde_json::from_value(json!({
            "metadata": {"name": "n"},
            "spec": {"unschedulable": unschedulable},
            "status": {"conditions": conditions,
                "allocatable": {"cpu": "4", "memory": "8Gi", "pods": "110"}}}))
        .expect("a node")
    }

    fn pod(node: Option<&str>, phase: &str) -> Arc<Pod> {
        let pod = json!({"metadata": {"name": "p"}, "status": {"phase": phase}, "spec": {
            "nodeName": node,
            "containers": [{"name": "c", "resources": {"requests": {"cpu": "500m"}}}]}});
        Arc::new(serde_json::from_value(pod).expect("a pod"))
    }

    #[test]
    fn test_state() {
        let ready = json!([{"type": "Ready", "status": "True"}]);
        let pressed = json!([{"type": "Ready", "status": "True"},
            {"type": "DiskPressure", "status": "True"}]);
        let lost = json!([{"type": "Ready", "status": "Unknown"}]);
        assert_eq!(state(&node(false, ready.clone())).1, Code::Ready);
        assert_eq!(state(&node(true, ready)).1, Code::Cordoned);
        assert_eq!(
            state(&node(false, pressed)),
            ("DiskPressure", Code::Pressure)
        );
        assert_eq!(state(&node(false, lost)).1, Code::NotReady);
        assert_eq!(state(&node(false, json!([]))).1, Code::Unknown);
    }

    #[test]
    fn test_loads_count_unfinished_pods() {
        let pods = [
            pod(Some("n"), "Running"),
            pod(Some("n"), "Pending"),
            pod(Some("n"), "Succeeded"),
            pod(None, "Pending"),
        ];
        let loads = loads(&pods);
        assert_eq!(loads.len(), 1);
        assert_eq!((loads["n"].pods, loads["n"].cpu), (2, 1.0));
    }

    #[test]
    fn test_totals() {
        let ready = json!([{"type": "Ready", "status": "True"}]);
        let usage = Usage { cpu: 1.0, mem: 0.0 };
        let row = |usage| {
            let node = node(false, ready.clone());
            Row::new(&node, stats(&node, Load::default(), usage, Timestamp(0)))
        };
        let all = totals(&[row(usage), row(usage)]);
        assert_eq!((all.total, all.cpu, all.cpu_pct), (2, 2.0, 25.0));
        assert_eq!(row(usage).value.pods_max, 110);
        assert!(totals(&[row(Usage::UNKNOWN)]).cpu_pct.is_nan());
        assert!(totals(&[]).cpu_pct.is_nan());
    }
}
