//! Resolves the references between targets in a deployment.
//!
//! A deployment's config can refer to a target's peers: a resource can dial
//! another target's link by name, and an output port can take its definition
//! from a peer's port. `metor build` replaces each of these references with
//! the concrete address or port definition it stands for. After that, each
//! target can be built from its own packs, without knowing about the others.

mod config;
mod error;
mod index;
mod slot;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use crate::coordinator::{OutputSource, SystemTable};
use crate::dl::SLOT_TYPE;
use crate::io::{Backing, RealKind};

pub use config::{
    CONFIG_VERSION, ConfigError, DeployBacking, DeploySource, DeploySystem, DeploymentConfig,
    PeerLink, PeerPort, ResolvedDeployment, TargetConfig,
};
pub use error::DeployError;
use index::{DefIndex, SystemIndex};
use slot::DeploySlot;

/// The host a peer is dialed on when the deployment gives it no host.
pub const LOOPBACK: &str = "127.0.0.1";

/// The first port a dialed listener on port 0 is given by default.
pub const FIRST_PORT: u16 = 2240;

/// A resource: the index of its target, and its id.
type ResourceKey = (usize, String);

/// What a deployment still has to resolve: the address each system listens
/// on, and the slots whose candidates point at packs, each decoded once.
pub struct Pending {
    listen: Listeners,
    slots: Vec<(SystemIndex, DeploySlot)>,
}

impl core::fmt::Debug for Pending {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pending")
            .field("listeners", &self.listen.0.len())
            .field("slots", &self.slots.len())
            .finish()
    }
}

/// Decodes every slot's params in `envelope` once, and returns them if a
/// peer reference or a slot candidate that points at a pack is left.
///
/// # Errors
/// Returns an error if a slot's params do not decode.
pub fn pending(envelope: &DeploymentConfig) -> Result<Option<Pending>, DeployError> {
    let mut pending = Pending {
        listen: Listeners(HashMap::new()),
        slots: Vec::new(),
    };
    let mut peer_output = false;
    for (index, system) in SystemIndex::iter(envelope) {
        if let Some(port) = listen_port(envelope, index, system) {
            pending.listen.0.insert(index, port);
        }
        if system.ty == SLOT_TYPE {
            let slot = DeploySlot::read(envelope, index, system)?;
            if slot.pending() {
                pending.slots.push((index, slot));
            }
        }
        peer_output |= system
            .outputs
            .iter()
            .any(|output| matches!(output.source, DeploySource::Peer(_)));
    }
    let peer_dial = envelope.targets.iter().any(|target| {
        target
            .coordinator
            .resources
            .values()
            .any(|r| matches!(r, DeployBacking::Peer(_)))
    });
    let left = peer_output || peer_dial || !pending.slots.is_empty();
    Ok(left.then_some(pending))
}

/// Parses the port from `host:port`, rejecting bare IPv6 literals like `::1`.
fn parse_port(addr: &str) -> Option<u16> {
    let (host, port) = addr.rsplit_once(':')?;
    if host.contains(':') && !host.starts_with('[') {
        return None;
    }
    port.parse().ok()
}

/// The port `system` listens on: its `listen` param, or the `tcp_listen`
/// resource it is granted.
fn listen_port(
    envelope: &DeploymentConfig,
    index: SystemIndex,
    system: &DeploySystem,
) -> Option<u16> {
    if let Some(addr) = system.params.get("listen").and_then(Value::as_str) {
        return parse_port(addr);
    }
    let resources = &envelope.targets[index.target].coordinator.resources;
    system
        .grants
        .values()
        .find_map(|id| match resources.get(id)? {
            DeployBacking::Runtime(Backing::Real(RealKind::TcpListen { addr, .. })) => {
                Some(addr.port())
            }
            _ => None,
        })
}

