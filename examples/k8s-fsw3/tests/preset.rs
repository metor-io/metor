//! Checks `presets/k8s.json` against the panel's layout format.

use metor_proto::types::ComponentId;
use metor_proto_wkt::{TileLayout, TileNode};

const PRESET: &str = include_str!("../presets/k8s.json");

/// Every pane's kind and state under `node`.
fn panes(node: &TileNode, out: &mut Vec<(String, serde_json::Value)>) {
    match node {
        TileNode::Split(split) => split.children.iter().for_each(|child| panes(child, out)),
        TileNode::Pane(pane) => {
            let item = pane.item.as_ref().expect("no pane is empty");
            let state = serde_json::from_str(&item.state).expect("the state is JSON");
            out.push((item.kind.clone(), state));
        }
    }
}

#[test]
fn test_preset_is_a_layout() {
    let layout: TileLayout = serde_json::from_str(PRESET).expect("a layout");
    let mut all = Vec::new();
    layout
        .tabs
        .iter()
        .for_each(|tab| panes(&tab.root, &mut all));
    assert_eq!((layout.tabs.len(), all.len()), (6, 22));
}

/// The names the plots use, from the frames' fixed fields.
#[test]
fn test_plots_bind_to_cluster_totals() {
    let mut names: Vec<ComponentId> = Vec::new();
    for field in [
        "cpu",
        "cpu_requested",
        "cpu_allocatable",
        "mem",
        "mem_requested",
        "mem_allocatable",
    ] {
        names.push(ComponentId::new(&format!("cluster.nodes.nodes.{field}")));
    }
    for field in ["running", "pending", "crash_looping", "failed"] {
        names.push(ComponentId::new(&format!("cluster.pods.pods.{field}")));
    }
    let layout: TileLayout = serde_json::from_str(PRESET).expect("a layout");
    let mut all = Vec::new();
    layout
        .tabs
        .iter()
        .for_each(|tab| panes(&tab.root, &mut all));
    let traced: Vec<ComponentId> = all
        .iter()
        .filter_map(|(_, state)| state.get("traces")?.as_array())
        .flatten()
        .map(|trace| ComponentId(trace["component_id"].as_u64().expect("an id")))
        .collect();
    assert_eq!(traced, names);
}
