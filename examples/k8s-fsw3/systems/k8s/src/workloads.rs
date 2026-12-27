//! `workloads`: replica counts of Deployments, StatefulSets, and DaemonSets.

use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use metor_fsw_3::{Fields, Frame, FrameMap, FrameStr, MakeError, Output, Stop, Timestamp, system};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::client::{Client, Feed};
use crate::sample::{KindParams, Pace, count, len, since, text};
use crate::table::{Entry, GONE, GONE_CODE, Row, Table, insert, union};

/// One workload's replicas.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct WorkloadStats {
    pub status: FrameStr<32>,
    #[fsw(metadata(
        enum_variants = "Unknown,Progressing,Degraded,Available,ScaledToZero,,,,Gone"
    ))]
    pub status_code: u32,
    pub desired: u32,
    pub ready: u32,
    /// Replicas made from the current template.
    pub updated: u32,
    pub available: u32,
    /// Replicas short of `desired`.
    pub missing: u32,
    #[fsw(unit = "s")]
    pub age_s: f64,
}

impl Entry for WorkloadStats {
    fn gone(self) -> Self {
        Self {
            status: text(GONE),
            status_code: GONE_CODE,
            ready: 0,
            updated: 0,
            available: 0,
            missing: 0,
            ..self
        }
    }
}

/// The workloads of one namespace.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
#[repr(C)]
pub struct NsWorkloads {
    pub deployments: FrameMap<String, WorkloadStats>,
    pub statefulsets: FrameMap<String, WorkloadStats>,
    pub daemonsets: FrameMap<String, WorkloadStats>,
}

/// Every workload, by namespace, kind, and name.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[frame(name = "workloads", max_len = 256 * 1024)]
#[repr(C)]
pub struct Workloads {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// 1 while the API server answers.
    pub connected: u32,
    pub total: u32,
    /// Workloads written after the cut to `max_items` of each kind.
    pub shown: u32,
    /// Workloads with fewer available replicas than desired.
    pub degraded: u32,
    pub deployments: u32,
    pub statefulsets: u32,
    pub daemonsets: u32,
    pub progressing: u32,
    pub namespaces: FrameMap<String, NsWorkloads>,
}

/// The meaning of `status_code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Code {
    Progressing = 1,
    Degraded = 2,
    Available = 3,
    ScaledToZero = 4,
}

/// Replica counts, as every kind of workload reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Replicas {
    /// Whether the controller has seen the current spec.
    observed: bool,
    desired: u32,
    ready: u32,
    updated: u32,
    available: u32,
    /// Replicas a finished rollout leaves updated.
    updating_to: u32,
}

impl Replicas {
    fn code(&self) -> Code {
        if !self.observed {
            Code::Progressing
        } else if self.desired == 0 {
            Code::ScaledToZero
        } else if self.updated < self.updating_to {
            Code::Progressing
        } else if self.available < self.desired {
            Code::Degraded
        } else {
            Code::Available
        }
    }

    fn stats(&self, meta: &ObjectMeta, now: Timestamp) -> WorkloadStats {
        let code = self.code();
        WorkloadStats {
            status: text(match code {
                Code::Progressing => "Progressing",
                Code::Degraded => "Degraded",
                Code::Available => "Available",
                Code::ScaledToZero => "ScaledToZero",
            }),
            status_code: code as u32,
            desired: self.desired,
            ready: self.ready,
            updated: self.updated,
            available: self.available,
            missing: self.desired.saturating_sub(self.available),
            age_s: since(meta.creation_timestamp.as_ref(), now),
        }
    }
}

fn observed(meta: &ObjectMeta, generation: Option<i64>) -> bool {
    generation >= meta.generation
}

fn deployment(object: &Deployment) -> Replicas {
    let status = object.status.clone().unwrap_or_default();
    let desired = object.spec.as_ref().and_then(|s| s.replicas);
    let desired = desired.map_or(1, |n| count(Some(n)));
    Replicas {
        observed: observed(&object.metadata, status.observed_generation),
        desired,
        ready: count(status.ready_replicas),
        updated: count(status.updated_replicas),
        available: count(status.available_replicas),
        updating_to: desired,
    }
}

