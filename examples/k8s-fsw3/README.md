# k8s-fsw3

Telemetry of the Kubernetes cluster it runs in. The `k8s` pack watches the
API server and publishes pods, workloads, jobs, services, and nodes as
`FrameMap` frames, once a second. A layout for the browser build of
metor-panel shows them. It only reads from the cluster. [DESIGN.md](DESIGN.md)
has the reasons.

```
systems/k8s/      k8s-systems-3: the systems and pack()
sim.py            the target: six watching systems, health, and a db
presets/k8s.json  the panel layout
deploy/           the Kubernetes config
tests/            the systems against a fake API server and a real cluster
```

## From a workstation

`sim.py` uses the current kubeconfig context, so it runs without deploying
anything:

```
metor run examples/k8s-fsw3/sim.py
```

The db listens on port 2250 and stores its data in `METOR_K8S_DB_PATH`.
`METOR_K8S_DB_PORT` moves the port. The db has no login, so anyone who
reaches that port can read it.

## In a cluster

These steps load the images straight into a k3s node. For any other cluster,
push them to a registry and name them in an overlay like
`deploy/overlays/dev`.

```
just k8s-example-images
just k8s-example-load
kubectl apply -k examples/k8s-fsw3/deploy/overlays/dev
kubectl -n metor-k8s-example port-forward svc/k8s-panel 2280
```

Open http://localhost:2280/. The panel needs WebGPU, which browsers allow only
on https and localhost.

It creates the namespace `metor-k8s-example`, and a ClusterRole and binding
named `metor-k8s-example-telemetry` that allow `get`, `list`, and `watch`.
To remove it all:

```
kubectl delete -k examples/k8s-fsw3/deploy/overlays/dev
```

The panel has no login. Anyone who can reach it can read the cluster's
telemetry and write to the db. The NetworkPolicy keeps other pods away from
the db port, on clusters that enforce policies.

## On a tailnet

`deploy/overlays/tailscale` serves the panel at
`https://k8s-panel.<tailnet>.ts.net/` through the
[Tailscale operator](https://tailscale.com/docs/kubernetes-operator), with no
port-forward. The operator needs setting up once per cluster:

1. In the Tailscale admin console, turn on MagicDNS and HTTPS certificates,
   and merge this into the tailnet policy. Replace the group with whoever may
   use the panel.

   ```
   "tagOwners": {
     "tag:k8s-operator": ["autogroup:admin"],
     "tag:k8s": ["tag:k8s-operator"],
     "tag:metor-k8s-example": ["tag:k8s-operator"],
   },
   "grants": [
     {"src": ["autogroup:admin"], "dst": ["tag:metor-k8s-example"], "ip": ["tcp:443"]},
   ],
   ```

   Grants only add access. The default policy lets every member reach every
   device, so the grant restricts nothing until that rule is narrowed.
2. Create an OAuth client with write access to Services, Devices Core, and
   Auth Keys, all with `tag:k8s-operator`.
3. Store it in the cluster and install the operator:

   ```
   kubectl create namespace tailscale
   read -rp 'client id: ' id; read -rsp 'client secret: ' secret; echo
   kubectl -n tailscale create secret generic operator-oauth \
     --from-file=client_id=<(printf %s "$id") \
     --from-file=client_secret=<(printf %s "$secret")
   helm upgrade --install tailscale-operator tailscale-operator \
     --repo https://pkgs.tailscale.com/helmcharts --namespace tailscale --wait
   ```

   These lines are for bash. They keep the secret out of the shell history.

Then apply the overlay in place of `dev`, and read the address from the
Ingress. The first certificate can take a minute or two.

```
kubectl apply -k examples/k8s-fsw3/deploy/overlays/tailscale
kubectl -n metor-k8s-example get ingress k8s-panel
```

Everyone who reaches the panel can also write to the db. To take the panel off
the tailnet, delete the Ingress while the operator is still running, so that
it can remove its device.

## What it publishes

```
cluster.pods.pods.namespaces.<namespace>.pods.<pod>.cpu
cluster.workloads.workloads.namespaces.<namespace>.deployments.<name>.ready
cluster.nodes.nodes.nodes.<node>.mem_pct
```

- A `.` in an object's name becomes `_`.
- A deleted object's last entry has the status `Gone`. It stays in the panel's
  tables until the telemetry pod restarts.
- CPU and memory usage come from metrics-server. Without it they are NaN.
- Warning events are logged, so they appear in the panel's log pane.
- Past `max_items` objects of a kind the rest are left out, `shown` is less
  than `total`, and a warning is logged.

## Limits

The db never deletes data, and keeps files open for every object it has seen.
See [Size](DESIGN.md#size) for how fast it grows. In the cluster it lives on
an 8 Gi `emptyDir`: when that fills, Kubernetes evicts the pod, and its
replacement starts with an empty db.

The watching systems allocate in steady state, which fsw-3 systems normally
must not: kube-rs allocates for every change it receives. They run on their
own thread, apart from the cycle.

## Tests

```
cargo test -p k8s-systems-3 --no-default-features
cargo test -p k8s-fsw3
cargo test -p k8s-fsw3 --test live -- --ignored --nocapture
```

The last one reads the current kubeconfig context and prints what it saw.
