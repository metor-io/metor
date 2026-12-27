//! `pods`: phase, readiness, restarts, and resources of every pod.

use k8s_openapi::api::core::v1::{
    Container, ContainerState, ContainerStateTerminated, ContainerStatus, Pod, PodSpec,
};
use kube::ResourceExt;
use metor_fsw_3::{Fields, Frame, FrameMap, FrameStr, MakeError, Output, Stop, Timestamp, system};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::client::{Client, Feed, Usage, UsageOf, Usages};
use crate::quantity::{self, Resources};
use crate::sample::{Pace, UsageParams, count, len, since, text};
use crate::table::{Entry, GONE, GONE_CODE, Row, Table, insert};

/// One pod. CPU is in cores; a request, limit, or usage that is unset or
/// unknown is NaN.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct PodStats {
    /// The state as kubectl's STATUS column shows it.
    pub status: FrameStr<32>,
    /// `<kind>/<name>` of the workload that owns the pod.
    pub owner: FrameStr<64>,
    pub node: FrameStr<48>,
    #[fsw(metadata(
        enum_variants = "Unknown,Pending,NotReady,Ready,Succeeded,Failed,CrashLooping,Terminating,Gone"
    ))]
    pub status_code: u32,
    pub ready: u32,
    pub containers: u32,
    pub restarts: u32,
    #[fsw(unit = "s")]
    pub age_s: f64,
    pub cpu: f64,
    pub cpu_request: f64,
    pub cpu_limit: f64,
    #[fsw(unit = "B")]
    pub mem: f64,
    #[fsw(unit = "B")]
    pub mem_request: f64,
    #[fsw(unit = "B")]
    pub mem_limit: f64,
}

impl Entry for PodStats {
    fn gone(self) -> Self {
        Self {
            status: text(GONE),
            status_code: GONE_CODE,
            ready: 0,
            cpu: f64::NAN,
            mem: f64::NAN,
            ..self
        }
    }
}

/// The pods of one namespace.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
#[repr(C)]
pub struct NsPods {
    pub total: u32,
    pub ready: u32,
    pub pods: FrameMap<String, PodStats>,
}

/// Every pod, by namespace and name.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[frame(name = "pods", max_len = 320 * 1024)]
#[repr(C)]
pub struct Pods {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// 1 while the API server answers.
    pub connected: u32,
    /// 1 while metrics-server answers.
    pub metrics_ok: u32,
    pub total: u32,
    /// Pods written after the cut to `max_items`.
    pub shown: u32,
    pub running: u32,
    pub pending: u32,
    pub failed: u32,
    pub crash_looping: u32,
    pub namespaces: FrameMap<String, NsPods>,
}

/// The meaning of `status_code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Code {
    Unknown = 0,
    Pending = 1,
    NotReady = 2,
    Ready = 3,
    Succeeded = 4,
    Failed = 5,
    CrashLooping = 6,
    Terminating = 7,
}

/// Whether an init container is a sidecar, which keeps running.
fn is_sidecar(container: &Container) -> bool {
    container.restart_policy.as_deref() == Some("Always")
}

fn init_containers(spec: &PodSpec) -> &[Container] {
    spec.init_containers.as_deref().unwrap_or_default()
}

fn phase(pod: &Pod) -> &str {
    let status = pod.status.as_ref();
    status.and_then(|s| s.phase.as_deref()).unwrap_or("Unknown")
}

/// Whether the pod has ended, and so holds no resources.
pub fn is_finished(pod: &Pod) -> bool {
    matches!(phase(pod), "Succeeded" | "Failed")
}

fn is_ready(pod: &Pod) -> bool {
    let conditions = pod.status.as_ref().and_then(|s| s.conditions.as_ref());
    conditions
        .into_iter()
        .flatten()
        .any(|c| c.type_ == "Ready" && c.status == "True")
}

/// Why a container isn't running, unless it is or it finished well.
fn stopped(state: &ContainerState) -> Option<String> {
    if let Some(waiting) = &state.waiting {
        return waiting.reason.clone();
    }
    let ended = state.terminated.as_ref()?;
    match (&ended.reason, ended.signal) {
        (Some(reason), _) => Some(reason.clone()),
        (None, Some(signal)) if signal != 0 => Some(format!("Signal:{signal}")),
        _ => Some(format!("ExitCode:{}", ended.exit_code)),
    }
}