impl Pending {
    /// Resolves every slot, copying candidate libraries into `store`, then
    /// every peer reference.
    ///
    /// `tables` holds one system table per target. Peer dials become
    /// addresses, and peer outputs become port definitions. A dialed
    /// listener on port 0 gets a port counting up from `first_port`.
    pub fn resolve(
        self,
        envelope: &mut DeploymentConfig,
        tables: &[SystemTable],
        store: &Path,
        first_port: u16,
    ) -> Result<(), DeployError> {
        slot::resolve_slots(envelope, tables, store, self.slots)?;
        let mut listen = self.listen;
        assign_ports(envelope, &mut listen, first_port)?;
        resolve_peers(envelope, tables, &listen)
    }
}

/// Gives each listener that a peer dials and that listens on port 0 the
/// first port, from `first`, that no other listener on its host uses. The
/// port is written into the listener's address, so its dialers resolve to
/// it.
fn assign_ports(
    envelope: &mut DeploymentConfig,
    listen: &mut Listeners,
    first: u16,
) -> Result<(), DeployError> {
    let mut taken: HashSet<(String, u16)> = listen
        .0
        .keys()
        .filter_map(|&index| Some((host_of(envelope, index), listen.fixed_port(index)?)))
        .collect();
    for index in dialed(envelope) {
        if listen.port(index) != Some(0) {
            continue;
        }
        let host = host_of(envelope, index);
        let port = (first.max(1)..=u16::MAX)
            .find(|&port| !taken.contains(&(host.clone(), port)))
            .ok_or_else(|| DeployError::NoFreePort { host: host.clone() })?;
        taken.insert((host, port));
        listen.set_port(envelope, index, port);
    }
    Ok(())
}

/// Every system some peer dial names, in target and step order.
fn dialed(envelope: &DeploymentConfig) -> BTreeSet<SystemIndex> {
    let peers = envelope.targets.iter().flat_map(|target| {
        target
            .coordinator
            .resources
            .values()
            .filter_map(|r| match r {
                DeployBacking::Peer(peer) => Some(peer),
                _ => None,
            })
    });
    peers
        .filter_map(|peer| SystemIndex::find(envelope, &peer.target, &peer.link))
        .collect()
}

/// The host the system at `index` is dialed on.
fn host_of(envelope: &DeploymentConfig, index: SystemIndex) -> String {
    host(envelope, envelope.targets[index.target].namespace()).to_string()
}

/// Resolves every peer reference in `envelope`.
fn resolve_peers(
    envelope: &mut DeploymentConfig,
    tables: &[SystemTable],
    listen: &Listeners,
) -> Result<(), DeployError> {
    let plan = plan(envelope, tables, listen)?;
    check_ports(envelope, listen)?;
    for ((target, id), addr) in plan.dials {
        let dial = Backing::Real(RealKind::TcpDial { addr });
        let resources = &mut envelope.targets[target].coordinator.resources;
        resources.insert(id, DeployBacking::Runtime(dial));
    }
    for ((index, output), def) in plan.outputs {
        let source = DeploySource::Runtime(OutputSource::Def(def));
        index.get_mut(envelope).outputs[output].source = source;
    }
    Ok(())
}

/// The port each listening system binds, decoded once.
struct Listeners(HashMap<SystemIndex, u16>);

impl Listeners {
    /// The port the system at `index` listens on, if it listens.
    fn port(&self, index: SystemIndex) -> Option<u16> {
        self.0.get(&index).copied()
    }

    /// The port the system at `index` listens on, unless it is zero or the
    /// system does not listen.
    fn fixed_port(&self, index: SystemIndex) -> Option<u16> {
        self.port(index).filter(|&port| port != 0)
    }

