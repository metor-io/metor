"""Watches a Kubernetes cluster and records its pods, workloads, jobs,
services, and nodes in a db that serves a panel.

Inside a pod the systems use the pod's service account. Elsewhere they use
the current kubeconfig context.

`METOR_K8S_DB_PORT` moves the db off 2250, and `METOR_K8S_DB_PATH` keeps it in
a directory of your choice instead of a temporary one."""

import os

from k8s_pack import Events, Health, Jobs, Nodes, Pods, Services, Workloads
from metor_config import Db, Target

db_port = os.environ.get("METOR_K8S_DB_PORT", "2250")
db_path = os.environ.get("METOR_K8S_DB_PATH")

fsw = Target(cycle_rate=10.0, namespace="cluster")

pods = fsw.add("pods", Pods(rate_hz=1.0, max_items=500, metrics=True), thread="k8s")
workloads = fsw.add("workloads", Workloads(rate_hz=1.0, max_items=200), thread="k8s")
jobs = fsw.add("jobs", Jobs(rate_hz=1.0, max_items=200), thread="k8s")
services = fsw.add("services", Services(rate_hz=1.0, max_items=200), thread="k8s")
nodes = fsw.add("nodes", Nodes(rate_hz=1.0, max_items=200, metrics=True), thread="k8s")
fsw.add("events", Events(include_normal=False), thread="k8s")
fsw.add(
    "health",
    Health(
        pods=pods.pods,
        workloads=workloads.workloads,
        jobs=jobs.jobs,
        services=services.services,
        nodes=nodes.nodes,
    ),
)

fsw.add("db", Db(listen=f"0.0.0.0:{db_port}", path=db_path, all=True), thread="db")