/// The state of the first init container still in the way, if any.
fn init_reason(pod: &Pod) -> Option<String> {
    let spec = init_containers(pod.spec.as_ref()?);
    let statuses = pod.status.as_ref()?.init_container_statuses.as_ref()?;
    let (done, blocking) = statuses
        .iter()
        .enumerate()
        .find(|(_, status)| !init_done(spec, status))?;
    let reason = blocking.state.as_ref().and_then(stopped);
    Some(match reason.as_deref() {
        None | Some("" | "PodInitializing") => format!("Init:{done}/{}", spec.len()),
        Some(reason) => format!("Init:{reason}"),
    })
}

fn init_done(spec: &[Container], status: &ContainerStatus) -> bool {
    let sidecar = spec.iter().any(|c| c.name == status.name && is_sidecar(c));
    if sidecar && status.started == Some(true) {
        return true;
    }
    let ended = status.state.as_ref().and_then(|s| s.terminated.as_ref());
    ended.is_some_and(|t| t.exit_code == 0)
}

/// The pod's state, following kubectl's STATUS column.
fn reason(pod: &Pod) -> String {
    if pod.metadata.deletion_timestamp.is_some() {
        return "Terminating".into();
    }
    let status = pod.status.as_ref();
    let evicted = status.and_then(|s| s.reason.clone());
    let fallback = evicted.unwrap_or_else(|| phase(pod).into());
    if let Some(reason) = init_reason(pod) {
        return reason;
    }
    let containers = status.and_then(|s| s.container_statuses.as_deref());
    let containers = containers.unwrap_or_default();
    let stopped = containers
        .iter()
        .filter_map(|c| c.state.as_ref().and_then(stopped))
        .find(|reason| !reason.is_empty());
    let running = containers
        .iter()
        .any(|c| c.ready && c.state.as_ref().is_some_and(|s| s.running.is_some()));
    match stopped {
        Some(reason) if reason == "Completed" && running && is_ready(pod) => "Running".into(),
        Some(reason) if reason == "Completed" && running => "NotReady".into(),
        Some(reason) => reason,
        None => fallback,
    }
}

/// A run this long resets the kubelet's restart backoff.
const STEADY_S: i64 = 600;

/// Whether a container has restarted at least twice and failed again after a
/// short run. Some kubelets report `Error` through the whole backoff, never
/// `CrashLoopBackOff`.
fn keeps_failing(pod: &Pod) -> bool {
    let policy = pod.spec.as_ref().and_then(|s| s.restart_policy.as_deref());
    let Some(status) = pod.status.as_ref().filter(|_| policy != Some("Never")) else {
        return false;
    };
    let init = status.init_container_statuses.iter().flatten();
    let all = init.chain(status.container_statuses.iter().flatten());
    all.filter(|c| c.restart_count >= 2)
        .filter_map(|c| c.state.as_ref()?.terminated.as_ref())
        .any(|run| run.exit_code != 0 && ran_for(run).is_some_and(|s| s < STEADY_S))
}

fn ran_for(run: &ContainerStateTerminated) -> Option<i64> {
    let (from, to) = (run.started_at.as_ref()?, run.finished_at.as_ref()?);
    Some(to.0.as_second() - from.0.as_second())
}

fn code(pod: &Pod, reason: &str) -> Code {
    if reason == "Terminating" {
        return Code::Terminating;
    }
    if reason.ends_with("CrashLoopBackOff") {
        return Code::CrashLooping;
    }
    match phase(pod) {
        "Pending" | "Running" if keeps_failing(pod) => Code::CrashLooping,
        "Pending" => Code::Pending,
        "Running" if is_ready(pod) => Code::Ready,
        "Running" => Code::NotReady,
        "Succeeded" => Code::Succeeded,
        "Failed" => Code::Failed,
        _ => Code::Unknown,
    }
}

/// What the pod's spec asks for of `resource`, as the scheduler counts it.
/// `None` if no container asks.
pub fn requested(pod: &Pod, resource: &str) -> Option<f64> {
    let spec = pod.spec.as_ref()?;
    let of = |c: &Container| quantity::get(resources(c, Side::Requests), resource);
    let sidecars = init_containers(spec).iter().filter(|c| is_sidecar(c));
    let steady = sum(spec.containers.iter().chain(sidecars).map(of));
    let startup = init_containers(spec)
        .iter()
        .filter(|c| !is_sidecar(c))
        .filter_map(of)
        .reduce(f64::max);
    let most = match (steady, startup) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let overhead = quantity::get(spec.overhead.as_ref(), resource).unwrap_or(0.0);
    most.map(|most| most + overhead)
}

