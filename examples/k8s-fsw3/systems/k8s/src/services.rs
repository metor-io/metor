//! `services`: addresses, ports, and ready endpoints of every service.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use k8s_openapi::api::core::v1::{Service, ServicePort, ServiceSpec};
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointSlice};
use kube::ResourceExt;
use metor_fsw_3::{Fields, Frame, FrameMap, FrameStr, MakeError, Output, Stop, Timestamp, system};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::client::{Client, Feed};
use crate::sample::{KindParams, Pace, len, since, text};
use crate::table::{Entry, GONE, Row, Table, insert};

/// The label that ties an endpoint slice to its service.
const SERVICE_NAME: &str = "kubernetes.io/service-name";

/// One service.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct ServiceStats {
    /// `Ready`, `NoEndpoints`, or `NoSelector` for a service with nothing to
    /// select pods by and no endpoints of its own.
    pub status: FrameStr<16>,
    pub kind: FrameStr<16>,
    pub cluster_ip: FrameStr<48>,
    pub external_ip: FrameStr<64>,
    /// As kubectl shows them, such as `80:32759/TCP,443/TCP`.
    pub ports: FrameStr<64>,
    pub endpoints_ready: u32,
    pub endpoints: u32,
    #[fsw(unit = "s")]
    pub age_s: f64,
}

impl Entry for ServiceStats {
    fn gone(self) -> Self {
        Self {
            status: text(GONE),
            endpoints_ready: 0,
            endpoints: 0,
            ..self
        }
    }
}

/// The services of one namespace.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
#[repr(C)]
pub struct NsServices {
    pub services: FrameMap<String, ServiceStats>,
}

/// Every service, by namespace and name.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[frame(name = "services", max_len = 192 * 1024)]
#[repr(C)]
pub struct Services {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// 1 while the API server answers.
    pub connected: u32,
    pub total: u32,
    /// Services written after the cut to `max_items`.
    pub shown: u32,
    /// Services that select pods and have no ready endpoint.
    pub without_endpoints: u32,
    pub namespaces: FrameMap<String, NsServices>,
}

/// A service's endpoints, keyed by the pod or address behind each, with
/// whether it is ready. A dual-stack service lists a pod once per family.
type Endpoints<'a> = BTreeMap<&'a str, bool>;

/// The endpoints of each service, by namespace and name.
fn endpoints(slices: &[Arc<EndpointSlice>]) -> HashMap<(String, &str), Endpoints<'_>> {
    let mut services = HashMap::<_, Endpoints<'_>>::new();
    for slice in slices {
        let Some(service) = slice.labels().get(SERVICE_NAME) else {
            continue;
        };
        let id = (slice.namespace().unwrap_or_default(), service.as_str());
        let endpoints = services.entry(id).or_default();
        for endpoint in &slice.endpoints {
            let ready = endpoint.conditions.as_ref().and_then(|c| c.ready);
            *endpoints.entry(behind(endpoint)).or_default() |= ready.unwrap_or(true);
        }
    }
    services
}

fn behind(endpoint: &Endpoint) -> &str {
    let pod = endpoint.target_ref.as_ref().and_then(|t| t.uid.as_deref());
    pod.or(endpoint.addresses.first().map(String::as_str))
        .unwrap_or("")
}

fn port(port: &ServicePort) -> String {
    let protocol = port.protocol.as_deref().unwrap_or("TCP");
    match port.node_port {
        Some(node) if node != 0 => format!("{}:{node}/{protocol}", port.port),
        _ => format!("{}/{protocol}", port.port),
    }
}

/// The addresses outside the cluster that reach the service.
fn external(service: &Service, spec: &ServiceSpec) -> String {
    let balancer = service
        .status
        .as_ref()
        .and_then(|s| s.load_balancer.as_ref());
    let ingress = balancer
        .and_then(|b| b.ingress.as_deref())
        .unwrap_or_default();
    let assigned = ingress
        .iter()
        .filter_map(|i| i.ip.as_deref().or(i.hostname.as_deref()));
    let fixed = spec.external_ips.iter().flatten().map(String::as_str);
    let all: Vec<&str> = assigned
        .chain(fixed)
        .chain(spec.external_name.as_deref())
        .collect();
    all.join(",")
}

fn selects(spec: &ServiceSpec) -> bool {
    spec.selector.as_ref().is_some_and(|s| !s.is_empty())
}

fn status(spec: &ServiceSpec, ready: u32) -> &'static str {
    if ready > 0 {
        "Ready"
    } else if selects(spec) {
        "NoEndpoints"
    } else {
        "NoSelector"
    }
}

