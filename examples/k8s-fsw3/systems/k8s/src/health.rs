//! `health`: cluster alarms, raised from the counts in the other systems'
//! frames.

use metor_fsw_3::{AlarmCell, AlarmSpec, Alarms, Input, system};

use crate::{Jobs, Nodes, Pods, Services, Workloads};

/// Nodes not ready, for 10 s.
pub const NODE_NOT_READY: AlarmSpec = AlarmSpec::critical("node_not_ready").debounce(10);

/// Workloads below their desired replicas, for long enough that it isn't an
/// ordinary rollout.
pub const WORKLOAD_DEGRADED: AlarmSpec = AlarmSpec::warning("workload_degraded").debounce(60);

/// Pods in CrashLoopBackOff, for 5 s.
pub const CRASH_LOOPING: AlarmSpec = AlarmSpec::warning("crash_looping").debounce(5);

/// The API server not answering a system, or a system not writing, for 15 s
/// at the target's 10 Hz.
pub const API_DISCONNECTED: AlarmSpec = AlarmSpec::warning("api_disconnected").debounce(150);

/// Cycles without a frame before a system counts as silent. Frames come once
/// a second, which is every 10 cycles.
const SILENT: u32 = 30;

/// Whether one system still hears from the API server.
#[derive(Clone, Copy, Debug, Default)]
struct Contact {
    connected: bool,
    /// Cycles since the last frame.
    age: u32,
}

impl Contact {
    /// Advances one cycle, with the `connected` of a frame if one arrived.
    fn step(&mut self, connected: Option<u32>) {
        match connected {
            Some(connected) => {
                *self = Self {
                    connected: connected != 0,
                    age: 0,
                }
            }
            None => self.age = self.age.saturating_add(1),
        }
    }

    fn is_lost(&self) -> bool {
        !self.connected || self.age > SILENT
    }
}

/// The alarms, and each system's contact with the API server.
#[derive(Debug, Default)]
pub struct HealthState {
    contacts: [Contact; 5],
    node_not_ready: AlarmCell,
    workload_degraded: AlarmCell,
    crash_looping: AlarmCell,
    api_disconnected: AlarmCell,
}

impl HealthState {
    /// Advances one cycle, and returns how many systems have lost contact.
    fn step(&mut self, connected: [Option<u32>; 5]) -> usize {
        for (contact, connected) in self.contacts.iter_mut().zip(connected) {
            contact.step(connected);
        }
        self.contacts.iter().filter(|c| c.is_lost()).count()
    }
}

#[system]
/// Checks each new frame's counts. A count with no new frame holds its alarm.
pub fn health(
    #[state] s: &mut HealthState,
    pods: &mut Input<Pods>,
    workloads: &mut Input<Workloads>,
    jobs: &mut Input<Jobs>,
    services: &mut Input<Services>,
    nodes: &mut Input<Nodes>,
    alarms: &mut Alarms,
) {
    let pods = pods.drain().flatten().last();
    let pods = pods.map(|f| (f.connected, f.crash_looping));
    let workloads = workloads.drain().flatten().last();
    let workloads = workloads.map(|f| (f.connected, f.degraded));
    let nodes = nodes.drain().flatten().last();
    let nodes = nodes.map(|f| (f.connected, f.not_ready));
    let jobs = jobs.drain().flatten().last().map(|f| f.connected);
    let services = services.drain().flatten().last().map(|f| f.connected);

    let connected = |frame: Option<(u32, u32)>| frame.map(|(connected, _)| connected);
    let lost = s.step([
        connected(pods),
        connected(workloads),
        connected(nodes),
        jobs,
        services,
    ]);
    alarms.check_with(&mut s.api_disconnected, &API_DISCONNECTED, lost > 0, |m| {
        write!(m, "{lost} systems have lost the API server")
    });

    let some = |frame: Option<(u32, u32)>| frame.map(|(_, n)| n > 0);
    let n = |frame: Option<(u32, u32)>| frame.map_or(0, |(_, n)| n);
    alarms.check_with(&mut s.node_not_ready, &NODE_NOT_READY, some(nodes), |m| {
        write!(m, "nodes not ready: {}", n(nodes))
    });
    alarms.check_with(
        &mut s.workload_degraded,
        &WORKLOAD_DEGRADED,
        some(workloads),
        |m| write!(m, "workloads short of replicas: {}", n(workloads)),
    );
    alarms.check_with(&mut s.crash_looping, &CRASH_LOOPING, some(pods), |m| {
        write!(m, "pods crash looping: {}", n(pods))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_contact() {
        let mut state = HealthState::default();
        assert_eq!(state.step([None; 5]), 5, "nothing heard yet");
        assert_eq!(state.step([Some(1); 5]), 0);
        assert_eq!(state.step([Some(0), None, None, None, None]), 1);
        assert_eq!(state.step([Some(1), None, None, None, None]), 0);
        for _ in 0..SILENT {
            state.step([Some(1), None, None, None, None]);
        }
        assert_eq!(state.step([Some(1), None, None, None, None]), 4);
    }
}