/// The most of `resource` the pod may use. `None` if a container has no
/// limit, since the pod then has none either.
fn limit(pod: &Pod, resource: &str) -> Option<f64> {
    let spec = pod.spec.as_ref()?;
    let sidecars = init_containers(spec).iter().filter(|c| is_sidecar(c));
    spec.containers
        .iter()
        .chain(sidecars)
        .map(|c| quantity::get(resources(c, Side::Limits), resource))
        .sum()
}

#[derive(Clone, Copy)]
enum Side {
    Requests,
    Limits,
}

fn resources(container: &Container, side: Side) -> Option<&Resources> {
    let resources = container.resources.as_ref()?;
    match side {
        Side::Requests => resources.requests.as_ref(),
        Side::Limits => resources.limits.as_ref(),
    }
}

/// The sum of the values that are set, or `None` if none are.
fn sum(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    values.flatten().reduce(|a, b| a + b)
}

/// The workload that owns the pod. A ReplicaSet made by a Deployment is
/// named after it, plus the pod template's hash.
fn owner(pod: &Pod) -> String {
    let owners = pod.owner_references();
    let Some(owner) = owners.iter().find(|o| o.controller == Some(true)) else {
        return String::new();
    };
    let hash = pod.labels().get("pod-template-hash");
    let deployment = hash
        .and_then(|hash| owner.name.strip_suffix(hash.as_str()))
        .and_then(|name| name.strip_suffix('-'))
        .filter(|_| owner.kind == "ReplicaSet");
    match deployment {
        Some(name) => format!("Deployment/{name}"),
        None => format!("{}/{}", owner.kind, owner.name),
    }
}

/// The statuses of the containers that keep running: the main ones and the
/// sidecars.
fn lasting(pod: &Pod) -> impl Iterator<Item = &ContainerStatus> {
    let status = pod.status.as_ref();
    let spec = pod.spec.as_ref().map(init_containers).unwrap_or_default();
    let sidecars = status
        .and_then(|s| s.init_container_statuses.as_deref())
        .unwrap_or_default()
        .iter()
        .filter(|s| spec.iter().any(|c| c.name == s.name && is_sidecar(c)));
    let main = status.and_then(|s| s.container_statuses.as_deref());
    main.unwrap_or_default().iter().chain(sidecars)
}

fn stats(pod: &Pod, usage: Usage, now: Timestamp) -> PodStats {
    let spec = pod.spec.as_ref();
    let reason = reason(pod);
    let set = |value: Option<f64>| value.unwrap_or(f64::NAN);
    let containers = spec.map_or(0, |s| {
        s.containers.len() + init_containers(s).iter().filter(|c| is_sidecar(c)).count()
    });
    PodStats {
        status: text(&reason),
        owner: text(&owner(pod)),
        node: text(spec.and_then(|s| s.node_name.as_deref()).unwrap_or("")),
        status_code: code(pod, &reason) as u32,
        ready: len(lasting(pod).filter(|c| c.ready).count()),
        containers: len(containers),
        restarts: lasting(pod).map(|c| count(Some(c.restart_count))).sum(),
        age_s: since(pod.metadata.creation_timestamp.as_ref(), now),
        cpu: usage.cpu,
        cpu_request: set(requested(pod, "cpu")),
        cpu_limit: set(limit(pod, "cpu")),
        mem: usage.mem,
        mem_request: set(requested(pod, "memory")),
        mem_limit: set(limit(pod, "memory")),
    }
}

/// How many of `rows` have one of `codes`.
fn with_code(rows: &[Row<PodStats>], codes: &[Code]) -> u32 {
    let codes: Vec<u32> = codes.iter().map(|&c| c as u32).collect();
    len(rows
        .iter()
        .filter(|r| codes.contains(&r.value.status_code))
        .count())
}

/// The pods system's state.
#[derive(Debug)]
pub struct PodsState {
    pace: Pace,
    client: Client,
    pods: Feed<Pod>,
    usages: Option<Usages>,
    table: Table<PodStats>,
}

impl PodsState {
    pub fn new(p: UsageParams) -> Result<Self, MakeError> {
        let client = Client::start()?;
        Ok(Self {
            pace: Pace::new(p.rate_hz),
            pods: client.watch(),
            usages: p.metrics.then(|| client.poll_usage(UsageOf::Pods)),
            table: Table::new("pods", p.max_items),
            client,
        })
    }

