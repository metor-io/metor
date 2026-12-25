//! Runs the systems against a fake API server whose pod watch drops once and
//! which has metrics for pods but not for nodes.

mod common;

#[path = "common/api.rs"]
mod api;

use std::time::Duration;

const RUN: Duration = Duration::from_secs(8);

/// Points the kubeconfig at `addr`.
fn use_server(addr: std::net::SocketAddr) -> tempfile::NamedTempFile {
    let config = serde_json::json!({
        "apiVersion": "v1", "kind": "Config", "current-context": "t",
        "clusters": [{"name": "t", "cluster": {"server": format!("http://{addr}")}}],
        "users": [{"name": "t", "user": {}}],
        "contexts": [{"name": "t", "context": {"cluster": "t", "user": "t"}}]});
    let file = tempfile::NamedTempFile::new().expect("a temp file");
    std::fs::write(file.path(), config.to_string()).expect("writes");
    // SAFETY: this is the only test in the process, and no other thread that
    // reads the environment has started.
    unsafe { std::env::set_var("KUBECONFIG", file.path()) };
    file
}

#[test]
fn test_systems_follow_the_api() {
    let _kubeconfig = use_server(api::serve());
    let seen = common::observe(RUN, 10.0);
    println!("{seen:#?}");

    assert!(seen.frames.iter().all(|&n| n > 0), "{:?}", seen.frames);
    assert_eq!((seen.pods_connected, seen.pods_total), (1, 3));
    assert_eq!(seen.pods["a/web_0"], ["Running"]);
    assert_eq!(seen.pods["a/loop"], ["CrashLoopBackOff"]);
    assert_eq!(seen.pods["b/old"], ["Running", "Gone"]);
    assert_eq!(seen.pods["c/new"], ["Running"], "the watch resumed");

    assert_eq!(seen.pod_metrics_ok, 1);
    assert_eq!(seen.pod_cpu["a/web_0"], 0.25);
    assert!(seen.pod_cpu["a/loop"].is_nan(), "no usage reported");
    assert_eq!(seen.node_metrics_ok, 0);
    let (status, pods, cpu_pct) = &seen.nodes["n1"];
    assert_eq!((status.as_str(), *pods), ("Ready", 3));
    assert!(cpu_pct.is_nan());

    assert_eq!(seen.workloads["a/web"], ("Degraded".into(), 1, 2));
    assert_eq!((seen.degraded, seen.jobs_total), (1, 0));
    assert_eq!(seen.services["a/web"], ("Ready".into(), 1));

    let logged = |text: &str| seen.logs.iter().filter(|l| l.contains(text)).count();
    assert_eq!(seen.warnings, 1);
    assert_eq!(logged("a/loop  BackOff: restarting (x3)"), 1);
    assert_eq!(logged("reading metrics"), 1, "{:?}", seen.logs);
    let raised = |id: &str| seen.alarms.iter().any(|a| a.contains(id));
    assert!(raised("crash_looping"), "{:?}", seen.alarms);
    assert!(!raised("api_disconnected"), "{:?}", seen.alarms);
}
