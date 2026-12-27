//! Runs the systems against the current kubeconfig context, reading only.
//!
//! `cargo test -p k8s-fsw3 --test live -- --ignored --nocapture` prints what
//! they saw.

mod common;

use std::time::Duration;

#[test]
#[ignore = "needs a cluster"]
fn test_systems_read_a_cluster() {
    let seen = common::observe(Duration::from_secs(8), 1.0);
    println!("{seen:#?}");
    assert!(seen.frames.iter().all(|&n| n > 0), "{:?}", seen.frames);
    assert_eq!(seen.pods_connected, 1);
    assert!(!seen.nodes.is_empty(), "nodes");
    assert!(!seen.pods.is_empty(), "pods");
    let faults = seen.logs.iter().filter(|l| l.contains("dropped"));
    assert_eq!(faults.count(), 0, "{:?}", seen.logs);
}