    /// Reads the pods, and returns the frame's fixed part once there is one.
    fn sample(&mut self, now: Timestamp) -> Option<Pods> {
        self.client.log_reports();
        let pods = self.pods.objects()?;
        let usages = self.usages.clone().unwrap_or_default();
        let (rows, metrics_ok) = usages.with(|usage, known| {
            let row = |pod: &Pod| Row::new(pod, stats(pod, usage(pod), now));
            let rows: Vec<_> = pods.iter().map(|pod| row(pod)).collect();
            (rows, known)
        });
        let fixed = Pods {
            timestamp: now,
            connected: self.client.connected().into(),
            metrics_ok: metrics_ok.into(),
            total: len(rows.len()),
            shown: 0,
            running: with_code(&rows, &[Code::Ready, Code::NotReady, Code::CrashLooping]),
            pending: with_code(&rows, &[Code::Pending]),
            failed: with_code(&rows, &[Code::Failed]),
            crash_looping: with_code(&rows, &[Code::CrashLooping]),
            namespaces: FrameMap::EMPTY,
        };
        self.table.update(rows);
        Some(Pods {
            shown: len(self.table.shown()),
            ..fixed
        })
    }

    fn write(&self, fixed: &Pods, out: &mut Output<Pods>) {
        let table = &self.table;
        // A failed write is counted and logged by the runtime.
        let _ = out.write_with(fixed, |w| {
            w.map(
                |f| &f.namespaces,
                table.namespaces().count(),
                |m| {
                    for namespace in table.namespaces() {
                        let rows = table.within(namespace);
                        let fixed = ns_pods(rows);
                        let mut entry = m.insert(namespace, &fixed)?;
                        entry.map(|n| &n.pods, rows.len(), |m| insert(m, rows))?;
                    }
                    Ok(())
                },
            )
        });
    }
}

fn ns_pods(rows: &[Row<PodStats>]) -> NsPods {
    let gone = rows.iter().filter(|r| r.value.status_code == GONE_CODE);
    NsPods {
        total: len(rows.len() - gone.count()),
        ready: with_code(rows, &[Code::Ready]),
        pods: FrameMap::EMPTY,
    }
}