fn statefulset(object: &StatefulSet) -> Replicas {
    let status = object.status.clone().unwrap_or_default();
    let spec = object.spec.as_ref();
    let desired = spec.and_then(|s| s.replicas);
    let desired = desired.map_or(1, |n| count(Some(n)));
    let strategy = spec.and_then(|s| s.update_strategy.as_ref());
    let partition = strategy
        .and_then(|s| s.rolling_update.as_ref())
        .map_or(0, |r| count(r.partition));
    let manual = strategy.and_then(|s| s.type_.as_deref()) == Some("OnDelete");
    Replicas {
        observed: observed(&object.metadata, status.observed_generation),
        desired,
        ready: count(status.ready_replicas),
        updated: count(status.updated_replicas),
        available: count(status.available_replicas),
        updating_to: if manual {
            0
        } else {
            desired.saturating_sub(partition)
        },
    }
}

fn daemonset(object: &DaemonSet) -> Replicas {
    let status = object.status.clone().unwrap_or_default();
    let desired = count(Some(status.desired_number_scheduled));
    let strategy = object
        .spec
        .as_ref()
        .and_then(|s| s.update_strategy.as_ref());
    let manual = strategy.and_then(|s| s.type_.as_deref()) == Some("OnDelete");
    Replicas {
        observed: observed(&object.metadata, status.observed_generation),
        desired,
        ready: count(Some(status.number_ready)),
        updated: count(status.updated_number_scheduled),
        available: count(status.number_available),
        updating_to: if manual { 0 } else { desired },
    }
}

/// The workloads system's state.
#[derive(Debug)]
pub struct WorkloadsState {
    pace: Pace,
    client: Client,
    feeds: (Feed<Deployment>, Feed<StatefulSet>, Feed<DaemonSet>),
    deployments: Table<WorkloadStats>,
    statefulsets: Table<WorkloadStats>,
    daemonsets: Table<WorkloadStats>,
}

impl WorkloadsState {
    pub fn new(p: KindParams) -> Result<Self, MakeError> {
        let client = Client::start()?;
        Ok(Self {
            pace: Pace::new(p.rate_hz),
            feeds: (client.watch(), client.watch(), client.watch()),
            deployments: Table::new("deployments", p.max_items),
            statefulsets: Table::new("statefulsets", p.max_items),
            daemonsets: Table::new("daemonsets", p.max_items),
            client,
        })
    }

    /// Reads the workloads, and returns the frame's fixed part once there is
    /// one.
    fn sample(&mut self, now: Timestamp) -> Option<Workloads> {
        self.client.log_reports();
        let deployments = self.feeds.0.objects()?;
        let statefulsets = self.feeds.1.objects()?;
        let daemonsets = self.feeds.2.objects()?;
        let deployments = deployments
            .iter()
            .map(|o| Row::new(&**o, deployment(o).stats(&o.metadata, now)));
        let statefulsets = statefulsets
            .iter()
            .map(|o| Row::new(&**o, statefulset(o).stats(&o.metadata, now)));
        let daemonsets = daemonsets
            .iter()
            .map(|o| Row::new(&**o, daemonset(o).stats(&o.metadata, now)));
        let kinds: [Vec<_>; 3] = [
            deployments.collect(),
            statefulsets.collect(),
            daemonsets.collect(),
        ];
        let all = || kinds.iter().flatten().map(|r| &r.value);
        let progressing = Code::Progressing as u32;
        let fixed = Workloads {
            timestamp: now,
            connected: self.client.connected().into(),
            total: len(all().count()),
            shown: 0,
            degraded: len(all().filter(|w| w.missing > 0).count()),
            deployments: len(kinds[0].len()),
            statefulsets: len(kinds[1].len()),
            daemonsets: len(kinds[2].len()),
            progressing: len(all().filter(|w| w.status_code == progressing).count()),
            namespaces: FrameMap::EMPTY,
        };
        let [deployments, statefulsets, daemonsets] = kinds;
        self.deployments.update(deployments);
        self.statefulsets.update(statefulsets);
        self.daemonsets.update(daemonsets);
        let shown = self.tables().map(|t| t.shown()).iter().sum();
        Some(Workloads {
            shown: len(shown),
            ..fixed
        })
    }

