//! Runs `sim.py`'s systems in process and keeps what they wrote.

#![allow(dead_code, reason = "each test uses part of this")]

use core::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use k8s_systems::{Events, Jobs, Nodes, Pods, Services, Workloads};
use metor_fsw_3::alarm::RaisedMsg;
use metor_fsw_3::builtins::register_builtins;
use metor_fsw_3::cli::run::prepare;
use metor_fsw_3::cli::ui::Ui;
use metor_fsw_3::coordinator::{
    Coordinator, CoordinatorConfig, EndReason, InputConfig, PortRef, SystemConfig,
};
use metor_fsw_3::{Input, system};
use metor_proto_wkt::LogEvent;
use serde_json::json;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

/// What the systems wrote. Objects are keyed `<namespace>/<name>`, and a
/// frame's counts are those of its last frame.
#[derive(Default, Debug)]
pub struct Seen {
    /// Frames of pods, workloads, jobs, services, nodes, and events.
    pub frames: [usize; 6],
    /// Every status each pod had, in order.
    pub pods: BTreeMap<String, Vec<String>>,
    pub pod_cpu: BTreeMap<String, f64>,
    pub pods_total: u32,
    pub pods_connected: u32,
    pub pod_metrics_ok: u32,
    pub workloads: BTreeMap<String, (String, u32, u32)>,
    pub degraded: u32,
    pub jobs_total: u32,
    pub services: BTreeMap<String, (String, u32)>,
    pub nodes: BTreeMap<String, (String, u32, f64)>,
    pub node_metrics_ok: u32,
    pub warnings: u64,
    pub alarms: Vec<String>,
    pub logs: Vec<String>,
}

type Shared = Rc<RefCell<Seen>>;

struct Watch(Shared);

#[allow(clippy::too_many_arguments)]
#[system]
fn watch(
    #[state] state: &mut Watch,
    pods: &mut Input<Pods>,
    workloads: &mut Input<Workloads>,
    jobs: &mut Input<Jobs>,
    services: &mut Input<Services>,
    nodes: &mut Input<Nodes>,
    events: &mut Input<Events>,
    raised: &mut Input<RaisedMsg>,
    log: &mut Input<LogEvent>,
) {
    let seen = &mut *state.0.borrow_mut();
    for frame in pods.drain().flatten() {
        seen.frames[0] += 1;
        seen.pods_total = frame.total;
        seen.pods_connected = frame.connected;
        seen.pod_metrics_ok = frame.metrics_ok;
        for (namespace, of) in frame.map(|f| &f.namespaces).iter() {
            for (name, pod) in of.map(|n| &n.pods).iter() {
                let key = format!("{namespace}/{name}");
                let status = pod.status.to_str().unwrap_or("?").to_string();
                let all = seen.pods.entry(key.clone()).or_default();
                if all.last() != Some(&status) {
                    all.push(status);
                }
                seen.pod_cpu.insert(key, pod.cpu);
            }
        }
    }
    for frame in workloads.drain().flatten() {
        seen.frames[1] += 1;
        seen.degraded = frame.degraded;
        for (namespace, of) in frame.map(|f| &f.namespaces).iter() {
            let kinds = [
                of.map(|n| &n.deployments),
                of.map(|n| &n.statefulsets),
                of.map(|n| &n.daemonsets),
            ];
            for (name, w) in kinds.iter().flat_map(|kind| kind.iter()) {
                let status = w.status.to_str().unwrap_or("?").to_string();
                let entry = (status, w.available, w.desired);
                seen.workloads.insert(format!("{namespace}/{name}"), entry);
            }
        }
    }
    for frame in jobs.drain().flatten() {
        seen.frames[2] += 1;
        seen.jobs_total = frame.total;
    }
    for frame in services.drain().flatten() {
        seen.frames[3] += 1;
        for (namespace, of) in frame.map(|f| &f.namespaces).iter() {
            for (name, s) in of.map(|n| &n.services).iter() {
                let status = s.status.to_str().unwrap_or("?").to_string();
                let entry = (status, s.endpoints_ready);
                seen.services.insert(format!("{namespace}/{name}"), entry);
            }
        }
    }
    for frame in nodes.drain().flatten() {
        seen.frames[4] += 1;
        seen.node_metrics_ok = frame.metrics_ok;
        for (name, n) in frame.map(|f| &f.nodes).iter() {
            let status = n.status.to_str().unwrap_or("?").to_string();
            seen.nodes.insert(name.into(), (status, n.pods, n.cpu_pct));
        }
    }
    for frame in events.drain().flatten() {
        seen.frames[5] += 1;
        seen.warnings = frame.warnings;
    }
    for alarm in raised.drain().flatten() {
        seen.alarms.push(format!("{alarm:?}"));
    }
    for line in log.drain().flatten() {
        seen.logs
            .push(format!("{} {:?}", line.message, line.fields));
    }
}

const ASYNC: [&str; 6] = ["pods", "workloads", "jobs", "services", "nodes", "events"];

/// `sim.py`'s target with its db swapped for [`watch`], at `rate_hz`.
fn config(rate_hz: f64) -> CoordinatorConfig {
    let sim = Path::new(env!("CARGO_MANIFEST_DIR")).join("sim.py");
    let deployment = prepare(Some(&sim), &Ui::silent()).expect("sim.py evaluates");
    let target = deployment.targets.into_iter().next().expect("one target");
    let mut config = target.coordinator;
    config.systems.retain(|system| system.ty != "fsw.db");
    for system in &mut config.systems {
        if let Some(ty) = system.ty.strip_prefix("k8s.") {
            system.ty = ty.into();
        }
        if let Some(rate) = system.params.get_mut("rate_hz") {
            *rate = json!(rate_hz);
        }
    }
    let input = |port: &str, from| InputConfig {
        port: port.into(),
        from,
    };
    let mut inputs: Vec<InputConfig> = ASYNC
        .iter()
        .map(|&id| input(id, vec![PortRef::new(id, id)]))
        .collect();
    let raised = PortRef::new("health", "alarm_raised");
    inputs.push(input("raised", vec![raised]));
    let logs = ASYNC.iter().map(|&id| PortRef::new(id, "log")).collect();
    inputs.push(input("log", logs));
    config.systems.push(SystemConfig {
        inputs,
        ..SystemConfig::new("watch", "watch")
    });
    config
}

fn build(shared: &Shared, rate_hz: f64) -> Coordinator {
    let mut table = k8s_systems::pack();
    let watched = shared.clone();
    table
        .register("watch", watch(), move || Watch(watched.clone()))
        .expect("valid records");
    register_builtins(&mut table).expect("valid records");
    config(rate_hz).build(&table).expect("the config builds")
}

/// Runs the systems for `time` against the current kubeconfig context.
pub fn observe(time: Duration, rate_hz: f64) -> Seen {
    // A test may run in a process that already has a subscriber.
    let _ = tracing_subscriber::registry()
        .with(metor_fsw_3::LogLayer.with_filter(LevelFilter::INFO))
        .try_init();
    let shared = Shared::default();
    let run = shared.clone();
    stellarator::run(move || async move {
        let mut coordinator = build(&run, rate_hz);
        coordinator.run(stellarator::sleep(time)).await;
        let latched: Vec<&str> = coordinator
            .systems()
            .filter(|(_, why)| *why == Some(&EndReason::Panicked))
            .map(|(id, _)| id)
            .collect();
        assert!(latched.is_empty(), "latched off: {latched:?}");
    });
    shared.take()
}
