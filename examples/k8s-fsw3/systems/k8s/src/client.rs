//! [`Client`], a system's connection to the Kubernetes API.
//!
//! kube-rs runs on tokio, and systems run on stellarator, so each client has
//! a tokio runtime of its own with one thread. Watches and polls run there
//! and leave their results where the system reads them without waiting.

use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use kube::runtime::reflector::{self, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Config, Resource, ResourceExt};
use metor_fsw_3::MakeError;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::runtime::Runtime;
use tokio::sync::{OnceCell, mpsc};

use crate::quantity;

/// Time between checks that the API server answers.
const PROBE_PERIOD: Duration = Duration::from_secs(5);

/// Time between reads of metrics-server, which refreshes about as often.
const METRICS_PERIOD: Duration = Duration::from_secs(15);

/// Time an ordinary request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Failures held for the system to log. More than this are dropped.
const REPORTS: usize = 32;

/// A connection to the API server and the tasks that use it.
///
/// Dropping it stops them.
#[derive(Debug)]
pub struct Client {
    runtime: Option<Runtime>,
    shared: Arc<Shared>,
    reports: mpsc::Receiver<String>,
    last_report: String,
}

struct Shared {
    kube: OnceCell<kube::Client>,
    connected: AtomicBool,
    reports: mpsc::Sender<String>,
}

impl Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("connected", &self.connected)
            .finish_non_exhaustive()
    }
}

impl Shared {
    /// The kube client, once its configuration loads.
    async fn kube(&self) -> kube::Client {
        loop {
            match self.kube.get_or_try_init(connect).await {
                Ok(kube) => return kube.clone(),
                Err(err) => self.report(format!("no cluster: {err}")),
            }
            tokio::time::sleep(PROBE_PERIOD).await;
        }
    }

    /// Passes a failure to the system, which has the log port.
    fn report(&self, message: String) {
        let _ = self.reports.try_send(message);
    }
}

async fn connect() -> Result<kube::Client, Box<dyn std::error::Error + Send + Sync>> {
    Ok(kube::Client::try_from(Config::infer().await?)?)
}

impl Client {
    /// Starts connecting with the pod's service account, or with the current
    /// kubeconfig context outside a cluster.
    pub fn start() -> Result<Self, MakeError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("k8s-api")
            .enable_all()
            .build()
            .map_err(|err| MakeError::Pack(format!("starting the k8s-api thread: {err}")))?;
        let (sender, reports) = mpsc::channel(REPORTS);
        let shared = Arc::new(Shared {
            kube: OnceCell::new(),
            connected: AtomicBool::new(false),
            reports: sender,
        });
        runtime.spawn(probe(shared.clone()));
        Ok(Self {
            runtime: Some(runtime),
            shared,
            reports,
            last_report: String::new(),
        })
    }

    /// Watches every object of kind `K`, in all namespaces.
    pub fn watch<K>(&self) -> Feed<K>
    where
        K: Resource<DynamicType = ()> + ResourceExt,
        K: Clone + Debug + DeserializeOwned + Send + Sync + 'static,
    {
        let (store, mut writer) = reflector::store::<K>();
        let synced = Arc::new(AtomicBool::new(false));
        let done = synced.clone();
        self.stream(move |event: &watcher::Event<K>| {
            writer.apply_watcher_event(event);
            if matches!(event, watcher::Event::InitDone) {
                done.store(true, Ordering::Release);
            }
        });
        Feed { store, synced }
    }

    /// Calls `on_event` on the client's thread with every change to a `K`.
    pub fn stream<K>(&self, mut on_event: impl FnMut(&watcher::Event<K>) + Send + 'static)
    where
        K: Resource<DynamicType = ()> + ResourceExt,
        K: Clone + Debug + DeserializeOwned + Send + Sync + 'static,
    {
        let shared = self.shared.clone();
        self.spawn(async move {
            let api = Api::<K>::all(shared.kube().await);
            let mut events = watcher(api, watcher::Config::default())
                .modify(|object| object.managed_fields_mut().clear())
                .default_backoff()
                .boxed();
            while let Some(event) = events.next().await {
                match event {
                    Ok(event) => on_event(&event),
                    Err(err) => shared.report(format!("watching {}: {err}", K::plural(&()))),
                }
            }
        });
    }

    /// Polls the usage metrics-server reports for every pod or node.
    pub fn poll_usage(&self, of: UsageOf) -> Usages {
        let usages = Usages::default();
        let latest = usages.clone();
        let shared = self.shared.clone();
        self.spawn(async move {
            let kube = shared.kube().await;
            loop {
                let read = usage(&kube, of).await;
                if let Err(err) = &read {
                    shared.report(format!("reading metrics: {err}"));
                }
                latest.set(read.ok());
                tokio::time::sleep(METRICS_PERIOD).await;
            }
        });
        usages
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        if let Some(runtime) = &self.runtime {
            runtime.spawn(task);
        }
    }

    /// Whether the API server answered the last check.
    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::Acquire)
    }

    /// Logs failures since the last call. A repeated failure logs once.
    pub fn log_reports(&mut self) {
        while let Ok(report) = self.reports.try_recv() {
            if report != self.last_report {
                tracing::warn!("{report}");
                self.last_report = report;
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Keeps `connected` current.
async fn probe(shared: Arc<Shared>) {
    let kube = shared.kube().await;
    loop {
        let answer = tokio::time::timeout(REQUEST_TIMEOUT, kube.apiserver_version()).await;
        let connected = matches!(answer, Ok(Ok(_)));
        shared.connected.store(connected, Ordering::Release);
        tokio::time::sleep(PROBE_PERIOD).await;
    }
}

/// The objects of one kind, kept current by a watch.
#[derive(Clone)]
pub struct Feed<K: Resource<DynamicType = ()> + Clone + 'static> {
    store: Store<K>,
    synced: Arc<AtomicBool>,
}

impl<K: Resource<DynamicType = ()> + Clone + 'static> Debug for Feed<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Feed")
            .field("kind", &K::kind(&()))
            .field("synced", &self.synced)
            .finish_non_exhaustive()
    }
}

