//! Transfer of sealed nodes and live command streams between a local [`DB`]
//! and a remote [`NodeStore`](crate::store::NodeStore) or peer.

mod db;
mod fsw;
mod hydrate;
mod range;

pub use db::{MirrorEvent, RemoteDb};
pub use fsw::fsw_stream;
pub use hydrate::hydrate_span;
pub use hydrate::{HydratePriority, Hydrator, REQUEST_TTL};
pub use metor_proto_stellar::{Peer, identify};
pub use range::{FetchError, PAGE_BYTES};

use std::sync::Arc;

use metor_proto::schema::Schema;
use metor_proto::types::{ComponentId, IntoLenPacket, LenPacket, PacketId, PacketTy, Timestamp};
use metor_proto_stellar::{PacketSink, PacketStream};
use metor_proto_wkt::{CommandInfo, CommandKind, VTableMsg};
use stellarator::io::{AsyncWrite, OwnedReader, OwnedWriter};
use stellarator::net::TcpStream;
use stellarator::sync::Mutex;
use tracing::warn;

use crate::disruptor::Reader;
use crate::store::{NodeKey, NodeStore, SealedNode, StoreError};
use crate::time_series::TimeSeries;
use crate::{ConnState, DB, Error, PacketTx, msg_log::MsgLog};

/// Uploads a sealed resident span to `store` and marks it acknowledged.
///
/// Returns `Ok(())` once `store` holds a checksum-verified durable copy and
/// the local manifest records the acknowledgment. Calling this on an
/// already-acknowledged span is idempotent.
pub async fn offload_span(
    time_series: &TimeSeries,
    store: &dyn NodeStore,
    component_id: ComponentId,
    component_name: &str,
    schema: &Schema<Vec<u64>>,
    start_ts: Timestamp,
) -> Result<(), Error> {
    let manifest = time_series.manifest();
    let span = manifest
        .span(start_ts)
        .filter(|s| s.state == crate::manifest::SpanState::Resident)
        .ok_or_else(|| StoreError::Other("span is not resident".to_string()))?;
    let node = time_series
        .list()
        .iter()
        .find(|n| n.timestamps().first() == Some(&start_ts))
        .ok_or_else(|| StoreError::Other("resident span has no node".to_string()))?;
    let sealed = SealedNode::from_node(&node, span.seal).ok_or(StoreError::ChecksumMismatch)?;
    let key = NodeKey {
        component_id,
        component_name,
        schema,
        start_ts,
        checksum: span.seal.checksum,
    };
    store.put(key, sealed).await?;
    time_series.mark_acked(start_ts)
}

/// Reads pushed packets from `rx` and dispatches each through `handle_packet`
/// until the connection drops, returning the transport error.
pub(super) async fn ingest(
    mut rx: PacketStream<OwnedReader<TcpStream>>,
    mut buf: Vec<u8>,
    tx: Arc<Mutex<PacketSink<OwnedWriter<TcpStream>>>>,
    db: &Arc<DB>,
    mut conn: ConnState,
    label: &'static str,
    mut on_packet: impl FnMut(bool),
) -> Error {
    let mut resp_pkt = LenPacket::new(PacketTy::Msg, [0; 8], 1024 * 1024);
    loop {
        let pkt = match rx.next_grow_max(buf, crate::MAX_PACKET_LEN).await {
            Ok(pkt) => pkt,
            Err(err) => return err.into(),
        };
        let mut pkt_tx = PacketTx {
            req_id: pkt.req_id(),
            tx: tx.clone(),
            pkt: Some(resp_pkt),
        };
        match crate::handle_packet(&pkt, db, &mut pkt_tx, &mut conn).await {
            Ok(()) => on_packet(true),
            Err(err) => {
                warn!(?err, "failed to ingest {label} packet");
                on_packet(false);
            }
        }
        resp_pkt = pkt_tx.pkt.expect("len pkt taken and not given back");
        buf = pkt.into_buf().into_inner();
    }
}

/// The forwarder for a peer's command set: every id in `ids` is tailed by
/// [`tail`], each in the shape `commands` describes for it. An id without
/// a description is a message.
pub(crate) async fn forward<A: AsyncWrite>(
    ids: Vec<PacketId>,
    commands: Vec<CommandInfo>,
    tx: Arc<Mutex<PacketSink<A>>>,
    db: &Arc<DB>,
) -> Error {
    let mut tails = Vec::with_capacity(ids.len());
    for id in ids {
        let shape = commands
            .iter()
            .find(|command| command.id == id)
            .map_or(Shape::Msg, Shape::of);
        match CommandTail::open(db, id, shape) {
            Ok(tail) => tails.push(tail),
            Err(err) => return err,
        }
    }
    tail(tails, tx).await
}

