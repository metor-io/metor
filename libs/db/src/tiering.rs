//! Background offload and eviction of cold sealed spans.
//!
//! Periodically walks every component's manifest and enforces an optional age
//! limit (`max_age`) and resident byte budget (`max_db_bytes`). Spans are
//! purged only after a configured [`NodeStore`] holds a durable, verified copy
//! (or when the span is already acknowledged).

use std::{collections::HashMap, pin::Pin, sync::Arc, task::Poll, time::Duration};

use metor_proto::types::{ComponentId, Timestamp};
use tracing::{debug, warn};

use crate::{
    Component, DB, Error, lod,
    manifest::{SpanSource, SpanState},
    remote::offload_span,
    store::NodeStore,
};

/// Most spans the budget pass offloads at once. An upload is mostly waiting
/// on the store, so one at a time falls behind a session whose series seal
/// hundreds of small nodes a second.
const MAX_EVICTIONS: usize = 32;
/// No further span joins the ones being offloaded past this many bytes, so
/// a store that buffers whole nodes doesn't hold many large ones.
const MAX_EVICTING_BYTES: u64 = 64 * 1024 * 1024;

/// Configuration for the background tiering loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TieringConfig {
    /// Maximum resident sealed bytes across the database before evicting the
    /// oldest eligible spans.
    pub max_db_bytes: Option<u64>,
    /// Maximum age of a span's newest sample before it becomes eligible for
    /// eviction.
    pub max_age: Option<Duration>,
    /// Minimum age a span must reach before any policy may evict it.
    pub min_resident: Duration,
    /// Delay between tiering passes.
    pub check_interval: Duration,
    /// Spare spans read within this long, and over budget evict the least
    /// recently read first rather than the oldest. For a DB held in memory
    /// (the browser), where what's on screen must stay resident and
    /// anything else can be read back from the store. The live heads and
    /// other unsealed nodes, which can't be evicted, count toward the budget
    /// too, since there they take the same memory.
    pub idle_grace: Option<Duration>,
}

impl Default for TieringConfig {
    fn default() -> Self {
        Self {
            max_db_bytes: None,
            max_age: None,
            min_resident: Duration::from_secs(600),
            check_interval: Duration::from_secs(30),
            idle_grace: None,
        }
    }
}

/// Spawn the tiering task on the current runtime. `store` is both the
/// offload target and what `acked` flags refer to; without one, only
/// already-acked spans (e.g. hydrated cache copies) are evictable.
pub fn spawn(db: Arc<DB>, store: Option<Arc<dyn NodeStore>>, config: TieringConfig) {
    stellarator::spawn(run(db, store, config));
}

pub async fn run(db: Arc<DB>, store: Option<Arc<dyn NodeStore>>, config: TieringConfig) {
    let mut scratch = TieringScratch::default();
    loop {
        if let Err(err) = tier_once(
            &db,
            store.as_deref(),
            &config,
            Timestamp::now(),
            &mut scratch,
        )
        .await
        {
            warn!(?err, "tiering pass failed");
        }
        stellarator::sleep(config.check_interval).await;
    }
}

/// Per-pass scratch owned by the [`run`] task so a cycle reuses these
/// buffers instead of allocating. Cloning a [`Component`] into `components`
/// (and into each [`Victim`]) only bumps `Arc` counts, so the whole passive
/// pass is allocation-free once capacity is warm.
#[derive(Default)]
pub struct TieringScratch {
    components: Vec<(ComponentId, Component)>,
    frontiers: HashMap<ComponentId, i64>,
    victims: Vec<Victim>,
    /// One component's nodes by first timestamp, with their last read.
    reads: Vec<(i64, u64)>,
}

/// One evictable sealed span, with everything needed to offload it. Owns its
/// [`Component`] (an `Arc` bundle) so it can live in the reused `victims`
/// buffer without borrowing the `components` list.
struct Victim {
    component_id: ComponentId,
    component: Component,
    start_ts: Timestamp,
    end_ts: Timestamp,
    bytes: u64,
    acked: bool,
    /// Hydrated from a store, or mirrored from a peer that is its
    /// authority: usually purged without an upload (see [`evict`]).
    cache_copy: bool,
    /// Set once the age pass purges this span, so the budget pass skips it
    /// without a second survivor buffer.
    evicted: bool,
    /// The node's last read, when [`TieringConfig::idle_grace`] orders by it.
    last_read: u64,
}