    fn tables(&self) -> [&Table<WorkloadStats>; 3] {
        [&self.deployments, &self.statefulsets, &self.daemonsets]
    }

    fn write(&self, fixed: &Workloads, out: &mut Output<Workloads>) {
        let namespaces = union(self.tables().map(Table::namespaces));
        let empty = NsWorkloads {
            deployments: FrameMap::EMPTY,
            statefulsets: FrameMap::EMPTY,
            daemonsets: FrameMap::EMPTY,
        };
        // A failed write is counted and logged by the runtime.
        let _ = out.write_with(fixed, |w| {
            w.map(
                |f| &f.namespaces,
                namespaces.len(),
                |m| {
                    for namespace in namespaces {
                        let [deploy, stateful, daemon] = self.tables().map(|t| t.within(namespace));
                        let mut entry = m.insert(namespace, &empty)?;
                        entry.map(|n| &n.deployments, deploy.len(), |m| insert(m, deploy))?;
                        entry.map(|n| &n.statefulsets, stateful.len(), |m| insert(m, stateful))?;
                        entry.map(|n| &n.daemonsets, daemon.len(), |m| insert(m, daemon))?;
                    }
                    Ok(())
                },
            )
        });
    }
}

#[system]
/// Writes every workload `rate_hz` times a second.
pub async fn workloads(
    #[state] state: &mut WorkloadsState,
    workloads: &mut Output<Workloads>,
    stop: Stop,
) {
    while state.pace.wait(&stop).await {
        if let Some(fixed) = state.sample(Timestamp::now()) {
            state.write(&fixed, workloads);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn replicas(desired: u32, updated: u32, available: u32) -> Replicas {
        Replicas {
            observed: true,
            desired,
            ready: available,
            updated,
            available,
            updating_to: desired,
        }
    }

    #[test]
    fn test_code() {
        assert_eq!(replicas(3, 3, 3).code(), Code::Available);
        assert_eq!(replicas(3, 1, 3).code(), Code::Progressing);
        assert_eq!(replicas(3, 3, 2).code(), Code::Degraded);
        assert_eq!(replicas(0, 0, 0).code(), Code::ScaledToZero);
        let unseen = Replicas {
            observed: false,
            ..replicas(3, 3, 3)
        };
        assert_eq!(unseen.code(), Code::Progressing);
        let stats = replicas(3, 3, 1).stats(&ObjectMeta::default(), Timestamp(0));
        assert_eq!((stats.missing, stats.gone().missing), (2, 0));
    }

    #[test]
    fn test_deployment_defaults_to_one_replica() {
        let object: Deployment = serde_json::from_value(json!({
            "metadata": {"generation": 2}, "spec": {"selector": {}, "template": {}},
            "status": {"observedGeneration": 1}}))
        .expect("a deployment");
        let replicas = deployment(&object);
        assert_eq!((replicas.desired, replicas.available), (1, 0));
        assert!(!replicas.observed);
    }

    #[test]
    fn test_statefulset_partition_and_on_delete() {
        let set = |strategy| -> StatefulSet {
            serde_json::from_value(json!({"metadata": {}, "spec": {
                "replicas": 3, "selector": {}, "template": {}, "serviceName": "s",
                "updateStrategy": strategy}}))
            .expect("a statefulset")
        };
        let partitioned = json!({"type": "RollingUpdate", "rollingUpdate": {"partition": 2}});
        assert_eq!(statefulset(&set(partitioned)).updating_to, 1);
        let manual = json!({"type": "OnDelete"});
        assert_eq!(statefulset(&set(manual)).updating_to, 0);
    }
}