/// How a command log's records go on the wire.
pub(crate) enum Shape {
    /// One `Msg` packet per record.
    Msg,
    /// One `Table` packet per record, after the vtable announce this holds
    /// until the first record goes out.
    Table(Option<VTableMsg>),
}

/// One command log a forwarder tails from its live edge.
pub(crate) struct CommandTail {
    id: PacketId,
    log: MsgLog,
    reader: Reader,
    shape: Shape,
}

impl CommandTail {
    /// Opens a live tail of `id`'s log, creating the log if needed.
    pub(crate) fn open(db: &DB, id: PacketId, shape: Shape) -> Result<Self, Error> {
        let log = db.get_or_insert_msg_log(id)?;
        let reader = log.wal_reader();
        Ok(Self {
            id,
            log,
            reader,
            shape,
        })
    }
}

impl Shape {
    /// The shape `command` describes.
    fn of(command: &CommandInfo) -> Self {
        match &command.kind {
            CommandKind::Msg(_) => Shape::Msg,
            CommandKind::Frame { vtable, .. } => Shape::Table(Some(VTableMsg {
                id: command.id,
                vtable: vtable.clone(),
            })),
        }
    }

    /// The packets for one record of command `id`: its announce, if one is
    /// still pending, then the record.
    fn packets(&mut self, id: PacketId, record: &[u8]) -> (Option<LenPacket>, LenPacket) {
        let (announce, mut pkt) = match self {
            Shape::Msg => (None, LenPacket::msg(id, record.len())),
            Shape::Table(announce) => (
                announce.take().map(|vtable| vtable.into_len_packet()),
                LenPacket::table(id, record.len()),
            ),
        };
        pkt.extend_from_slice(record);
        (announce, pkt)
    }
}

/// Forwards live records from each command log in `tails` to `tx`.
///
/// Reads directly from each log's WAL rather than persisted storage so bursts
/// are delivered in full without coalescing. Drains all available records
/// before waiting to avoid missed wakeups.
pub(crate) async fn tail<A: AsyncWrite>(
    mut tails: Vec<CommandTail>,
    tx: Arc<Mutex<PacketSink<A>>>,
) -> Error {
    use crate::msg_log::read_msg;

    if tails.is_empty() {
        std::future::pending::<()>().await;
    }
    loop {
        for CommandTail {
            id, reader, shape, ..
        } in &mut tails
        {
            while let Some(grant) = reader.try_next() {
                let mut buf: &[u8] = &grant;
                while let Some((rest, _ts, record)) = read_msg(buf) {
                    buf = rest;
                    let (announce, pkt) = shape.packets(*id, record);
                    for pkt in announce.into_iter().chain([pkt]) {
                        let tx = tx.lock().await;
                        let (sent, _) = tx.send(pkt).await;
                        if let Err(err) = sent {
                            return err.into();
                        }
                    }
                }
            }
        }
        wait_any(tails.iter().map(|tail| &tail.log)).await;
    }
}