impl Victim {
    /// Budget-pass priority: free cache evictions, then spans a store
    /// already acked, then spans that still need an upload.
    fn class(&self) -> u8 {
        if self.cache_copy {
            0
        } else if self.acked {
            1
        } else {
            2
        }
    }
}

/// Run both policies once against the DB's current state.
pub async fn tier_once(
    db: &Arc<DB>,
    store: Option<&dyn NodeStore>,
    config: &TieringConfig,
    now: Timestamp,
    scratch: &mut TieringScratch,
) -> Result<(), Error> {
    if !crate::evict::SUPPORTED {
        return Ok(());
    }
    if config.max_age.is_none() && config.max_db_bytes.is_none() {
        return Ok(());
    }
    // Snapshot the live component set into the reused buffer. The name is no
    // longer captured here — only the rare offload path needs it, so it is
    // looked up in `evict` instead of allocated for every component.
    scratch.components.clear();
    db.with_state(|state| {
        scratch.components.extend(
            state
                .components
                .iter()
                .map(|(id, component)| (*id, component.clone())),
        );
    });
    let min_resident_us = i64::try_from(config.min_resident.as_micros()).unwrap_or(i64::MAX);
    let min_resident_cutoff = Timestamp(now.0.saturating_sub(min_resident_us));
    lod::summarized_frontiers(db, &mut scratch.frontiers);
    scratch.victims.clear();
    let idle_cutoff = config
        .idle_grace
        .map(|grace| crate::evict::idle_cutoff(web_time::Instant::now(), grace));
    let mut resident_bytes = collect_victims(
        &scratch.components,
        min_resident_cutoff,
        idle_cutoff,
        &scratch.frontiers,
        &mut scratch.victims,
        &mut scratch.reads,
    );
    if config.idle_grace.is_some() {
        resident_bytes += unsealed_bytes(&scratch.components);
    }

    if tracing::enabled!(tracing::Level::DEBUG) {
        let (mut nodes, mut node_bytes) = (0usize, 0u64);
        for (_, component) in &scratch.components {
            for node in component.time_series.list().iter() {
                nodes += 1;
                node_bytes += (node.index.storage().len() + node.data.storage().len()) as u64;
            }
        }
        let msg_logs = db.with_state(|s| s.msg_logs.len());
        debug!(
            resident_bytes,
            victims = scratch.victims.len(),
            components = scratch.components.len(),
            nodes,
            node_bytes,
            msg_logs,
            "tiering pass"
        );
    }
    if let Some(max_age) = config.max_age {
        let max_age_us = i64::try_from(max_age.as_micros()).unwrap_or(i64::MAX);
        let cutoff = Timestamp(now.0.saturating_sub(max_age_us));
        scratch.victims.sort_unstable_by_key(|v| v.end_ts.0);
        for victim in scratch.victims.iter_mut() {
            if victim.end_ts.0 < cutoff.0 && try_evict(db, victim, store).await {
                resident_bytes = resident_bytes.saturating_sub(victim.bytes);
                victim.evicted = true;
            }
        }
    }

    if let Some(budget) = config.max_db_bytes {
        if idle_cutoff.is_some() {
            scratch
                .victims
                .sort_unstable_by_key(|v| (v.class(), v.last_read, v.end_ts.0));
        } else {
            scratch
                .victims
                .sort_unstable_by_key(|v| (v.class(), v.end_ts.0));
        }
        let mut victims = scratch.victims.iter().filter(|v| !v.evicted);
        let mut evicting = Vec::new();
        let mut evicting_bytes = 0u64;
        loop {
            // Start only what the budget needs if everything already under
            // way succeeds; a failure makes room for the next victim.
            while evicting.len() < MAX_EVICTIONS
                && (evicting.is_empty() || evicting_bytes < MAX_EVICTING_BYTES)
                && resident_bytes.saturating_sub(evicting_bytes) > budget
                && let Some(victim) = victims.next()
            {
                evicting_bytes += victim.bytes;
                evicting.push(Box::pin(async move {
                    (victim.bytes, try_evict(db, victim, store).await)
                }));
            }
            if evicting.is_empty() {
                break;
            }
            let (bytes, purged) = next_done(&mut evicting).await;
            evicting_bytes -= bytes;
            if purged {
                resident_bytes = resident_bytes.saturating_sub(bytes);
            }
        }
        if resident_bytes > budget {
            debug!(
                resident_bytes,
                budget, "over byte budget with no evictable spans left"
            );
        }
    }
    Ok(())
}