fn stats(service: &Service, endpoints: Option<&Endpoints<'_>>, now: Timestamp) -> ServiceStats {
    let spec = service.spec.clone().unwrap_or_default();
    let ready = len(endpoints.map_or(0, |e| e.values().filter(|&&r| r).count()));
    let ports: Vec<String> = spec.ports.iter().flatten().map(port).collect();
    ServiceStats {
        status: text(status(&spec, ready)),
        kind: text(spec.type_.as_deref().unwrap_or("ClusterIP")),
        cluster_ip: text(spec.cluster_ip.as_deref().unwrap_or("")),
        external_ip: text(&external(service, &spec)),
        ports: text(&ports.join(",")),
        endpoints_ready: ready,
        endpoints: len(endpoints.map_or(0, BTreeMap::len)),
        age_s: since(service.metadata.creation_timestamp.as_ref(), now),
    }
}

/// The services system's state.
#[derive(Debug)]
pub struct ServicesState {
    pace: Pace,
    client: Client,
    services: Feed<Service>,
    slices: Feed<EndpointSlice>,
    table: Table<ServiceStats>,
}

impl ServicesState {
    pub fn new(p: KindParams) -> Result<Self, MakeError> {
        let client = Client::start()?;
        Ok(Self {
            pace: Pace::new(p.rate_hz),
            services: client.watch(),
            slices: client.watch(),
            table: Table::new("services", p.max_items),
            client,
        })
    }

    /// Reads the services, and returns the frame's fixed part once there is
    /// one.
    fn sample(&mut self, now: Timestamp) -> Option<Services> {
        self.client.log_reports();
        let services = self.services.objects()?;
        let slices = self.slices.objects()?;
        let endpoints = endpoints(&slices);
        let mut without = 0;
        let mut rows = Vec::with_capacity(services.len());
        for service in &services {
            let name = service.name_any();
            let id = (service.namespace().unwrap_or_default(), name.as_str());
            let stats = stats(service, endpoints.get(&id), now);
            let selects = service.spec.as_ref().is_some_and(selects);
            without += u32::from(selects && stats.endpoints_ready == 0);
            rows.push(Row::new(&**service, stats));
        }
        let total = len(rows.len());
        self.table.update(rows);
        Some(Services {
            timestamp: now,
            connected: self.client.connected().into(),
            total,
            shown: len(self.table.shown()),
            without_endpoints: without,
            namespaces: FrameMap::EMPTY,
        })
    }

    fn write(&self, fixed: &Services, out: &mut Output<Services>) {
        let table = &self.table;
        let empty = NsServices {
            services: FrameMap::EMPTY,
        };
        // A failed write is counted and logged by the runtime.
        let _ = out.write_with(fixed, |w| {
            w.map(
                |f| &f.namespaces,
                table.namespaces().count(),
                |m| {
                    for namespace in table.namespaces() {
                        let rows = table.within(namespace);
                        let mut entry = m.insert(namespace, &empty)?;
                        entry.map(|n| &n.services, rows.len(), |m| insert(m, rows))?;
                    }
                    Ok(())
                },
            )
        });
    }
}

#[system]
/// Writes every service `rate_hz` times a second.
pub async fn services(
    #[state] state: &mut ServicesState,
    services: &mut Output<Services>,
    stop: Stop,
) {
    while state.pace.wait(&stop).await {
        if let Some(fixed) = state.sample(Timestamp::now()) {
            state.write(&fixed, services);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn slice(family: &str, second_ready: bool) -> Arc<EndpointSlice> {
        let slice = json!({
            "metadata": {"namespace": "a", "labels": {SERVICE_NAME: "s"}},
            "addressType": family, "endpoints": [
                {"addresses": ["1"], "targetRef": {"uid": "p1"}},
                {"addresses": ["2"], "targetRef": {"uid": "p2"},
                    "conditions": {"ready": second_ready}}]});
        Arc::new(serde_json::from_value(slice).expect("a slice"))
    }

    fn service() -> Service {
        serde_json::from_value(json!({
            "metadata": {"name": "s", "namespace": "a"},
            "spec": {"type": "LoadBalancer", "clusterIP": "10.0.0.1", "selector": {"app": "s"},
                "ports": [{"port": 80, "nodePort": 32759}, {"port": 53, "protocol": "UDP"}]},
            "status": {"loadBalancer": {"ingress": [{"ip": "10.0.1.55"}]}}}))
        .expect("a service")
    }

    #[test]
    fn test_dual_stack_pods_count_once() {
        let slices = [slice("IPv4", false), slice("IPv6", false)];
        let endpoints = endpoints(&slices);
        let stats = stats(
            &service(),
            endpoints.get(&("a".to_string(), "s")),
            Timestamp(0),
        );
        assert_eq!((stats.endpoints_ready, stats.endpoints), (1, 2));
        assert_eq!(stats.status.to_str(), Ok("Ready"));
        assert_eq!(stats.ports.to_str(), Ok("80:32759/TCP,53/UDP"));
        assert_eq!(stats.external_ip.to_str(), Ok("10.0.1.55"));
    }

    #[test]
    fn test_without_endpoints() {
        let down = stats(&service(), None, Timestamp(0));
        assert_eq!(down.status.to_str(), Ok("NoEndpoints"));
        let bare = stats(&Service::default(), None, Timestamp(0));
        assert_eq!(bare.status.to_str(), Ok("NoSelector"));
    }
}
