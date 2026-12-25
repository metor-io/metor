# k8s-fsw3: Kubernetes cluster telemetry

Status: implemented, revision 3.

## Goal

An example that runs inside a Kubernetes cluster, publishes the state of its
pods, workloads, jobs, services, and nodes as `FrameMap` frames, and shows
them in the browser build of metor-panel. It ships with the Kubernetes config
that runs both.

It is read-only. Commands such as scale and restart are out of scope, but the
layout leaves room for them (see [Commands later](#commands-later)).

## Decisions

| Topic | Decision |
| --- | --- |
| GUI | A preset on the panel's existing views. No k8s code in metor-panel. |
| Control | Read-only now, commands later. |
| API access | kube-rs watches, held in memory. |
| Usage data | `metrics.k8s.io` (metrics-server). |
| Resources | Pods, Deployments, StatefulSets, DaemonSets, Jobs, CronJobs, Services, Nodes, Events. |
| Keys | Nested by namespace, then real object name. |
| Deleted objects | One final entry with status `Gone`. Growth of old keys is accepted. |
| States | Text for people, and a numeric code for alarms and plots. |
| Systems | One async system per kind. |
| Rate | 1 Hz for every frame. |
| Scale | 500 pods, 200 of each other kind, configurable. |
| Alarms | A few cluster-level alarms on fixed count fields. |
| Topology | Two Deployments: telemetry and panel. |
| Db address | An address map in panel-tunnel. |
| Landing page | panel-tunnel redirects `/` to the preset. |
| Access | `kubectl port-forward` to a ClusterIP Service, or a tailnet through an optional overlay. |
| Db exposure | NetworkPolicy: only panel pods reach the db port. |
| Storage | `emptyDir` with a size limit. |
| Images | Nix `dockerTools`. |
| Manifests | Kustomize. |

## Overview

```
 API server ──watch──▶ telemetry pod                    panel pod
 metrics.k8s.io ─poll─▶  metor run                        panel-tunnel
                           pods, workloads, jobs,           serves wasm + preset
                           services, nodes, events          /tunnel ──TCP──┐
                           health (alarms)                        ▲        │
                           db :2250 ◀─────────────────────────────┼────────┘
                                                                  │
                                         browser ──port-forward───┘
```

```
examples/k8s-fsw3/
  DESIGN.md, README.md
  sim.py                 the target
  systems/k8s/           k8s-systems-3: the pack
  presets/k8s.json       the panel layout
  deploy/base/           kustomize base
  deploy/overlays/dev/   locally built image tags
  tests/
```

## Systems

| System | Kind | Watches | Polls | Output |
| --- | --- | --- | --- | --- |
| `pods` | async | Pods | pod metrics | `Pods` |
| `workloads` | async | Deployments, StatefulSets, DaemonSets | | `Workloads` |
| `jobs` | async | Jobs, CronJobs | | `Jobs` |
| `services` | async | Services, EndpointSlices | | `Services` |
| `nodes` | async | Nodes, Pods | node metrics | `Nodes` |
| `events` | async | Events | | `Events`, log lines |
| `health` | cyclic | | | alarms |

Pods are watched twice, by `pods` and by `nodes`, which sums requests per
node. That is the cost of independent systems.

`health` is separate because an async system can't take `Alarms`. It reads
the other systems' frames through `Input<T>` and uses only their fixed count
fields.

### Talking to the API

Each async system's state owns a `Client`: a tokio runtime with one worker
thread, running one kube-rs `reflector` per watched kind. The system itself
stays on stellarator. It wakes at `rate_hz`, reads the reflectors' stores,
and writes a frame.

- The runtime is dropped with the state, which ends its watches.
- The log port belongs to the system's thread, so lines logged on the tokio
  thread are lost. Watch errors and events cross to the system through a
  bounded channel and are logged there.
- `kube::Config::infer` picks the in-cluster service account or a kubeconfig,
  so `metor run sim.py` also works from a workstation.
- A failed watch retries with backoff. The system keeps publishing what it
  last knew, with `connected` at 0.
- `connected` comes from asking for `/version` every 5 s, since an open watch
  on a quiet kind can't tell a lost server from a lack of changes.
- Nothing is published before the first full list arrives.

A reflector allocates on every change, and reading a store allocates a list.
This breaks the rule against allocating in steady state. It stays off the
cycle thread, and the README says so.

## Frames

Names follow `cluster.<system>.<port>.<map>.<key>.<field>`:

```
cluster.pods.pods.namespaces.kube-system.pods.coredns-7cfb7bc9c7-kj8ln.cpu
cluster.workloads.workloads.namespaces.metor-ci.statefulsets.metor-ci-runner.ready
cluster.nodes.nodes.nodes.node-1.mem_pct
```

```rust
#[frame(name = "pods", max_len = 320 * 1024)]
pub struct Pods {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    pub connected: u32,
    /// Pods in the cluster, and pods written after the cut to `max_items`.
    pub total: u32,
    pub shown: u32,
    pub running: u32,
    pub pending: u32,
    pub failed: u32,
    pub crash_looping: u32,
    pub metrics_ok: u32,
    pub namespaces: FrameMap<String, NsPods>,
}

pub struct NsPods {
    pub total: u32,
    pub ready: u32,
    pub pods: FrameMap<String, PodStats>,
}
```

Every other frame has the same shape: `timestamp`, `connected`, `total`,
`shown`, kind-specific counts, then the map. `Nodes` has no namespace level.
`Pods` and `Nodes` also carry `metrics_ok`, `Workloads` carries `degraded`,
and `Services` carries `without_endpoints`.

### Entries

| Entry | Fields |
| --- | --- |
| `PodStats` | `status`, `status_code`, `ready`, `containers`, `restarts`, `age_s`, `cpu`, `cpu_request`, `cpu_limit`, `mem`, `mem_request`, `mem_limit`, `owner`, `node` |
| `WorkloadStats` | `status`, `status_code`, `desired`, `ready`, `updated`, `available`, `missing`, `age_s` |
| `JobStats` | `status`, `status_code`, `active`, `succeeded`, `failed`, `age_s`, `duration_s` |
| `CronJobStats` | `status`, `schedule`, `suspended`, `active`, `since_last_s` |
| `ServiceStats` | `status`, `kind`, `cluster_ip`, `external_ip`, `ports`, `endpoints_ready`, `endpoints`, `age_s` |
| `NodeStats` | `status`, `status_code`, `schedulable`, `memory_pressure`, `disk_pressure`, `pid_pressure`, `taints`, `pods`, `pods_max`, `cpu`, `cpu_requested`, `cpu_allocatable`, `cpu_pct`, `mem`, `mem_requested`, `mem_allocatable`, `mem_pct`, `kubelet`, `age_s` |

- `NsWorkloads` holds three maps, `deployments`, `statefulsets`, and
  `daemonsets`, all of `WorkloadStats`. `NsJobs` holds `jobs` and `cronjobs`.
- CPU is in cores, memory in bytes with unit `B`, percentages 0 to 100 with
  unit `%`.
- CPU and memory fields are `f64`. A value that is unset, such as a missing
  limit, or unavailable, such as usage without metrics-server, is NaN.
- Text fields are `FrameStr`, cut to 16 to 64 bytes by field.
- `owner` names the workload: a ReplicaSet's hash suffix is removed, so the
  pod shows `Deployment/coredns`.

### States

`status` reads like kubectl's STATUS column: a waiting container's reason
such as `CrashLoopBackOff`, else a termination reason, else the phase.
`status_code` is coarse and stable. A pod is CrashLooping when its reason is
`CrashLoopBackOff`, or when a container that has restarted twice fails again
within 10 minutes. The second rule is needed because k3s 1.36 reports `Error`
through the whole backoff.

| Code | Pods | Workloads | Jobs | Nodes |
| --- | --- | --- | --- | --- |
| 0 | Unknown | | | Unknown |
| 1 | Pending | Progressing | Running | NotReady |
| 2 | Running, not ready | Degraded | Failed | Pressure |
| 3 | Ready | Available | Complete | Ready |
| 4 | Succeeded | Scaled to zero | Suspended | Cordoned |
| 5 | Failed | | | |
| 6 | CrashLooping | | | |
| 7 | Terminating | | | |
| 8 | Gone | Gone | Gone | Gone |

The panel names an integer's values from its `enum_variants` metadata, so the
code can show these names in tables too.

### Keys

- A key is the object's name with `.` replaced by `_`, since a key is one
  path segment. If two names in a map become the same key, the second is
  dropped with a warning.
- Entries are written in namespace and name order. Past the limit the rest
  are cut, `shown` falls below `total`, and one warning is logged.
- When an object disappears, its next frame carries one last entry with
  status `Gone`. The db keeps every key it has seen, so the panel still lists
  it, as `Gone` and with the panel's stale tint. Pivot tables can't filter
  rows by value, so these rows stay until the telemetry pod restarts.

## Events

Kubernetes warning events become log lines, so they appear in the panel's log
pane and on its timeline:

```
WARN  metor-ci/metor-ci-runner-0  BackOff: Back-off restarting failed container (x12)
```

Events from before the system started are skipped. A repeated event logs
again when its count rises, at most once every 10 s. `include_normal=True`
adds normal events at info. The `Events` frame carries running counts of both.

## Alarms

| Alarm | Severity | Condition | Debounce |
| --- | --- | --- | --- |
| `node_not_ready` | critical | a node is not ready | 10 samples |
| `workload_degraded` | warning | a workload is below its desired replicas | 60 samples |
| `crash_looping` | warning | a pod is CrashLooping | 5 samples |
| `api_disconnected` | warning | any system's `connected` is 0, or its frames stop for 3 s | 150 cycles |

Samples arrive at 1 Hz, so these are seconds, except for `api_disconnected`,
which is checked on every 10 Hz cycle and so waits 15 s. The 60 s on
`workload_degraded` covers an ordinary rollout. Messages carry the count, not object names.

## Target

```python
fsw = Target(cycle_rate=10.0, namespace="cluster")

pods = fsw.add("pods", Pods(rate_hz=1.0, max_items=500, metrics=True), thread="k8s")
# ... workloads, jobs, services, and nodes alike
fsw.add("events", Events(include_normal=False), thread="k8s")
fsw.add("health", Health(pods=pods.pods, ...))

fsw.add("db", Db(listen=f"0.0.0.0:{db_port}", path=db_path, all=True), thread="db")
```

`db_port` and `db_path` come from the environment. There is no `Publish`
link, since the db serves the panel.

## Panel preset

`presets/k8s.json`, one tab per question an operator asks:

| Tab | Contents |
| --- | --- |
| Overview | Count readouts, cluster CPU and memory plots, alarms, logs |
| Workloads | Pivot tables of Deployments, StatefulSets, DaemonSets, Jobs, CronJobs |
| Pods | Pivot table of every pod |
| Services | Pivot table of every service |
| Nodes | Pivot table of nodes, with gradients on the percent columns |
| Explore | The component outline on `cluster` |

Tables use a row pattern, which makes namespace and name their own columns:

```
cluster.pods.pods.namespaces.{namespace}.pods.{pod}
```

The panel names a tab after what is in it, so these names are not in the file.
Plots bind only to fixed fields, so the preset works on any cluster.
`Nodes` carries cluster totals of CPU and memory for this.

## panel-tunnel changes

Two flags and compressed files, none specific to Kubernetes:

- `--map 127.0.0.1:2250=k8s-telemetry:2250` dials the right side when the
  page asks for the left side. It matches the exact target, resolves the name
  on each connection, and permits nothing else.
- `--open 'connect=127.0.0.1:2250&preset=/presets/k8s.json'` redirects a
  request for `/` with no query to `/` with this one.

- A `.br` or `.gz` beside a served file is sent in its place. The wasm is
  82 MB, and 13 MB with brotli, which matters over a relayed tailnet
  connection. The image carries both.

The panel itself doesn't change.

## Images

| Image | Contents |
| --- | --- |
| `metor-k8s-telemetry` | `metor`, `/app/deploy.json`, `/app/packs/<triple>/` |
| `metor-k8s-panel` | `panel-tunnel`, the wasm panel, the preset |

- `metor build` resolves `sim.py` to `deploy.json` during the image build, so
  the image needs neither Python nor cargo. The build rewrites the pack path
  in that file to `/app/packs`.
- Rates and limits are therefore fixed at build time. To change them without
  a rebuild, mount another `deploy.json`.
- `wasm-bindgen` is pinned to the version in `Cargo.lock`, 0.2.130 today.
- `metor run` stops cleanly on SIGTERM as it does on SIGINT. panel-tunnel exits
  on either. Both matter because a process running as PID 1 ignores a signal it
  doesn't handle, and Kubernetes would wait out the grace period.

## Kubernetes config

`deploy/base`:

- Namespace `metor-k8s-example`.
- ServiceAccount, ClusterRole, and binding for telemetry. Verbs are `get`,
  `list`, and `watch` on the kinds above, and `get` and `list` on
  `metrics.k8s.io` pods and nodes. No Secrets or ConfigMaps.
- Telemetry Deployment: one replica, `Recreate`, db on an `emptyDir` at
  `/data`, TCP readiness probe on 2250.
- Panel Deployment, with no service account token mounted.
- ClusterIP Services `k8s-telemetry:2250` and `k8s-panel:2280`.
- NetworkPolicy: telemetry accepts 2250 only from panel pods. It has no
  effect on a cluster whose network plugin doesn't enforce policies.
- Both containers run as non-root with a read-only root filesystem.
- Telemetry runs without a seccomp profile, because metor needs io_uring and
  containerd's default profile blocks it. A namespace that enforces the
  `baseline` or `restricted` pod security standard rejects it. A `Localhost`
  profile that adds the io_uring calls would be tighter, but has to be
  installed on every node.

```
just k8s-example-images          # build both images with nix
just k8s-example-load            # sudo k3s ctr images import
kubectl apply -k examples/k8s-fsw3/deploy/overlays/dev
kubectl -n metor-k8s-example port-forward svc/k8s-panel 2280
```

Then open http://localhost:2280/. The panel needs WebGPU, which browsers
allow only on https and localhost, so a plain http NodePort won't work. The
panel has no login: anyone who can reach it can read the cluster's telemetry
and write to the db.

`deploy/overlays/tailscale` adds an Ingress for the Tailscale operator, which
gives the panel https and leaves access to the tailnet's policy. It also adds a
NetworkPolicy that admits only the operator's namespace to the panel. The
tailnet decides who gets in, but everyone who does may write to the db.

## Size

| | Per pod | 500 pods | |
| --- | --- | --- | --- |
| Frame | ~265 B | ~130 KB | from the field layout |
| Db growth | ~330 B/s | ~165 KB/s, ~14 GB/day | from the field layout |
| Db size at the start | ~0.75 MB | ~380 MB | measured |
| File mappings | ~30 | ~15,000 | measured |
| Memory | | ~200 MB | measured, debug build |

The measurements used synthetic pods for up to 3 minutes. That is too short to
see the db grow, because it writes into blocks it already holds.

The last three rows count every pod the db has ever seen, not only those
running. Linux allows a process 65,530 mappings by default
(`vm.max_map_count`), which is about 2,100 pods over the life of the telemetry
pod. A cluster that replaces pods often, such as one running many CronJobs,
needs a higher limit or a regular restart of the telemetry pod.

A cluster of about 15 pods and 25 other objects writes about 1 GB/day.

The db never deletes data it recorded itself, so the volume fills. With an
`emptyDir` limit of 8 Gi that takes about a week on the small cluster and
about 13 hours at 500 pods. Kubernetes then evicts the pod, and its
replacement starts with an empty db.

## Tests

- Unit: status and quantity parsing, key making, owner names, `Gone`
  entries, the cut at the limit, and request sums. They run on fixture
  objects, with no API server.
- Integration, in process: the pack against a small HTTP server replaying
  recorded list and watch responses, including a dropped watch and a missing
  metrics API.
- panel-tunnel: `--map` and `--open`, including a refused unmapped target.
- Manifests: `kubectl apply -k --dry-run=server`.
- Live, on a k3s cluster, in `metor-k8s-example`: deploy,
  compare counts with kubectl, crash a test pod and watch the event, alarm,
  and `Gone` entry, check the layout in a browser, then remove it all.

## Commands later

Scale and restart would be inputs on `workloads`, which already holds the
client and knows each object. They would arrive through the db as metor
commands. The write verbs would go in a separate kustomize overlay, so the
base stays read-only. The panel would need a login in front of it first.

## Risks

1. A cluster that replaces pods often reaches the kernel's limit on file
   mappings, as [Size](#size) describes.
2. kube-rs adds a large dependency tree to the workspace's `Cargo.lock` and
   CI time.