/// Wait for one of `futures` to finish and remove it. `futures` must not be
/// empty.
async fn next_done<F: Future>(futures: &mut Vec<Pin<Box<F>>>) -> F::Output {
    std::future::poll_fn(|cx| {
        for i in 0..futures.len() {
            if let Poll::Ready(output) = futures[i].as_mut().poll(cx) {
                drop(futures.swap_remove(i));
                return Poll::Ready(output);
            }
        }
        Poll::Pending
    })
    .await
}

/// Memory held by nodes no manifest lists as sealed: live heads, and nodes
/// waiting to be sealed.
fn unsealed_bytes(components: &[(ComponentId, Component)]) -> u64 {
    components
        .iter()
        .map(|(_, component)| {
            let manifest = component.time_series.manifest();
            component
                .time_series
                .list()
                .iter()
                .take_while(|node| {
                    node.timestamps()
                        .first()
                        .is_none_or(|first| manifest.span(*first).is_none())
                })
                .map(|node| (node.index.storage().len() + node.data.storage().len()) as u64)
                .sum::<u64>()
        })
        .sum()
}

/// Every resident sealed span older than `min_resident_cutoff`, plus the
/// total resident sealed bytes (including spans too fresh to evict). The
/// live head is unsealed and never appears in manifests, so it is
/// implicitly protected.
///
/// With an `idle_cutoff` (an access stamp), spans read since then are
/// spared too, and each victim carries its node's last read.
fn collect_victims(
    components: &[(ComponentId, Component)],
    min_resident_cutoff: Timestamp,
    idle_cutoff: Option<u64>,
    frontiers: &HashMap<ComponentId, i64>,
    victims: &mut Vec<Victim>,
    reads: &mut Vec<(i64, u64)>,
) -> u64 {
    let mut resident_bytes = 0u64;
    for (component_id, component) in components {
        let manifest = component.time_series.manifest();
        let frontier = frontiers.get(component_id).copied();
        if idle_cutoff.is_some() {
            reads.clear();
            reads.extend(component.time_series.list().iter().filter_map(|node| {
                let first = node.timestamps().first()?;
                (!node.fragment).then(|| (first.0, node.last_access.last()))
            }));
            reads.sort_unstable();
        }
        for span in manifest
            .spans
            .iter()
            .filter(|s| s.state == SpanState::Resident)
        {
            resident_bytes += span.bytes();
            if span.seal.end_ts.0 >= min_resident_cutoff.0 {
                continue;
            }
            // LoD hasn't folded this span into every level yet; folding
            // reads the raw bytes, so purging now would lose buckets that
            // can never be recomputed. `frontier` is exclusive while
            // `cover_end` is inclusive, so `f <= cover_end` means the final
            // sample has not yet been folded.
            if frontier.is_some_and(|f| f <= span.cover_end.0) {
                continue;
            }
            let mut last_read = 0;
            if let Some(cutoff) = idle_cutoff {
                last_read = reads
                    .binary_search_by_key(&span.seal.start_ts.0, |&(start, _)| start)
                    .map_or(0, |i| reads[i].1);
                if last_read >= cutoff {
                    continue;
                }
            }
            victims.push(Victim {
                component_id: *component_id,
                component: component.clone(),
                start_ts: span.seal.start_ts,
                end_ts: span.seal.end_ts,
                bytes: span.bytes(),
                acked: span.acked,
                cache_copy: matches!(span.source, SpanSource::RemoteFetch | SpanSource::Mirrored),
                evicted: false,
                last_read,
            });
        }
    }
    resident_bytes
}