#[system]
/// Writes every pod `rate_hz` times a second.
pub async fn pods(#[state] state: &mut PodsState, pods: &mut Output<Pods>, stop: Stop) {
    while state.pace.wait(&stop).await {
        if let Some(fixed) = state.sample(Timestamp::now()) {
            state.write(&fixed, pods);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn pod(spec: Value, status: Value) -> Pod {
        let pod =
            json!({"metadata": {"name": "p", "namespace": "a"}, "spec": spec, "status": status});
        serde_json::from_value(pod).expect("a pod")
    }

    fn one() -> Value {
        json!({"containers": [{"name": "c"}]})
    }

    fn container(ready: bool, state: Value) -> Value {
        json!({"name": "c", "ready": ready, "restartCount": 3, "image": "", "imageID": "", "state": state})
    }

    fn state_of(pod: &Pod) -> (String, Code) {
        let reason = reason(pod);
        let code = code(pod, &reason);
        (reason, code)
    }

    #[test]
    fn test_running() {
        let ready = json!([{"type": "Ready", "status": "True"}]);
        let running = container(true, json!({"running": {}}));
        let up = pod(
            one(),
            json!({"phase": "Running", "conditions": ready, "containerStatuses": [running]}),
        );
        assert_eq!(state_of(&up), ("Running".into(), Code::Ready));
        let stats = stats(&up, Usage::UNKNOWN, Timestamp(0));
        assert_eq!((stats.ready, stats.containers, stats.restarts), (1, 1, 3));
        let starting = pod(one(), json!({"phase": "Running"}));
        assert_eq!(state_of(&starting), ("Running".into(), Code::NotReady));
    }

    #[test]
    fn test_crash_loop() {
        let waiting = container(false, json!({"waiting": {"reason": "CrashLoopBackOff"}}));
        let status = json!({"phase": "Running", "containerStatuses": [waiting]});
        let looping = pod(one(), status);
        assert_eq!(
            state_of(&looping),
            ("CrashLoopBackOff".into(), Code::CrashLooping)
        );
    }

    #[test]
    fn test_crash_loop_reported_as_error() {
        let failed = |finished: &str| {
            let run = json!({"exitCode": 1, "reason": "Error",
                "startedAt": "2026-01-01T00:00:00Z", "finishedAt": finished});
            json!({"phase": "Running", "containerStatuses":
                [container(false, json!({"terminated": run}))]})
        };
        let short = pod(one(), failed("2026-01-01T00:00:01Z"));
        assert_eq!(state_of(&short), ("Error".into(), Code::CrashLooping));
        let long = pod(one(), failed("2026-01-01T01:00:00Z"));
        assert_eq!(state_of(&long), ("Error".into(), Code::NotReady));
        let once = json!({"restartPolicy": "Never", "containers": [{"name": "c"}]});
        let once = pod(once, failed("2026-01-01T00:00:01Z"));
        assert_eq!(state_of(&once), ("Error".into(), Code::NotReady));
    }

    #[test]
    fn test_ended() {
        let ended = |reason: Value, code| {
            container(
                false,
                json!({"terminated": {"exitCode": code, "reason": reason}}),
            )
        };
        let status = |phase, c| json!({"phase": phase, "containerStatuses": [c]});
        let done = pod(one(), status("Succeeded", ended(json!("Completed"), 0)));
        assert_eq!(state_of(&done), ("Completed".into(), Code::Succeeded));
        assert!(is_finished(&done));
        let failed = pod(one(), status("Failed", ended(Value::Null, 3)));
        assert_eq!(state_of(&failed), ("ExitCode:3".into(), Code::Failed));
        let evicted = pod(one(), json!({"phase": "Failed", "reason": "Evicted"}));
        assert_eq!(state_of(&evicted), ("Evicted".into(), Code::Failed));
    }

    #[test]
    fn test_init_and_terminating() {
        let spec = json!({"containers": [{"name": "c"}], "initContainers": [
            {"name": "s", "restartPolicy": "Always"}, {"name": "i"}]});
        let init = |name: &str, state: Value| {
            json!({"name": name, "ready": false, "started": name == "s", "restartCount": 0,
                "image": "", "imageID": "", "state": state})
        };
        let status = |i| {
            json!({"phase": "Pending", "initContainerStatuses":
                [init("s", json!({"running": {}})), init("i", i)]})
        };
        let mut pending = pod(spec.clone(), status(json!({"running": {}})));
        assert_eq!(state_of(&pending), ("Init:1/2".into(), Code::Pending));
        let backoff = json!({"waiting": {"reason": "CrashLoopBackOff"}});
        let looping = pod(spec, status(backoff));
        assert_eq!(
            state_of(&looping),
            ("Init:CrashLoopBackOff".into(), Code::CrashLooping)
        );
        pending.metadata.deletion_timestamp =
            serde_json::from_str("\"2026-01-01T00:00:00Z\"").expect("a time");
        assert_eq!(
            state_of(&pending),
            ("Terminating".into(), Code::Terminating)
        );
        assert_eq!(state_of(&Pod::default()), ("Unknown".into(), Code::Unknown));
    }

    #[test]
    fn test_resources() {
        let with = |cpu: &str| json!({"requests": {"cpu": cpu}, "limits": {"cpu": cpu}});
        let spec = json!({
            "containers": [{"name": "a", "resources": with("100m")}, {"name": "b"}],
            "initContainers": [{"name": "i", "resources": with("2")}],
            "overhead": {"cpu": "1"}});
        let some = pod(spec, json!({}));
        assert_eq!(requested(&some, "cpu"), Some(3.0));
        assert_eq!(requested(&some, "memory"), None);
        assert_eq!(limit(&some, "cpu"), None, "`b` has no limit");
        let spec = json!({"containers": [
            {"name": "a", "resources": with("1")}, {"name": "b", "resources": with("2")}]});
        assert_eq!(limit(&pod(spec, json!({})), "cpu"), Some(3.0));
    }

    #[test]
    fn test_owner() {
        let owned = |kind: &str, name: &str| -> Pod {
            serde_json::from_value(json!({"metadata": {
                "labels": {"pod-template-hash": "7cfb"},
                "ownerReferences": [{"apiVersion": "v1", "uid": "", "controller": true,
                    "kind": kind, "name": name}]}}))
            .expect("a pod")
        };
        assert_eq!(
            owner(&owned("ReplicaSet", "core-dns-7cfb")),
            "Deployment/core-dns"
        );
        assert_eq!(owner(&owned("ReplicaSet", "lone")), "ReplicaSet/lone");
        assert_eq!(owner(&owned("DaemonSet", "ds")), "DaemonSet/ds");
        assert_eq!(owner(&Pod::default()), "");
    }

    #[test]
    fn test_gone_keeps_identity() {
        let last = stats(
            &pod(one(), json!({})),
            Usage { cpu: 1.0, mem: 1.0 },
            Timestamp(0),
        );
        let gone = last.gone();
        assert_eq!(gone.status.to_str(), Ok("Gone"));
        assert_eq!((gone.status_code, gone.containers), (GONE_CODE, 1));
        assert!(gone.cpu.is_nan());
    }
}
