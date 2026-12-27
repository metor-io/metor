//! The `k8s` pack: the state of a Kubernetes cluster, sampled from watches.
//!
//! [`pods`], [`workloads`], [`jobs`], [`services`], and [`nodes`] each watch
//! one group of kinds and write one frame. [`events`] turns Kubernetes events
//! into log lines, and [`health`] raises alarms from the other systems'
//! counts. All but `health` are async, and only read from the cluster.

pub mod client;
pub mod events;
pub mod health;
pub mod jobs;
pub mod nodes;
pub mod pods;
pub mod quantity;
pub mod sample;
pub mod services;
pub mod table;
pub mod workloads;

pub use events::{Events, EventsState};
pub use health::HealthState;
pub use jobs::{Jobs, JobsState};
pub use nodes::{Nodes, NodesState};
pub use pods::{Pods, PodsState};
pub use services::{Services, ServicesState};
pub use workloads::{Workloads, WorkloadsState};

use metor_fsw_3::SystemTable;

/// Returns a table of the pack's systems, each registered under its module's
/// name.
pub fn pack() -> SystemTable {
    let mut table = SystemTable::new();
    // PANIC Safety: these static record schemas are compatible.
    table
        .register_async("pods", pods::pods(), PodsState::new)
        .expect("valid records");
    table
        .register_async("workloads", workloads::workloads(), WorkloadsState::new)
        .expect("valid records");
    table
        .register_async("jobs", jobs::jobs(), JobsState::new)
        .expect("valid records");
    table
        .register_async("services", services::services(), ServicesState::new)
        .expect("valid records");
    table
        .register_async("nodes", nodes::nodes(), NodesState::new)
        .expect("valid records");
    table
        .register_async("events", events::events(), EventsState::new)
        .expect("valid records");
    table
        .register("health", health::health(), HealthState::default)
        .expect("valid records");
    table
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