    /// Makes the system at `index` listen on `port`, here and in its
    /// `listen` param or `tcp_listen` resource.
    fn set_port(&mut self, envelope: &mut DeploymentConfig, index: SystemIndex, port: u16) {
        let Some(entry) = self.0.get_mut(&index) else {
            return;
        };
        *entry = port;
        let system = index.get_mut(envelope);
        if let Some(listen) = system.params.get_mut("listen")
            && let Some((host, _)) = listen.as_str().and_then(|s| s.rsplit_once(':'))
        {
            *listen = Value::String(format!("{host}:{port}"));
            return;
        }
        let grants: Vec<String> = system.grants.values().cloned().collect();
        let resources = &mut envelope.targets[index.target].coordinator.resources;
        for id in grants {
            if let Some(DeployBacking::Runtime(Backing::Real(RealKind::TcpListen {
                addr, ..
            }))) = resources.get_mut(&id)
            {
                addr.set_port(port);
                break;
            }
        }
    }
}

struct Plan {
    dials: BTreeMap<ResourceKey, String>,
    outputs: Vec<((SystemIndex, usize), crate::PortDef)>,
}

fn plan(
    envelope: &DeploymentConfig,
    tables: &[SystemTable],
    listen: &Listeners,
) -> Result<Plan, DeployError> {
    let mut defs = DefIndex::new(envelope, tables);
    let mut plan = Plan {
        dials: BTreeMap::new(),
        outputs: Vec::new(),
    };
    for (index, system) in SystemIndex::iter(envelope) {
        plan.add(envelope, &mut defs, listen, index)
            .map_err(|e| e.at(system.location.as_ref()))?;
    }
    Ok(plan)
}

impl Plan {
    /// Plans the peer outputs of the system at `index`, and the peer dials
    /// it is granted.
    fn add(
        &mut self,
        envelope: &DeploymentConfig,
        defs: &mut DefIndex<'_>,
        listen: &Listeners,
        index: SystemIndex,
    ) -> Result<(), DeployError> {
        let system = index.get(envelope);
        for (output_index, output) in system.outputs.iter().enumerate() {
            if let DeploySource::Peer(peer) = &output.source {
                let def = defs.peer_port(index, &output.port, peer)?;
                self.outputs.push(((index, output_index), def));
            }
        }
        let resources = &envelope.targets[index.target].coordinator.resources;
        for id in system.grants.values() {
            if let Some(DeployBacking::Peer(peer)) = resources.get(id) {
                let addr = dial_addr(envelope, defs, listen, index, peer)?;
                self.dials.insert((index.target, id.clone()), addr);
            }
        }
        Ok(())
    }
}

/// The address the system at `from` dials to reach `peer`.
fn dial_addr(
    envelope: &DeploymentConfig,
    defs: &DefIndex<'_>,
    listen: &Listeners,
    from: SystemIndex,
    peer: &PeerLink,
) -> Result<String, DeployError> {
    let from = defs.name(from);
    let peer_index = defs.locate(&from, &peer.target, &peer.link)?;
    let port = listen
        .fixed_port(peer_index)
        .ok_or_else(|| DeployError::NotAListener {
            from: from.clone(),
            target: peer.target.clone(),
            link: peer.link.clone(),
        })?;
    Ok(address(host(envelope, &peer.target), port))
}

/// Checks that no two listeners on the same host bind the same port.
fn check_ports(envelope: &DeploymentConfig, listen: &Listeners) -> Result<(), DeployError> {
    let mut bound: HashMap<(String, u16), String> = HashMap::new();
    for (index, system) in SystemIndex::iter(envelope) {
        let Some(port) = listen.fixed_port(index) else {
            continue;
        };
        let host = host_of(envelope, index);
        let name = index.name(envelope);
        if let Some(first) = bound.insert((host.clone(), port), name.clone()) {
            let taken = DeployError::PortTaken {
                host,
                port,
                first,
                second: name,
            };
            return Err(taken.at(system.location.as_ref()));
        }
    }
    Ok(())
}

pub(crate) fn host<'a, S, R>(envelope: &'a DeploymentConfig<S, R>, target: &str) -> &'a str {
    envelope.hosts.get(target).map_or(LOOPBACK, String::as_str)
}

/// Formats `host:port`, wrapping an IPv6 host in brackets.
pub(crate) fn address(host: &str, port: u16) -> String {
    if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests;