/// [`evict`], but a failure only costs this victim: a down store must not
/// block the rest of the pass, including free evictions that need no
/// store contact at all.
async fn try_evict(db: &Arc<DB>, victim: &Victim, store: Option<&dyn NodeStore>) -> bool {
    match evict(db, victim, store).await {
        Ok(purged) => purged,
        Err(err) => {
            warn!(
                ?err,
                component_id = victim.component_id.0,
                start_ts = victim.start_ts.0,
                "failed to evict span"
            );
            false
        }
    }
}

/// Offload (when needed and possible) then purge. `Ok(false)` means the
/// span stayed resident — typically the sole copy with no store to send
/// it to, which is never an excuse to drop data. The component name (needed
/// only for the offload object key) is looked up here rather than carried on
/// every [`Victim`], keeping the passive collection pass allocation-free.
async fn evict(
    db: &Arc<DB>,
    victim: &Victim,
    store: Option<&dyn NodeStore>,
) -> Result<bool, Error> {
    let series = &victim.component.time_series;
    // A cache copy needs no upload when something else can give it back,
    // which only `purge_span` can tell: a hydrated span whose peer stopped
    // listing it, or a mirrored one no peer seal covers, is the only copy.
    if victim.cache_copy && !victim.acked && series.purge_span(victim.start_ts)? {
        return Ok(true);
    }
    if !victim.acked {
        let Some(store) = store else {
            warn!(
                component_id = victim.component_id.0,
                start_ts = victim.start_ts.0,
                "span is past its retention policy but holds the only copy; not purging"
            );
            return Ok(false);
        };
        let name = db
            .with_state(|s| {
                s.get_component_metadata(victim.component_id)
                    .map(|m| m.name.clone())
            })
            .unwrap_or_else(|| victim.component_id.to_string());
        let schema = victim.component.schema.to_schema();
        offload_span(
            series,
            store,
            victim.component_id,
            &name,
            &schema,
            victim.start_ts,
        )
        .await?;
    }
    series.purge_span(victim.start_ts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ComponentMetadata, ComponentSchema, MetadataExt,
        seal::SealRecord,
        store::{BoxFuture, LocalDirStore, NodeKey, NodeStaging, SealedNode, StoreError},
        time_series::TimeSeriesNode,
    };
    use metor_proto::types::PrimType;
    use metor_proto_wkt::DbConfig;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    const COMPONENT: ComponentId = ComponentId(9001);

    /// Lay a component with sealed history directly on disk, then open it
    /// as a real DB so tiering sees the same state a long session leaves.
    fn build_db(dir: &Path, starts: &[i64]) -> Arc<DB> {
        let comp_dir = dir.join(COMPONENT.to_string());
        for start in starts {
            let (_node, mut writer) =
                TimeSeriesNode::create(comp_dir.join(start.to_string()), Timestamp(*start), 8)
                    .unwrap();
            for i in 0..4 {
                writer
                    .push(Timestamp(start + i), &((start + i) as u64).to_le_bytes())
                    .unwrap();
            }
        }
        ComponentSchema::new(PrimType::U64, &[1][..])
            .write(comp_dir.join("schema"))
            .unwrap();
        ComponentMetadata {
            component_id: COMPONENT,
            name: "tiering.test".into(),
            metadata: Default::default(),
        }
        .write(comp_dir.join("metadata"))
        .unwrap();
        DbConfig {
            recording: true,
            default_stream_time_step: Duration::from_millis(8),
            metadata: Default::default(),
        }
        .write(dir.join("db_state"))
        .unwrap();
        let db = Arc::new(DB::open(dir.to_path_buf()).unwrap());
        let component = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap();
        component.time_series.seal_rolled_nodes().unwrap();
        db
    }

    fn resident_starts(db: &Arc<DB>) -> Vec<i64> {
        let component = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap();
        component
            .time_series
            .manifest()
            .spans
            .iter()
            .filter(|s| s.state == SpanState::Resident)
            .map(|s| s.seal.start_ts.0)
            .collect()
    }

    #[stellarator::test]
    async fn age_policy_offloads_then_purges() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[100, 200, 300]);
        let store = LocalDirStore::new(dir.path().join("store"));
        let config = TieringConfig {
            max_age: Some(Duration::from_micros(750)),
            min_resident: Duration::ZERO,
            ..Default::default()
        };
        // now=1000: the sealed spans end at 103 and 203, both past
        // max_age. 300 is the unsealed live head — never a candidate.
        tier_once(
            &db,
            Some(&store),
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        assert_eq!(resident_starts(&db), Vec::<i64>::new());
        let component = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap();
        assert_eq!(component.time_series.latest().unwrap().timestamp().0, 303);
        // The purged spans are remote-only, not forgotten.
        let component = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap();
        let manifest = component.time_series.manifest();
        assert_eq!(
            manifest.span(Timestamp(100)).unwrap().state,
            SpanState::RemoteOnly
        );
        assert!(manifest.span(Timestamp(100)).unwrap().acked);
    }

    #[stellarator::test]
    async fn budget_policy_evicts_oldest_until_under() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[100, 200, 300]);
        let store = LocalDirStore::new(dir.path().join("store"));
        let span_bytes = {
            let component = db
                .with_state(|s| s.components.get(&COMPONENT).cloned())
                .unwrap();
            component.time_series.manifest().spans[0].bytes()
        };
        let config = TieringConfig {
            // Room for one sealed span: the two oldest must go.
            max_db_bytes: Some(span_bytes + span_bytes / 2),
            min_resident: Duration::ZERO,
            ..Default::default()
        };
        tier_once(
            &db,
            Some(&store),
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        assert_eq!(resident_starts(&db), vec![200]);
    }

    /// A store whose uploads take a few polls, and fail for one span.
    #[derive(Default)]
    struct SlowStore {
        fails: i64,
        puts: AtomicUsize,
        under_way: AtomicUsize,
        most: AtomicUsize,
    }

    impl NodeStore for SlowStore {
        fn put<'a>(
            &'a self,
            key: NodeKey<'a>,
            _: SealedNode<'a>,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            Box::pin(async move {
                self.puts.fetch_add(1, Relaxed);
                self.most
                    .fetch_max(self.under_way.fetch_add(1, Relaxed) + 1, Relaxed);
                for _ in 0..3 {
                    futures_lite::future::yield_now().await;
                }
                self.under_way.fetch_sub(1, Relaxed);
                if key.start_ts.0 == self.fails {
                    return Err(StoreError::Other("down".into()));
                }
                Ok(())
            })
        }

        fn get<'a>(
            &'a self,
            _: NodeKey<'a>,
            _: &'a mut NodeStaging,
        ) -> BoxFuture<'a, Result<SealRecord, StoreError>> {
            Box::pin(async { Err(StoreError::NotFound) })
        }

        fn list<'a>(
            &'a self,
            _: ComponentId,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Vec<SealRecord>, StoreError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn contains<'a>(&'a self, _: NodeKey<'a>) -> BoxFuture<'a, Result<bool, StoreError>> {
            Box::pin(async { Ok(false) })
        }
    }

    /// Uploads overlap, no more start than the budget needs, and a failed
    /// one is made up for by the next victim.
    #[stellarator::test]
    async fn budget_policy_offloads_concurrently() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(dir.path(), &[100, 200, 300, 400, 500, 600]);
        let series = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap()
            .time_series;
        let sealed = resident_starts(&db).len() as u64;
        let span_bytes = series.manifest().spans[0].bytes();
        let store = SlowStore {
            fails: 200,
            ..Default::default()
        };
        let config = TieringConfig {
            max_db_bytes: Some(span_bytes * (sealed - 3)),
            min_resident: Duration::ZERO,
            ..Default::default()
        };
        tier_once(
            &db,
            Some(&store),
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        assert_eq!(resident_starts(&db).len() as u64, sealed - 3);
        assert!(
            series
                .manifest()
                .span(Timestamp(200))
                .is_some_and(|s| s.state == SpanState::Resident)
        );
        assert_eq!(store.puts.load(Relaxed), 4);
        assert_eq!(store.most.load(Relaxed), 3);
    }

    /// With an idle grace the budget spares what was just read and takes
    /// the least recently read instead of the oldest.
    #[stellarator::test]
    async fn idle_grace_evicts_unread_before_old() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[100, 200, 300, 400]);
        let store = LocalDirStore::new(dir.path().join("store"));
        let series = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap()
            .time_series;
        let span_bytes = series.manifest().spans[0].bytes();
        // Read the oldest span after every node's creation stamp.
        series.touch(
            Timestamp(100)..Timestamp(104),
            web_time::Instant::now() + Duration::from_secs(3600),
        );
        let config = TieringConfig {
            max_db_bytes: Some(span_bytes + span_bytes / 2),
            min_resident: Duration::ZERO,
            idle_grace: Some(Duration::ZERO),
            ..Default::default()
        };
        tier_once(
            &db,
            Some(&store),
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        assert_eq!(resident_starts(&db), vec![100]);
    }

    /// A hydrated span the peer stopped listing is the only copy left, so
    /// it is offloaded like local data before it is purged.
    #[stellarator::test]
    async fn a_delisted_fetched_span_is_offloaded() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[300]);
        let series = db
            .with_state(|s| s.components.get(&COMPONENT).cloned())
            .unwrap()
            .time_series;
        let samples: Vec<_> = (100..104i64)
            .map(|t| (Timestamp(t), (t as u64).to_le_bytes()))
            .collect();
        series
            .install_samples(
                8,
                samples.iter().map(|(t, b)| (*t, &b[..])),
                SpanSource::RemoteFetch,
            )
            .unwrap();
        series.sync_remote(vec![], None).unwrap();
        assert!(!series.manifest().span(Timestamp(100)).unwrap().acked);
        let store = LocalDirStore::new(dir.path().join("store"));
        let config = TieringConfig {
            max_age: Some(Duration::from_micros(750)),
            min_resident: Duration::ZERO,
            ..Default::default()
        };
        tier_once(
            &db,
            Some(&store),
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        let span = *series.manifest().span(Timestamp(100)).unwrap();
        assert_eq!(span.state, SpanState::RemoteOnly);
        assert!(span.acked, "offloaded to the store first");
    }

    #[stellarator::test]
    async fn sole_copies_survive_without_a_store() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[100, 200]);
        let config = TieringConfig {
            max_age: Some(Duration::from_micros(1)),
            max_db_bytes: Some(0),
            min_resident: Duration::ZERO,
            ..Default::default()
        };
        tier_once(
            &db,
            None,
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        // The policies wanted everything gone, but the sealed span has no
        // store copy and there is no store to make one.
        assert_eq!(resident_starts(&db), vec![100]);
    }

    #[stellarator::test]
    async fn min_resident_protects_fresh_spans() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[100, 200]);
        let store = LocalDirStore::new(dir.path().join("store"));
        let config = TieringConfig {
            max_db_bytes: Some(0),
            min_resident: Duration::from_micros(2000),
            ..Default::default()
        };
        // Everything is newer than now - min_resident; nothing may move.
        tier_once(
            &db,
            Some(&store),
            &config,
            Timestamp(1000),
            &mut TieringScratch::default(),
        )
        .await
        .unwrap();
        assert_eq!(resident_starts(&db), vec![100]);
    }

    /// The passive tiering cycle must not allocate once warm: with the DB
    /// state unchanged between cycles (nothing evictable), reusing one
    /// `TieringScratch` must not grow any buffer's capacity on the second
    /// cycle.
    #[stellarator::test]
    async fn warm_cycle_reuses_scratch_without_growth() {
        let dir = tempfile::tempdir().unwrap();
        let db = build_db(&dir.path().join("db"), &[100, 200]);
        let store = LocalDirStore::new(dir.path().join("store"));
        // min_resident protects every span, so no state changes between
        // cycles and the two passes do identical work.
        let config = TieringConfig {
            max_db_bytes: Some(0),
            min_resident: Duration::from_micros(2000),
            ..Default::default()
        };
        let mut scratch = TieringScratch::default();

        tier_once(&db, Some(&store), &config, Timestamp(1000), &mut scratch)
            .await
            .unwrap();
        assert!(!scratch.components.is_empty(), "cycle saw no components");
        let caps = (
            scratch.components.capacity(),
            scratch.frontiers.capacity(),
            scratch.victims.capacity(),
        );

        tier_once(&db, Some(&store), &config, Timestamp(1000), &mut scratch)
            .await
            .unwrap();
        assert_eq!(
            caps,
            (
                scratch.components.capacity(),
                scratch.frontiers.capacity(),
                scratch.victims.capacity(),
            ),
            "warm cycle grew scratch capacity"
        );
    }
}