/// Park until any of the logs' wait queues wakes — `futures_lite` has only
/// the binary race, so this is the n-ary one, polled in order.
async fn wait_any<'a>(logs: impl Iterator<Item = &'a MsgLog>) {
    use std::pin::Pin;
    use std::task::Poll;
    let mut waits: Vec<Pin<Box<dyn Future<Output = ()> + 'a>>> = logs
        .map(|log| Box::pin(log.wait()) as Pin<Box<dyn Future<Output = ()> + 'a>>)
        .collect();
    std::future::poll_fn(|cx| {
        for wait in &mut waits {
            if wait.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
        }
        Poll::Pending
    })
    .await
}

/// Fixtures shared by this module's tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::{net::SocketAddr, sync::Arc};

    use metor_proto::types::{PacketId, PrimType};
    use metor_proto::vtable::builder::{
        component, raw_field, raw_table, schema, timestamp, vtable,
    };

    use crate::DB;

    /// Registers component `name` as one `f64` per row of table `id`, the
    /// row's first eight bytes its timestamp.
    pub(crate) fn with_f64(db: &DB, id: PacketId, name: &str) {
        db.insert_vtable(metor_proto_wkt::VTableMsg {
            id,
            vtable: vtable([raw_field(
                8,
                8,
                timestamp(
                    raw_table(0, 8),
                    schema(PrimType::F64, &[1], component(name)),
                ),
            )]),
        })
        .unwrap();
    }

    /// Serves `db` on a local port, returning its address.
    pub(crate) fn serve(db: Arc<DB>) -> SocketAddr {
        let listener = stellarator::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = crate::Server { listener, db };
        stellarator::struc_con::stellar(move || server.run());
        addr
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        manifest::{SpanSource, SpanState},
        seal::{SealRecord, SealRecordExt},
        store::{LocalDirStore, NodeKey, NodeStore},
        time_series::{TimeSeries, TimeSeriesNode},
    };
    use metor_proto::{
        schema::Schema,
        types::{ComponentId, PrimType, Timestamp},
    };
    use std::path::Path;

    const COMPONENT: ComponentId = ComponentId(4242);

    fn schema() -> Schema<Vec<u64>> {
        Schema::new(PrimType::U64, [1usize]).unwrap()
    }

    fn component_schema() -> crate::ComponentSchema {
        crate::ComponentSchema::new(PrimType::U64, &[1][..])
    }

    /// Three nodes at starts 10/20/30 with 4 samples each; 10 and 20 end
    /// up sealed, 30 stays the live head.
    fn series_with_history(dir: &Path) -> TimeSeries {
        for start in [10i64, 20, 30] {
            let (_node, mut writer) =
                TimeSeriesNode::create(dir.join(start.to_string()), Timestamp(start), 8).unwrap();
            for i in 0..4 {
                writer
                    .push(Timestamp(start + i), &((start + i) as u64).to_le_bytes())
                    .unwrap();
            }
        }
        let series = TimeSeries::open(dir).unwrap();
        series.seal_rolled_nodes().unwrap();
        series
    }

    fn key<'a>(schema: &'a Schema<Vec<u64>>, seal: &SealRecord) -> NodeKey<'a> {
        NodeKey {
            component_id: COMPONENT,
            component_name: "round.trip",
            schema,
            start_ts: seal.start_ts,
            checksum: seal.checksum,
        }
    }

    #[stellarator::test]
    async fn offload_purge_rehydrate_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let series_dir = dir.path().join("component");
        crate::fs::create_dir_all(&series_dir).unwrap();
        let series = series_with_history(&series_dir);
        let store = LocalDirStore::new(dir.path().join("store"));
        let schema = schema();

        // Offload both sealed spans.
        for start in [10i64, 20] {
            offload_span(
                &series,
                &store,
                COMPONENT,
                "round.trip",
                &schema,
                Timestamp(start),
            )
            .await
            .unwrap();
        }
        let manifest = series.manifest();
        assert!(manifest.spans.iter().all(|s| s.acked));
        for span in manifest.spans.iter() {
            assert!(store.contains(key(&schema, &span.seal)).await.unwrap());
        }

        // Purge one; its bytes leave disk but the manifest remembers it.
        assert!(series.purge_span(Timestamp(10)).unwrap());
        assert!(!series_dir.join("10").exists());
        assert!(series.get(Timestamp(10)).is_none());
        assert_eq!(
            series.manifest().span(Timestamp(10)).unwrap().state,
            SpanState::RemoteOnly
        );

        // Purging an unacked or live span is refused.
        assert!(!series.purge_span(Timestamp(30)).unwrap());

        // Hydrate it back and verify the bytes survived the round trip.
        let hydrated = hydrate_span(
            &series,
            &store,
            COMPONENT,
            "round.trip",
            &component_schema(),
            Timestamp(10),
        )
        .await
        .unwrap();
        assert!(hydrated);
        let span = *series.manifest().span(Timestamp(10)).unwrap();
        assert_eq!(span.state, SpanState::Resident);
        assert_eq!(span.source, SpanSource::RemoteFetch);
        assert!(span.acked);
        let sample = series.get(Timestamp(12)).expect("hydrated sample");
        assert_eq!(sample.data(), 12u64.to_le_bytes());

        // A second hydrate finds nothing to do (already resident).
        assert!(
            !hydrate_span(
                &series,
                &store,
                COMPONENT,
                "round.trip",
                &component_schema(),
                Timestamp(10),
            )
            .await
            .unwrap()
        );
    }

    #[stellarator::test]
    async fn purged_span_hydrates_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let series_dir = dir.path().join("component");
        crate::fs::create_dir_all(&series_dir).unwrap();
        let store = LocalDirStore::new(dir.path().join("store"));
        let schema = schema();

        {
            let series = series_with_history(&series_dir);
            offload_span(
                &series,
                &store,
                COMPONENT,
                "round.trip",
                &schema,
                Timestamp(20),
            )
            .await
            .unwrap();
            assert!(series.purge_span(Timestamp(20)).unwrap());
        }

        let series = TimeSeries::open(&series_dir).unwrap();
        assert_eq!(
            series.manifest().span(Timestamp(20)).unwrap().state,
            SpanState::RemoteOnly
        );
        assert!(
            hydrate_span(
                &series,
                &store,
                COMPONENT,
                "round.trip",
                &component_schema(),
                Timestamp(20),
            )
            .await
            .unwrap()
        );
        let sample = series.get(Timestamp(21)).expect("hydrated sample");
        assert_eq!(sample.data(), 21u64.to_le_bytes());
        // The list is correctly ordered: 30 (head), 20, 10.
        let starts: Vec<i64> = series
            .list()
            .iter()
            .filter_map(|n| n.timestamps().first().map(|t| t.0))
            .collect();
        assert_eq!(starts, vec![30, 20, 10]);
    }

    /// A peer node holding a sample every 10 µs over `stamps`, put in
    /// `store`.
    async fn peer_node(
        dir: &Path,
        store: &LocalDirStore,
        stamps: std::ops::RangeInclusive<i64>,
    ) -> SealRecord {
        let start = *stamps.start();
        let (node, mut writer) =
            TimeSeriesNode::create(dir.join(start.to_string()), Timestamp(start), 8).unwrap();
        for ts in stamps.step_by(10) {
            writer
                .push(Timestamp(ts), &(ts as u64).to_le_bytes())
                .unwrap();
        }
        let seal = SealRecord::compute(&node).unwrap();
        let schema = schema();
        store
            .put(
                key(&schema, &seal),
                crate::store::SealedNode::from_node(&node, seal).unwrap(),
            )
            .await
            .unwrap();
        seal
    }

    async fn hydrate(series: &TimeSeries, store: &LocalDirStore, cover_start: i64) -> bool {
        hydrate_span(
            series,
            store,
            COMPONENT,
            "round.trip",
            &component_schema(),
            Timestamp(cover_start),
        )
        .await
        .unwrap()
    }

    fn gaps(series: &TimeSeries, range: std::ops::Range<i64>) -> Vec<(std::ops::Range<i64>, i64)> {
        let mut gaps = crate::manifest::GapVec::new();
        series.coverage(Timestamp(range.start)..Timestamp(range.end), &mut gaps);
        gaps.iter()
            .map(|g| (g.range.start.0..g.range.end.0, g.start_ts.0))
            .collect()
    }

    /// The mirror saw the live stream up to 1200, lost its connection, and
    /// came back at 1300; meanwhile the peer sealed a node over
    /// 1130..=1230. Its tail is the only copy of what the mirror missed.
    #[stellarator::test]
    async fn reconnect_gap_hydrates_only_the_missed_part() {
        let dir = tempfile::tempdir().unwrap();
        let series = TimeSeries::create(dir.path().join("component")).unwrap();
        let store = LocalDirStore::new(dir.path().join("store"));
        let peer_dir = dir.path().join("peer");

        let mut writer = series.writer().unwrap();
        series.enter_mirror_run(crate::time_series::MirrorRun::next());
        for ts in (1000..=1200).step_by(10) {
            writer
                .push_buf(Timestamp(ts), &(ts as u64).to_le_bytes())
                .unwrap();
        }
        series.enter_mirror_run(crate::time_series::MirrorRun::next());
        for ts in (1300..=1400).step_by(10) {
            writer
                .push_buf(Timestamp(ts), &(ts as u64).to_le_bytes())
                .unwrap();
        }
        series.seal_rolled_nodes().unwrap();
        assert_eq!(
            series.manifest().span(Timestamp(1000)).unwrap().source,
            SpanSource::Mirrored
        );

        let peer = peer_node(&peer_dir, &store, 1130..=1230).await;
        assert_eq!(series.merge_remote_spans([peer]).unwrap(), 1);
        assert_eq!(gaps(&series, 900..1500), [(1201..1231, 1201)]);
        let span = *series.manifest().span(Timestamp(1201)).unwrap();
        assert_eq!(span.state, SpanState::RemoteOnly);
        assert_eq!(span.seal, peer);

        assert!(hydrate(&series, &store, 1201).await);
        assert!(gaps(&series, 900..1500).is_empty());
        let manifest = series.manifest();
        let piece = manifest.span(Timestamp(1210)).unwrap();
        assert_eq!(piece.state, SpanState::Resident);
        assert_eq!(piece.source, SpanSource::Mirrored);
        assert_eq!((piece.seal.start_ts.0, piece.seal.end_ts.0), (1210, 1230));
        assert_eq!(&*manifest.shadowed, &[peer]);
        // Exactly the missed samples landed, between the two runs.
        let stamps: Vec<i64> = series
            .get_range(Timestamp(1150)..Timestamp(1310))
            .unwrap()
            .as_iter()
            .collect::<Vec<_>>()
            .iter()
            .rev()
            .flat_map(|n| n.timestamps().iter().map(|t| t.0).collect::<Vec<_>>())
            .collect();
        assert_eq!(
            stamps,
            [
                1150, 1160, 1170, 1180, 1190, 1200, 1210, 1220, 1230, 1300, 1310
            ]
        );
        assert_eq!(
            series.get(Timestamp(1220)).unwrap().data(),
            1220u64.to_le_bytes()
        );
    }

    /// A peer seal entirely under mirrored data is kept, and dropping the
    /// mirrored node makes its range fetchable again.
    #[stellarator::test]
    async fn shadowed_seal_becomes_fetchable_after_purge() {
        let dir = tempfile::tempdir().unwrap();
        let series = TimeSeries::create(dir.path().join("component")).unwrap();
        let store = LocalDirStore::new(dir.path().join("store"));
        let peer_dir = dir.path().join("peer");

        let mut writer = series.writer().unwrap();
        series.enter_mirror_run(crate::time_series::MirrorRun::next());
        for ts in (1000..=1200).step_by(10) {
            writer
                .push_buf(Timestamp(ts), &(ts as u64).to_le_bytes())
                .unwrap();
        }
        series.enter_mirror_run(crate::time_series::MirrorRun::next());
        writer
            .push_buf(Timestamp(1300), &1300u64.to_le_bytes())
            .unwrap();
        series.seal_rolled_nodes().unwrap();

        let early = peer_node(&peer_dir, &store, 1000..=1120).await;
        assert_eq!(series.merge_remote_spans([early]).unwrap(), 1);
        assert_eq!(&*series.manifest().shadowed, &[early]);
        assert!(gaps(&series, 900..1500).is_empty());

        // Samples 1130..=1200 have no peer seal behind them yet.
        assert!(!series.purge_span(Timestamp(1000)).unwrap());

        let late = peer_node(&peer_dir, &store, 1130..=1230).await;
        series.merge_remote_spans([late]).unwrap();
        assert!(hydrate(&series, &store, 1201).await);

        // Now every mirrored sample is held by a peer seal.
        assert!(series.purge_span(Timestamp(1000)).unwrap());
        assert!(series.get(Timestamp(1100)).is_none());
        let manifest = series.manifest();
        assert!(manifest.shadowed.is_empty());
        // The late seal's tail was settled by its fetch, so only the
        // purged stretch comes back.
        assert_eq!(
            gaps(&series, 900..1500),
            [(1000..1121, 1000), (1130..1201, 1130)]
        );
        let early_span = manifest.span(Timestamp(1000)).unwrap();
        assert!(early_span.is_whole());
        assert_eq!(early_span.seal, early);

        assert!(hydrate(&series, &store, 1000).await);
        assert!(hydrate(&series, &store, 1130).await);
        assert!(gaps(&series, 900..1500).is_empty());
        let manifest = series.manifest();
        assert_eq!(
            manifest.span(Timestamp(1000)).unwrap().source,
            SpanSource::RemoteFetch
        );
        assert_eq!(
            manifest.span(Timestamp(1130)).unwrap().source,
            SpanSource::Mirrored
        );
        for ts in [1050, 1150, 1200, 1220] {
            assert_eq!(
                series.get(Timestamp(ts)).unwrap().data(),
                (ts as u64).to_le_bytes()
            );
        }
    }
}
