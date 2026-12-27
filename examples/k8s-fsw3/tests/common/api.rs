//! A small API server that replays lists and watches over HTTP.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// How long the first watch of pods stays open.
const FIRST_WATCH: Duration = Duration::from_millis(1500);

/// Serves until the process ends, and returns the address.
pub fn serve() -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("binds");
    let addr = listener.local_addr().expect("bound");
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || answer(stream));
        }
    });
    addr
}

/// Answers one request and closes the connection.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let target = request.split(' ').nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if query.contains("watch=true") {
        return watch(&mut stream, path, query);
    }
    match body(path) {
        Some(body) => respond(&mut stream, "200 OK", &body),
        None => respond(&mut stream, "404 Not Found", &not_found()),
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &Value) -> std::io::Result<()> {
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())
}

/// Streams the changes since the query's resource version. The first watch
/// of pods deletes `b/old` and drops; the next one adds `c/new` and stays.
fn watch(stream: &mut TcpStream, path: &str, query: &str) -> std::io::Result<()> {
    stream.write_all(
        b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n",
    )?;
    if path == "/api/v1/pods" && query.contains("resourceVersion=10") {
        thread::sleep(FIRST_WATCH);
        let old = pod("b", "old", "11", running());
        return writeln!(stream, "{}", json!({"type": "DELETED", "object": old}));
    }
    if path == "/api/v1/pods" && query.contains("resourceVersion=11") {
        let new = pod("c", "new", "12", running());
        writeln!(stream, "{}", json!({"type": "ADDED", "object": new}))?;
    }
    thread::sleep(Duration::from_secs(600));
    Ok(())
}

fn body(path: &str) -> Option<Value> {
    let ready = json!([{"type": "Ready", "status": "True"}]);
    let (kind, items) = match path {
        "/version" => return Some(version()),
        "/api/v1/pods" => (
            "PodList",
            vec![
                pod("a", "web.0", "1", running()),
                pod("a", "loop", "2", looping()),
                pod("b", "old", "3", running()),
            ],
        ),
        "/apis/metrics.k8s.io/v1beta1/pods" => (
            "PodMetricsList",
            vec![json!({
            "metadata": {"name": "web.0", "namespace": "a"},
            "containers": [{"name": "c", "usage": {"cpu": "250m", "memory": "1Mi"}}]})],
        ),
        "/api/v1/nodes" => (
            "NodeList",
            vec![json!({
            "metadata": {"name": "n1", "resourceVersion": "4"},
            "status": {"conditions": ready, "allocatable": {"cpu": "4", "memory": "8Gi"}}})],
        ),
        "/apis/apps/v1/deployments" => (
            "DeploymentList",
            vec![json!({
            "metadata": {"name": "web", "namespace": "a", "resourceVersion": "5"},
            "spec": {"replicas": 2, "selector": {}, "template": {}},
            "status": {"readyReplicas": 1, "availableReplicas": 1, "updatedReplicas": 2}})],
        ),
        "/api/v1/services" => (
            "ServiceList",
            vec![json!({
            "metadata": {"name": "web", "namespace": "a", "resourceVersion": "6"},
            "spec": {"selector": {"app": "web"}, "ports": [{"port": 80}]}})],
        ),
        "/apis/discovery.k8s.io/v1/endpointslices" => (
            "EndpointSliceList",
            vec![json!({
            "metadata": {"name": "web-1", "namespace": "a", "resourceVersion": "7",
                "labels": {"kubernetes.io/service-name": "web"}},
            "addressType": "IPv4", "endpoints": [{"addresses": ["10.0.0.1"]}]})],
        ),
        // The date is ahead of any run, so the event counts as recent.
        "/api/v1/events" => (
            "EventList",
            vec![json!({
            "metadata": {"name": "e", "namespace": "a", "uid": "e", "resourceVersion": "8"},
            "type": "Warning", "reason": "BackOff", "message": "restarting", "count": 3,
            "lastTimestamp": "2100-01-01T00:00:00Z",
            "involvedObject": {"namespace": "a", "name": "loop"}})],
        ),
        "/apis/apps/v1/statefulsets" => ("StatefulSetList", vec![]),
        "/apis/apps/v1/daemonsets" => ("DaemonSetList", vec![]),
        "/apis/batch/v1/jobs" => ("JobList", vec![]),
        "/apis/batch/v1/cronjobs" => ("CronJobList", vec![]),
        _ => return None,
    };
    let metadata = json!({"resourceVersion": "10"});
    Some(json!({"kind": kind, "apiVersion": "v1", "metadata": metadata, "items": items}))
}

fn version() -> Value {
    json!({"major": "1", "minor": "33", "gitVersion": "v1.33.0", "gitCommit": "",
        "gitTreeState": "", "buildDate": "", "goVersion": "", "compiler": "", "platform": ""})
}

fn not_found() -> Value {
    json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
        "message": "the server could not find the requested resource", "reason": "NotFound",
        "code": 404})
}

fn pod(namespace: &str, name: &str, version: &str, status: Value) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": namespace, "resourceVersion": version},
        "spec": {"nodeName": "n1", "containers": [{"name": "c"}]}, "status": status})
}

fn running() -> Value {
    json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]})
}

fn looping() -> Value {
    json!({"phase": "Running", "containerStatuses": [{
        "name": "c", "ready": false, "restartCount": 9, "image": "", "imageID": "",
        "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]})
}