impl<K: Resource<DynamicType = ()> + Clone + 'static> Feed<K> {
    /// Every object, or `None` until the first list is complete.
    pub fn objects(&self) -> Option<Vec<Arc<K>>> {
        self.synced
            .load(Ordering::Acquire)
            .then(|| self.store.state())
    }
}

/// CPU in cores and memory in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub cpu: f64,
    pub mem: f64,
}

impl Usage {
    pub const UNKNOWN: Usage = Usage {
        cpu: f64::NAN,
        mem: f64::NAN,
    };
}

/// What to read usage for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageOf {
    Pods,
    Nodes,
}

impl UsageOf {
    fn path(self) -> &'static str {
        match self {
            UsageOf::Pods => "/apis/metrics.k8s.io/v1beta1/pods",
            UsageOf::Nodes => "/apis/metrics.k8s.io/v1beta1/nodes",
        }
    }
}

/// Usage by namespace and name. The namespace of a node is empty.
type UsageMap = HashMap<(String, String), Usage>;

/// The usage last read, or none while metrics-server doesn't answer.
#[derive(Clone, Debug, Default)]
pub struct Usages(Arc<Mutex<Option<UsageMap>>>);

impl Usages {
    fn set(&self, map: Option<UsageMap>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = map;
    }

    /// Calls `f` with a lookup by object, and with whether usage is known at
    /// all.
    pub fn with<R>(&self, f: impl FnOnce(&dyn Fn(&dyn Named) -> Usage, bool) -> R) -> R {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let lookup = |object: &dyn Named| {
            map.as_ref()
                .and_then(|map| map.get(&object.id()))
                .copied()
                .unwrap_or(Usage::UNKNOWN)
        };
        f(&lookup, map.is_some())
    }
}

/// An object looked up by namespace and name.
pub trait Named {
    fn id(&self) -> (String, String);
}

impl<K: ResourceExt> Named for K {
    fn id(&self) -> (String, String) {
        (self.namespace().unwrap_or_default(), self.name_any())
    }
}

#[derive(Deserialize)]
struct MetricsList {
    items: Vec<Metrics>,
}

/// A `PodMetrics`, which has containers, or a `NodeMetrics`, which has usage.
#[derive(Deserialize)]
struct Metrics {
    metadata: Name,
    #[serde(default)]
    containers: Vec<ContainerMetrics>,
    usage: Option<quantity::Resources>,
}

#[derive(Deserialize)]
struct Name {
    name: String,
    #[serde(default)]
    namespace: String,
}

#[derive(Deserialize)]
struct ContainerMetrics {
    usage: quantity::Resources,
}

impl Metrics {
    fn total(&self) -> Usage {
        let sum = |resource| {
            self.containers
                .iter()
                .map(|c| &c.usage)
                .chain(&self.usage)
                .filter_map(|usage| quantity::get(Some(usage), resource))
                .sum()
        };
        Usage {
            cpu: sum("cpu"),
            mem: sum("memory"),
        }
    }
}

async fn usage(kube: &kube::Client, of: UsageOf) -> Result<UsageMap, String> {
    let request = http::Request::get(of.path())
        .body(Vec::new())
        .map_err(|err| err.to_string())?;
    let list = tokio::time::timeout(REQUEST_TIMEOUT, kube.request::<MetricsList>(request))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|err| err.to_string())?;
    Ok(by_name(list))
}

fn by_name(list: MetricsList) -> UsageMap {
    list.items
        .into_iter()
        .map(|item| {
            let usage = item.total();
            ((item.metadata.namespace, item.metadata.name), usage)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_metrics_sum_containers() {
        let list = serde_json::from_str(
            r#"{"items": [
                {"metadata": {"name": "p", "namespace": "a"}, "containers": [
                    {"name": "x", "usage": {"cpu": "250m", "memory": "1Ki"}},
                    {"name": "y", "usage": {"cpu": "1", "memory": "2Ki"}}]},
                {"metadata": {"name": "n"}, "usage": {"cpu": "2", "memory": "4Ki"}}]}"#,
        )
        .expect("a list");
        let map = by_name(list);
        let pod = map[&("a".to_string(), "p".to_string())];
        assert_eq!((pod.cpu, pod.mem), (1.25, 3072.0));
        let node = map[&(String::new(), "n".to_string())];
        assert_eq!((node.cpu, node.mem), (2.0, 4096.0));
    }

    #[test]
    fn test_missing_usage_is_unknown() {
        let node = k8s_openapi::api::core::v1::Node::default();
        let usages = Usages::default();
        usages.with(|of, known| assert!(of(&node).cpu.is_nan() && !known));
        usages.set(Some(UsageMap::new()));
        usages.with(|of, known| assert!(of(&node).mem.is_nan() && known));
    }
}
