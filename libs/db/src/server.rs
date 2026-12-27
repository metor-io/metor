#[cfg(feature = "sql")]
use std::borrow::Cow;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{self, AtomicBool, AtomicI64, AtomicU64},
    },
    time::Duration,
};
#[cfg(not(target_family = "wasm"))]
use std::{
    net::{SocketAddr, ToSocketAddrs},
    path::Path,
};
use web_time::Instant;

#[cfg(feature = "sql")]
use futures_lite::StreamExt;
use metor_proto::{
    registry::VTableRegistry,
    types::{
        ComponentId, IntoLenPacket, LenPacket, Msg, OwnedPacket as Packet, PacketHeader, PacketId,
        PacketTy, PrimType, RequestId, Timestamp,
    },
    vtable::{
        VTable,
        builder::{self, raw_field, raw_table, timestamp, vtable},
    },
};
use metor_proto_stellar::{PacketSink, PacketStream};
use metor_proto_wkt::*;
#[cfg(not(target_family = "wasm"))]
use stellarator::net::{TcpListener, UdpSocket};
use stellarator::{
    buf::Slice,
    io::{AsyncRead, AsyncWrite, OwnedReader, OwnedWriter, SplitExt},
    net::TcpStream,
    rent,
    sync::{Mutex, WaitQueue},
};
#[cfg(not(target_family = "wasm"))]
use tracing::info;
use tracing::{debug, trace, warn};
use zerocopy::IntoBytes;

use crate::{
    AtomicTimestampExt, Component, ComponentSchema, DB, Error, manifest, msg_log::MsgLog, remote,
    seal::SealRecord, series, store, time_series, vtable_stream::handle_vtable_stream,
};

// A page can't listen or send datagrams, so the browser build serves no
// one; it only ever dials out.
#[cfg(not(target_family = "wasm"))]
pub struct Server {
    pub listener: TcpListener,
    pub db: Arc<DB>,
}

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
impl Server {
    pub fn new(path: impl AsRef<Path>, addr: SocketAddr) -> Result<Server, Error> {
        info!(?addr, "listening");
        let listener = TcpListener::bind(addr)?;
        Server::from_listener(listener, path)
    }

    pub fn from_listener(listener: TcpListener, path: impl AsRef<Path>) -> Result<Server, Error> {
        let path = path.as_ref().to_path_buf();
        let db = if path.exists() {
            DB::open(path)?
        } else {
            DB::create(path)?
        };
        let db = Arc::new(db);
        Ok(Server { listener, db })
    }

    pub async fn run(self) -> Result<(), Error> {
        let Self { listener, db } = self;
        let addr = listener.local_addr()?;
        let udp_db = db.clone();
        stellarator::struc_con::stellar(move || Self::handle_udp(addr, udp_db));
        loop {
            let stream = listener.accept().await?;
            let peer_addr = stream.peer_addr()?;
            trace!(?peer_addr, "accepted connection");
            let conn_db = db.clone();
            stellarator::struc_con::stellar(move || handle_conn(stream, conn_db));
        }
    }

    pub async fn handle_udp(addr: SocketAddr, db: Arc<DB>) -> Result<(), Error> {
        let socket = UdpSocket::bind(addr)?;
        let (rx, tx) = socket.split();
        let rx = PacketStream::new(rx);
        let tx = Arc::new(Mutex::new(PacketSink::new(tx)));
        handle_conn_inner(tx, rx, db).await?;
        Ok(())
    }
}

pub async fn handle_conn(stream: TcpStream, db: Arc<DB>) {
    let (rx, tx) = stream.split();
    let rx = PacketStream::new(rx);
    let tx = Arc::new(Mutex::new(PacketSink::new(tx)));
    match handle_conn_inner(tx, rx, db).await {
        Ok(_) => {}
        Err(err) if err.is_stream_closed() => {}
        Err(err) => {
            warn!(?err, "error handling stream")
        }
    }
}

/// Per-connection protocol state. Node uploads span several packets
/// (offer, chunks, done), so the in-flight staging lives here rather than
/// in the DB.
#[derive(Default)]
pub(crate) struct ConnState {
    incoming_node: Option<IncomingNode>,
    /// Whether this connection carries an upstream peer's stream down into
    /// this db, as a mirror or fsw link does. Its tables are telemetry even
    /// under a frame command's id: a vehicle that records the port a
    /// command lands on sends the same table back down, and logging that
    /// echo as a command would forward it up again, round and round.
    downlink: bool,
    /// Set on a db mirror's connection: the peer is the authority for
    /// everything it streams, so the components it writes are mirrored.
    mirror: Option<time_series::MirrorRun>,
    /// Per-connection background streaming tasks; cancelled automatically when
    /// the connection closes and `ConnState` drops.
    tasks: Vec<stellarator::JoinHandleDropGuard<()>>,
}

impl ConnState {
    fn track<T: 'static>(&mut self, handle: stellarator::JoinHandle<T>) {
        self.tasks.push(
            stellarator::spawn(async move {
                let _ = handle.await;
            })
            .drop_guard(),
        );
    }
    /// The state for a connection that ingests an upstream peer's stream.
    pub(crate) fn downlink() -> Self {
        Self {
            downlink: true,
            ..Self::default()
        }
    }

    /// The state for a db mirror's connection, a downlink whose peer can
    /// serve back everything it streams.
    pub(crate) fn mirror() -> Self {
        Self {
            mirror: Some(time_series::MirrorRun::next()),
            ..Self::downlink()
        }
    }
}

struct IncomingNode {
    component_id: ComponentId,
    seal: SealRecord,
    staging: store::NodeStaging,
}

/// The largest packet a connection accepts.
pub(crate) const MAX_PACKET_LEN: usize = 1024 * 1024 * 1024;

/// What a connection's receive buffer and response packet start at. Large
/// enough for any UDP datagram, since a datagram that doesn't fit is cut.
const CONN_BUF_LEN: usize = 128 * 1024;

async fn handle_conn_inner<A: AsyncRead + AsyncWrite + 'static>(
    mut tx: Arc<Mutex<PacketSink<OwnedWriter<A>>>>,
    mut rx: PacketStream<OwnedReader<A>>,
    db: Arc<DB>,
) -> Result<(), Error> {
    // Both buffers start small and grow to the largest packet the
    // connection carries, up to `MAX_PACKET_LEN`, so each open connection
    // costs only what it uses.
    let mut buf = vec![0u8; CONN_BUF_LEN];
    let mut resp_pkt = LenPacket::new(PacketTy::Msg, [0; 8], CONN_BUF_LEN);
    let mut conn = ConnState::default();
    loop {
        let pkt = rx.next_grow_max(buf, MAX_PACKET_LEN).await?;
        let req_id = pkt.req_id();
        let mut pkt_tx = PacketTx {
            req_id,
            tx,
            pkt: Some(resp_pkt),
        };
        let result = handle_packet(&pkt, &db, &mut pkt_tx, &mut conn).await;
        buf = pkt.into_buf().into_inner();
        match result {
            Ok(_) => {}
            Err(err) if err.is_stream_closed() => {}
            Err(err) => {
                warn!(?err, "error handling packet");
                if let Err(err) = pkt_tx
                    .send_msg(&ErrorResponse {
                        description: err.to_string(),
                    })
                    .await
                {
                    warn!(?err, "error sending err resp");
                }
            }
        }
        resp_pkt = pkt_tx.pkt.expect("len pkt taken and not given back");
        tx = pkt_tx.tx;
    }
}

pub struct PacketTx<A: AsyncWrite + 'static> {
    pub(crate) req_id: RequestId,
    pub(crate) tx: Arc<Mutex<PacketSink<OwnedWriter<A>>>>,
    pub(crate) pkt: Option<LenPacket>,
}

impl<A: AsyncWrite + 'static> Clone for PacketTx<A> {
    fn clone(&self) -> Self {
        Self {
            req_id: self.req_id,
            tx: self.tx.clone(),
            pkt: self.pkt.clone(),
        }
    }
}

impl<A: AsyncWrite + 'static> PacketTx<A> {
    pub async fn send_msg<M: Msg>(&mut self, msg: &M) -> Result<(), Error> {
        let req_id = self.req_id;
        self.send_with_builder(|pkt| {
            pkt.as_mut_packet().header = PacketHeader::new(PacketTy::Msg, M::ID, req_id);
            pkt.clear();
            postcard::serialize_with_flavor(&msg, pkt).map_err(Error::from)
        })
        .await
    }

    pub async fn send_with_builder(
        &mut self,
        builder: impl FnOnce(&mut LenPacket) -> Result<(), Error> + '_,
    ) -> Result<(), Error> {
        let mut pkt = self.pkt.take().expect("missing len pkt");
        pkt.clear();
        if let Err(err) = builder(&mut pkt) {
            self.pkt = Some(pkt);
            return Err(err);
        }
        pkt.as_mut_packet().header.req_id = self.req_id;
        let tx = self.tx.lock().await;
        let res = rent!(tx.send(pkt).await, pkt);
        self.pkt = Some(pkt);
        res.map_err(Error::from)
    }
}

pub(crate) async fn handle_packet<A: AsyncWrite + 'static>(
    pkt: &Packet<Slice<Vec<u8>>>,
    db: &Arc<DB>,
    tx: &mut PacketTx<A>,
    conn: &mut ConnState,
) -> Result<(), Error> {
    trace!(?pkt, "handling pkt");
    match &pkt {
        Packet::Msg(m) if m.id == VTableMsg::ID => {
            let vtable = m.parse::<VTableMsg>()?;
            db.insert_vtable(vtable)?;
        }
        #[cfg(not(target_family = "wasm"))]
        Packet::Msg(m) if m.id == UdpUnicast::ID => {
            let udp_broadcast = m.parse::<UdpUnicast>()?;
            let db = db.clone();
            let addr = udp_broadcast
                .addr
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| {
                    Error::Io(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "missing socket ip",
                    ))
                })?;
            handle_unicast_stream(addr, udp_broadcast.stream, db);
        }
        Packet::Msg(m) if m.id == Stream::ID => {
            let stream = m.parse::<Stream>()?;
            let tx = tx.tx.clone();
            let db = db.clone();
            conn.tasks
                .push(handle_stream(tx, stream, db, m.req_id).drop_guard());
        }
        Packet::Msg(m) if m.id == SetStreamState::ID => {
            let set_stream_state = m.parse::<SetStreamState>()?;
            let stream_id = set_stream_state.id;
            db.with_state(|s| {
                let Some(state) = s.streams.get(&stream_id) else {
                    return Err(Error::StreamNotFound(stream_id));
                };
                debug!(msg = ?set_stream_state, "set_stream_state received");
                if let Some(playing) = set_stream_state.playing {
                    state.set_playing(playing);
                }
                if let Some(timestamp) = set_stream_state.timestamp {
                    state.set_timestamp(timestamp);
                }
                if let Some(frequency) = set_stream_state.frequency {
                    state.set_frequency(frequency);
                }
                Ok(())
            })?;
        }
        Packet::Msg(m) if m.id == GetSchema::ID => {
            let get_schema = m.parse::<GetSchema>()?;
            let schema = db.with_state(|state| {
                state
                    .components
                    .get(&get_schema.component_id)
                    .map(|component| component.schema.to_schema())
                    .ok_or(Error::ComponentNotFound(get_schema.component_id))
            })?;
            tx.send_msg(&SchemaMsg(schema)).await?;
        }
        Packet::Msg(m) if m.id == GetTimeSeries::ID => {
            let req = m.parse::<GetTimeSeries>()?;
            let component = db.with_state(|state| {
                let Some(component) = state.components.get(&req.component_id) else {
                    return Err(Error::ComponentNotFound(req.component_id));
                };
                Ok(component.clone())
            })?;

            let req_id = tx.req_id;
            tx.send_with_builder(move |pkt| {
                pkt.as_mut_packet().header =
                    PacketHeader::new(PacketTy::TimeSeries, req.id, req_id);
                pkt.clear();
                series::answer(pkt, &component.time_series, &req, component.schema.size())
            })
            .await?;
        }
        Packet::Msg(m) if m.id == SetComponentMetadata::ID => {
            let SetComponentMetadata(metadata) = m.parse::<SetComponentMetadata>()?;
            db.set_component_metadata(metadata)?;
        }
        Packet::Msg(m) if m.id == GetComponentMetadata::ID => {
            let GetComponentMetadata { component_id } = m.parse::<GetComponentMetadata>()?;

            tx.send_with_builder(|pkt| {
                pkt.as_mut_packet().header =
                    PacketHeader::new(PacketTy::Msg, ComponentMetadata::ID, m.req_id);
                pkt.clear();
                db.with_state(|state| {
                    let Some(metadata) = state.component_metadata.get(&component_id) else {
                        return Err(Error::ComponentNotFound(component_id));
                    };
                    postcard::serialize_with_flavor(&metadata, pkt).map_err(Error::from)
                })
            })
            .await?;
        }

        Packet::Msg(m) if m.id == DumpMetadata::ID => {
            let msg = db.with_state(|state| {
                let component_metadata = state.component_metadata.values().cloned().collect();

                let msg_metadata = state
                    .msg_logs
                    .values()
                    .flat_map(|m| m.metadata())
                    .cloned()
                    .collect();
                DumpMetadataResp {
                    component_metadata,
                    msg_metadata,
                    db_config: state.db_config.clone(),
                }
            });
            tx.send_msg(&msg).await?;
        }
        Packet::Msg(m) if m.id == DumpSchema::ID => {
            let msg = db.with_state(|state| {
                let schemas = state
                    .components
                    .values()
                    .map(|c| (c.component_id, c.schema.to_schema()))
                    .collect();
                DumpSchemaResp { schemas }
            });

            tx.send_msg(&msg).await?;
        }

        Packet::Msg(m) if m.id == SubscribeLastUpdated::ID => {
            let mut tx = tx.clone();
            let db = db.clone();
            conn.tasks.push(
                stellarator::spawn(async move {
                    loop {
                        let last_updated = db.last_updated.latest();
                        match tx.send_msg(&LastUpdated(last_updated)).await {
                            Err(err) if err.is_stream_closed() => return,
                            Err(err) => {
                                warn!(?err, "failed to send packet");
                                return;
                            }
                            Ok(()) => {}
                        }
                        db.last_updated.wait_for(|time| time > last_updated).await;
                    }
                })
                .drop_guard(),
            );
        }
        Packet::Msg(m) if m.id == SetDbConfig::ID => {
            let SetDbConfig {
                recording,
                metadata,
            } = m.parse::<SetDbConfig>()?;
            if let Some(recording) = recording {
                db.with_state_mut(|s| {
                    s.db_config.recording = recording;
                });
                db.recording_cell.set_playing(recording);
            }
            db.with_state_mut(|s| {
                s.db_config.metadata.extend(metadata);
            });
            db.save_db_state()?;
            tx.send_msg(&db.db_config()).await?;
        }
        Packet::Msg(m) if m.id == GetEarliestTimestamp::ID => {
            tx.send_msg(&EarliestTimestamp(db.earliest_timestamp.latest()))
                .await?;
        }
        Packet::Msg(m) if m.id == GetDbSettings::ID => {
            let settings = db.db_config();
            tx.send_msg(&settings).await?;
        }
        Packet::Table(table) => {
            trace!(table.len = table.buf.len(), "sinking table");
            let buf = stellarator::buf::deref(&table.buf);
            if !conn.downlink && db.with_state(|s| s.frame_command(table.id).is_some()) {
                db.push_msg(Timestamp::now(), table.id, buf)?;
            } else {
                db.ingest_table_from(table.id, buf, conn.mirror)?;
            }
        }
        #[cfg(feature = "sql")]
        Packet::Msg(m) if m.id == SQLQuery::ID => {
            let SQLQuery(query) = m.parse::<SQLQuery>()?;
            let db = db.clone();
            let (tokio_tx, rx) = thingbuf::mpsc::channel::<Vec<u8>>(4);
            use stellarator::struc_con::Joinable;
            let res = stellarator::struc_con::tokio(move |_| async move {
                let df = db.sql(&query).await?;
                let mut stream = df.execute_stream().await?;

                while let Some(batch) = stream.next().await {
                    let batch = batch?;
                    let mut buf = vec![];
                    let mut writer =
                        ::arrow::ipc::writer::StreamWriter::try_new(&mut buf, batch.schema_ref())?;
                    writer.write(&batch)?;
                    writer.finish()?;
                    let _ = tokio_tx.send(buf).await;
                }
                Ok::<_, Error>(())
            })
            .join();
            while let Some(batch) = rx.recv().await {
                tx.send_msg(&ArrowIPC {
                    batch: Some(Cow::Owned(batch)),
                })
                .await?;
            }
            res.await??;
            tx.send_msg(&ArrowIPC { batch: None }).await?;
        }
        Packet::Msg(m) if m.id == SetMsgMetadata::ID => {
            let SetMsgMetadata { id, metadata } = m.parse::<SetMsgMetadata>()?;
            db.set_msg_metadata(id, metadata)?;
        }
        Packet::Msg(m) if m.id == MsgStream::ID => {
            let MsgStream { msg_id } = m.parse::<MsgStream>()?;
            if let Some(vtable) = db.with_state(|s| s.frame_command(msg_id).cloned()) {
                let tail = remote::CommandTail::open(db, msg_id, remote::Shape::Table(None))?;
                // Announced here, not by the tail, so it precedes every
                // record any stream on this connection sends.
                tx.send_msg(&VTableMsg { id: msg_id, vtable }).await?;
                conn.track(stellarator::spawn(remote::tail(vec![tail], tx.tx.clone())));
                return Ok(());
            }
            let msg_log = db.get_or_insert_msg_log(msg_id)?;
            let req_id = m.req_id;
            conn.track(stellarator::spawn(handle_msg_stream(
                msg_id,
                req_id,
                msg_log,
                tx.tx.clone(),
            )));
        }
        Packet::Msg(m) if m.id == SyncMsgs::ID => {
            conn.track(stellarator::spawn(handle_msg_sync(
                tx.tx.clone(),
                db.clone(),
                m.req_id,
            )));
        }
        Packet::Msg(m) if m.id == FixedRateMsgStream::ID => {
            let FixedRateMsgStream { msg_id, fixed_rate } = m.parse::<FixedRateMsgStream>()?;
            let msg_log = db.get_or_insert_msg_log(msg_id)?;
            let stream_state =
                db.get_or_insert_fixed_rate_state(fixed_rate.stream_id, fixed_rate.behavior);
            conn.track(stellarator::spawn(handle_fixed_rate_msg_stream(
                msg_id,
                m.req_id,
                msg_log,
                tx.tx.clone(),
                stream_state,
            )));
        }
        Packet::Msg(m) if m.id == GetMsgMetadata::ID => {
            let GetMsgMetadata { msg_id } = m.parse::<GetMsgMetadata>()?;
            let Some(metadata) =
                db.with_state(|s| s.msg_logs.get(&msg_id).and_then(|m| m.metadata().cloned()))
            else {
                return Err(Error::MsgNotFound(msg_id));
            };
            tx.send_msg(&metadata).await?;
        }
        Packet::Msg(m) if m.id == GetMsgs::ID => {
            let GetMsgs {
                msg_id,
                range,
                limit,
            } = m.parse::<GetMsgs>()?;
            let msg_log = db.with_state(|s| {
                s.msg_logs
                    .get(&msg_id)
                    .ok_or(Error::MsgNotFound(msg_id))
                    .cloned()
            })?;
            let slice = msg_log.get_range(range);
            let data = if let Some(slice) = slice {
                // Node order is newest-first; reverse so the batch reads
                // chronologically and `limit` keeps the oldest-first prefix.
                let node_slices: Vec<_> = slice.as_iter().collect();
                let mut collected = Vec::new();
                'outer: for node_slice in node_slices.iter().rev() {
                    for (timestamp, msg) in node_slice.msgs() {
                        if let Some(limit) = limit
                            && collected.len() >= limit
                        {
                            break 'outer;
                        }
                        collected.push((timestamp, msg.to_vec()));
                    }
                }
                collected
            } else {
                Vec::new()
            };
            tx.send_msg(&MsgBatch { data }).await?;
        }
        Packet::Msg(m) if m.id == ListNotebooks::ID => {
            let names = db.notebooks().list()?;
            tx.send_msg(&NotebookList { names }).await?;
        }
        Packet::Msg(m) if m.id == GetNotebook::ID => {
            let GetNotebook { name } = m.parse()?;
            let text = db.notebooks().get(&name)?;
            tx.send_msg(&Notebook { text }).await?;
        }
        Packet::Msg(m) if m.id == PutNotebook::ID => {
            let PutNotebook {
                name,
                text,
                replaces,
            } = m.parse()?;
            let stored = db.notebooks().put(&name, &text, replaces.as_deref())?;
            tx.send_msg(&NotebookPut { stored }).await?;
        }
        Packet::Msg(m) if m.id == MoveNotebook::ID => {
            let MoveNotebook { name, to, text } = m.parse()?;
            let moved = db.notebooks().rename(&name, to.as_deref(), &text)?;
            tx.send_msg(&moved).await?;
        }
        #[cfg(feature = "sql")]
        Packet::Msg(m) if m.id == SaveArchive::ID => {
            let SaveArchive { path, format } = m.parse()?;
            db.save_archive(&path, format)?;
            tx.send_msg(&ArchiveSaved { path }).await?;
        }
        Packet::Msg(m) if m.id == VTableStream::ID => {
            let VTableStream { id } = m.parse::<VTableStream>()?;
            let vtable = db
                .with_state(|state| state.vtable_registry.get(&id).cloned())
                .ok_or(Error::InvalidMsgId)?;
            conn.track(stellarator::spawn(handle_vtable_stream(
                id,
                vtable,
                db.clone(),
                tx.tx.clone(),
                m.req_id,
            )));
        }
        #[cfg(not(target_family = "wasm"))]
        Packet::Msg(m) if m.id == UdpVTableStream::ID => {
            let UdpVTableStream { id, addr } = m.parse::<UdpVTableStream>()?;
            let addr = addr.to_socket_addrs()?.next().ok_or_else(|| {
                Error::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "missing socket ip",
                ))
            })?;
            db.with_state_mut(|state| {
                // ensure idempotency
                if state.udp_vtable_streams.contains(&(addr, id)) {
                    return Ok(());
                }
                let vtable = state
                    .vtable_registry
                    .get(&id)
                    .ok_or(Error::InvalidMsgId)?
                    .clone();
                let db = db.clone();
                let req_id = m.req_id;
                stellarator::struc_con::stellar(move || async move {
                    info!("VTable streaming to udp://{}", addr);
                    let mut socket = UdpSocket::ephemeral()?;
                    socket.connect(addr);
                    let (_, tx) = socket.split();
                    let tx = Arc::new(Mutex::new(PacketSink::new(tx)));
                    handle_vtable_stream(id, vtable, db, tx, req_id).await
                });
                state.udp_vtable_streams.insert((addr, id));
                Ok::<_, Error>(())
            })?;
        }
        Packet::Msg(m) if m.id == GetDbInfo::ID => {
            let (command_ids, namespace, commands) = db.with_state(|s| {
                (
                    s.command_ids.clone(),
                    s.namespace.clone(),
                    s.commands.clone(),
                )
            });
            tx.send_msg(&DbInfoResp {
                protocol_version: NODE_PROTOCOL_VERSION,
                features: FEATURE_MSG_SYNC
                    | FEATURE_RANGE_FETCH
                    | FEATURE_UNSEALED_HEAD
                    | FEATURE_NOTEBOOKS,
                command_ids,
                namespace,
                commands,
                last_updated: Some(db.last_updated.latest()).filter(|t| t.0 != i64::MIN),
                instance_id: Some(db.instance_id()),
                ephemeral: db.ephemeral(),
            })
            .await?;
        }
        Packet::Msg(m) if m.id == GetNodeManifest::ID => {
            let GetNodeManifest { component_id } = m.parse::<GetNodeManifest>()?;
            // Unknown components list empty rather than erroring: to a
            // Distinguish an unknown component from one with no sealed nodes yet.
            // call for the same response.
            let component = db.with_state(|state| state.components.get(&component_id).cloned());
            let (nodes, head) = component
                .map(|component| {
                    let series = &component.time_series;
                    let manifest = series.manifest();
                    let nodes: Vec<SealRecord> = manifest
                        .spans
                        .iter()
                        .filter(|s| s.state == manifest::SpanState::Resident)
                        .map(|s| s.seal)
                        .collect();
                    (nodes, series.unsealed_head(&manifest))
                })
                .unwrap_or_default();
            tx.send_msg(&NodeManifestResp {
                component_id,
                nodes,
                head,
            })
            .await?;
        }
        Packet::Msg(m) if m.id == FetchNode::ID => {
            let FetchNode {
                component_id,
                start_ts,
                chunk_bytes,
            } = m.parse::<FetchNode>()?;
            let component = db.with_state(|state| {
                state
                    .components
                    .get(&component_id)
                    .cloned()
                    .ok_or(Error::ComponentNotFound(component_id))
            })?;
            let manifest = component.time_series.manifest();
            let seal = manifest
                .span(start_ts)
                .filter(|s| s.state == manifest::SpanState::Resident)
                .map(|s| s.seal)
                .ok_or(Error::TimeRangeOutOfBounds)?;
            let node = component
                .time_series
                .list()
                .iter()
                .find(|n| n.timestamps().first() == Some(&start_ts))
                .ok_or(Error::TimeRangeOutOfBounds)?;
            let sealed = store::SealedNode::from_node(&node, seal)
                .ok_or(Error::Store(store::StoreError::ChecksumMismatch))?;
            let chunk_bytes = (chunk_bytes as usize).clamp(4 * 1024, 1024 * 1024);
            for chunk in sealed.chunks(chunk_bytes) {
                tx.send_msg(&NodeChunk {
                    component_id,
                    start_ts,
                    file: chunk.file,
                    offset: chunk.offset,
                    payload: chunk.bytes.to_vec(),
                })
                .await?;
            }
            tx.send_msg(&FetchNodeDone { seal }).await?;
        }
        Packet::Msg(m) if m.id == OfferNode::ID => {
            let OfferNode {
                component_id,
                component_name,
                schema,
                seal,
            } = m.parse::<OfferNode>()?;
            let schema = ComponentSchema::from(schema);
            if schema.size() as u64 != seal.element_size {
                return Err(Error::SchemaMismatch);
            }
            let is_new = db.with_state(|s| s.get_component(component_id).is_none());
            db.insert_component(component_id, schema)?;
            if is_new
                && !component_name.is_empty()
                && let Some(meta) =
                    db.with_state(|s| s.get_component_metadata(component_id).cloned())
            {
                db.set_component_metadata(ComponentMetadata {
                    name: component_name,
                    ..meta
                })?;
            }
            let component = db.with_state(|state| {
                state
                    .components
                    .get(&component_id)
                    .cloned()
                    .ok_or(Error::ComponentNotFound(component_id))
            })?;
            let already_have = component
                .time_series
                .manifest()
                .span(seal.start_ts)
                .is_some_and(|s| {
                    s.state == manifest::SpanState::Resident && s.seal.checksum == seal.checksum
                });
            if already_have {
                conn.incoming_node = None;
                tx.send_msg(&OfferNodeResp {
                    accept: false,
                    already_have: true,
                })
                .await?;
            } else {
                let staging =
                    store::NodeStaging::create(&db.path.join(component_id.to_string()), &seal)?;
                conn.incoming_node = Some(IncomingNode {
                    component_id,
                    seal,
                    staging,
                });
                tx.send_msg(&OfferNodeResp {
                    accept: true,
                    already_have: false,
                })
                .await?;
            }
        }
        Packet::Msg(m) if m.id == NodeChunk::ID => {
            let chunk = m.parse::<NodeChunk>()?;
            let incoming = conn
                .incoming_node
                .as_mut()
                .filter(|i| {
                    i.component_id == chunk.component_id && i.seal.start_ts == chunk.start_ts
                })
                .ok_or(Error::BadMessage)?;
            incoming.staging.append(&store::SealedChunk {
                file: chunk.file,
                offset: chunk.offset,
                bytes: &chunk.payload,
            })?;
        }
        Packet::Msg(m) if m.id == PushNodeDone::ID => {
            let done = m.parse::<PushNodeDone>()?;
            let incoming = conn
                .incoming_node
                .take()
                .filter(|i| {
                    i.component_id == done.component_id
                        && i.seal.start_ts == done.start_ts
                        && i.seal.checksum == done.checksum
                })
                .ok_or(Error::BadMessage)?;
            let component = db.with_state(|state| {
                state
                    .components
                    .get(&incoming.component_id)
                    .cloned()
                    .ok_or(Error::ComponentNotFound(incoming.component_id))
            })?;
            let installed = component.time_series.install_node(
                incoming.staging,
                &incoming.seal,
                manifest::SpanSource::LocalIngest,
            );
            if let Err(err) = &installed {
                warn!(?err, component_id = ?incoming.component_id, "failed to install offered node");
            } else {
                db.earliest_timestamp.update_min(incoming.seal.start_ts);
                db.last_updated.update_max(incoming.seal.end_ts);
                db.last_sample.update_max(incoming.seal.end_ts);
            }
            tx.send_msg(&NodeAck {
                component_id: done.component_id,
                start_ts: done.start_ts,
                checksum: done.checksum,
                durable: installed.is_ok(),
            })
            .await?;
        }
        // Node-transfer protocol messages never carry telemetry: one that
        // no arm above matched is a stray reply, not a message to record.
        // Every other unmatched message (alarms, sequences, …) MUST fall
        // through — recording it in the msg log is the pub/sub mechanism
        // its views read from.
        Packet::Msg(m) if NODE_PROTOCOL_MESSAGES.contains(&m.id) => {
            warn!(id = ?m.id, "ignoring stray node-protocol message");
        }
        Packet::Msg(m) => {
            let timestamp = m.timestamp.unwrap_or(Timestamp::now());
            db.push_msg(timestamp, m.id, &m.buf)?
        }
        _ => {}
    }
    Ok(())
}

pub async fn handle_msg_stream<A: AsyncWrite>(
    msg_id: PacketId,
    req_id: RequestId,
    msg_log: MsgLog,
    tx: Arc<Mutex<PacketSink<A>>>,
) -> Result<(), Error> {
    let mut pkt = LenPacket::msg(msg_id, 64).with_request_id(req_id);
    loop {
        msg_log.wait().await;
        let Some(msg_ref) = msg_log.latest() else {
            continue;
        };
        let tx = tx.lock().await;
        pkt.clear();
        let Some(msg) = msg_ref.data() else {
            continue;
        };
        pkt.extend_from_slice(msg);
        rent!(tx.send(pkt).await, pkt)?;
    }
}

/// Stream every message log outside the command set over one connection:
/// each log's metadata, its latest record, then its live records. New logs
/// join as `metadata_gen` moves.
async fn handle_msg_sync<A: AsyncWrite + 'static>(
    sink: Arc<Mutex<PacketSink<A>>>,
    db: Arc<DB>,
    req_id: RequestId,
) -> Result<(), Error> {
    let mut visited: HashSet<PacketId> = HashSet::new();
    let mut _tasks: Vec<stellarator::JoinHandleDropGuard<Result<(), Error>>> = Vec::new();
    loop {
        let fresh: Vec<(PacketId, MsgLog)> = db.with_state(|s| {
            s.msg_logs
                .iter()
                .filter(|(id, _)| !visited.contains(*id) && !s.command_ids.contains(id))
                .map(|(id, log)| (*id, log.clone()))
                .collect()
        });
        for (id, log) in fresh {
            visited.insert(id);
            _tasks
                .push(stellarator::spawn(sync_msg_log(sink.clone(), id, log, req_id)).drop_guard());
        }
        db.metadata_gen.wait().await;
    }
}

/// One log's tail: the WAL reader is taken before `latest` is read, so no
/// record falls between the two; the reader's own copy of the seeded latest
/// is dropped once.
async fn sync_msg_log<A: AsyncWrite>(
    sink: Arc<Mutex<PacketSink<A>>>,
    id: PacketId,
    log: MsgLog,
    req_id: RequestId,
) -> Result<(), Error> {
    use crate::msg_log::read_msg;

    async fn send<A: AsyncWrite>(
        sink: &Mutex<PacketSink<A>>,
        pkt: LenPacket,
    ) -> Result<bool, Error> {
        let tx = sink.lock().await;
        let (sent, _) = tx.send(pkt).await;
        match sent {
            Ok(_) => Ok(true),
            Err(err) => {
                let err = Error::from(err);
                if err.is_stream_closed() {
                    Ok(false)
                } else {
                    Err(err)
                }
            }
        }
    }

    if let Some(metadata) = log.metadata().cloned() {
        let pkt = (&SetMsgMetadata { id, metadata }).with_request_id(req_id);
        if !send(&sink, pkt).await? {
            return Ok(());
        }
    }

    let mut reader = log.wal_reader();
    // `latest` reads the persisted head, which trails the WAL by one
    // persist pass; flushing behind the reader makes the seed complete,
    // and a record committed between the two arrives twice — the seam the
    // skip below closes.
    log.flush_pending()?;
    let mut seed: Option<(Timestamp, Vec<u8>)> = None;
    if let Some(latest) = log.latest()
        && let Some(data) = latest.data()
    {
        let ts = latest.timestamp();
        seed = Some((ts, data.to_vec()));
        let mut pkt = LenPacket::msg_with_timestamp(id, ts, data.len());
        pkt.extend_from_slice(data);
        if !send(&sink, pkt.with_request_id(req_id)).await? {
            return Ok(());
        }
    }

    loop {
        while let Some(grant) = reader.try_next() {
            let mut buf: &[u8] = &grant;
            while let Some((rest, ts, msg)) = read_msg(buf) {
                buf = rest;
                if let Some((seed_ts, seed_msg)) = seed.take()
                    && seed_ts == ts
                    && seed_msg == msg
                {
                    continue;
                }
                let mut pkt = LenPacket::msg_with_timestamp(id, ts, msg.len());
                pkt.extend_from_slice(msg);
                if !send(&sink, pkt.with_request_id(req_id)).await? {
                    return Ok(());
                }
            }
        }
        log.wait().await;
    }
}

pub async fn handle_fixed_rate_msg_stream<A: AsyncWrite>(
    msg_id: PacketId,
    req_id: RequestId,
    msg_log: MsgLog,
    tx: Arc<Mutex<PacketSink<A>>>,
    stream_state: Arc<FixedRateStreamState>,
) -> Result<(), Error> {
    let mut pkt = LenPacket::msg_with_timestamp(msg_id, Timestamp(0), 64).with_request_id(req_id);
    let mut last_sent_timestamp: Option<Timestamp> = None;
    loop {
        if !stream_state.wait_for_playing().await {
            return Ok(());
        }
        let start = Instant::now();
        let current_timestamp = stream_state.current_timestamp();
        let Some(msg_ref) = msg_log.get_nearest(current_timestamp) else {
            stream_state
                .wait_for_tick(start.elapsed(), current_timestamp)
                .await;
            continue;
        };
        let Some(msg) = msg_ref.data() else {
            stream_state
                .wait_for_tick(start.elapsed(), current_timestamp)
                .await;
            continue;
        };
        let msg_timestamp = msg_ref.timestamp();

        if Some(msg_timestamp) == last_sent_timestamp {
            stream_state
                .wait_for_tick(start.elapsed(), current_timestamp)
                .await;
            continue;
        }

        {
            let tx = tx.lock().await;
            pkt.clear();
            pkt.extend_from_slice(msg_timestamp.as_bytes());
            pkt.extend_from_slice(msg);
            rent!(tx.send(pkt).await, pkt)?;
        }
        last_sent_timestamp = Some(msg_timestamp);

        stream_state
            .wait_for_tick(start.elapsed(), current_timestamp)
            .await;
    }
}

pub struct FixedRateStreamState {
    stream_id: StreamId,
    time_step: AtomicU64,
    frequency: AtomicU64,
    is_scrubbed: AtomicBool,
    current_tick: AtomicI64,
    pub(crate) playing_cell: PlayingCell,
}

impl FixedRateStreamState {
    pub(crate) fn new(
        stream_id: StreamId,
        time_step: Duration,
        current_tick: Timestamp,
        frequency: u64,
    ) -> FixedRateStreamState {
        FixedRateStreamState {
            stream_id,
            time_step: AtomicU64::new(time_step.as_nanos() as u64),
            is_scrubbed: AtomicBool::new(false),
            current_tick: AtomicI64::new(current_tick.0),
            playing_cell: PlayingCell::new(true),
            frequency: AtomicU64::new(frequency),
        }
    }

    pub(crate) fn is_scrubbed(&self) -> bool {
        self.is_scrubbed.swap(false, atomic::Ordering::Relaxed)
    }

    fn set_timestamp(&self, timestamp: Timestamp) {
        self.is_scrubbed.store(true, atomic::Ordering::SeqCst);
        self.current_tick
            .store(timestamp.0, atomic::Ordering::SeqCst);
        self.playing_cell.wait_cell.wake_all();
    }

    fn set_frequency(&self, frequency: u64) {
        self.frequency.store(frequency, atomic::Ordering::SeqCst);
    }

    fn time_step(&self) -> Duration {
        Duration::from_nanos(self.time_step.load(atomic::Ordering::Relaxed))
    }

    pub(crate) fn sleep_time(&self) -> Duration {
        let freq = self.frequency.load(atomic::Ordering::Relaxed).max(1);
        Duration::from_micros(1_000_000 / freq)
    }

    pub(crate) fn current_timestamp(&self) -> Timestamp {
        Timestamp(self.current_tick.load(atomic::Ordering::Relaxed))
    }

    pub(crate) fn try_increment_tick(&self, last_timestamp: Timestamp) {
        let time_step = self.time_step();
        let _ = self.current_tick.compare_exchange(
            last_timestamp.0,
            (last_timestamp + time_step).0,
            atomic::Ordering::Acquire,
            atomic::Ordering::Relaxed,
        );
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.playing_cell.is_playing()
    }

    fn set_playing(&self, playing: bool) {
        self.playing_cell.set_playing(playing)
    }

    async fn wait_for_playing(&self) -> bool {
        self.playing_cell
            .wait_cell
            .wait_for(|| self.is_playing() || self.is_scrubbed())
            .await
            .is_ok()
    }

    async fn wait_for_tick(&self, elapsed: Duration, last_timestamp: Timestamp) {
        let sleep_time = self.sleep_time().saturating_sub(elapsed);
        futures_lite::future::race(
            async {
                self.playing_cell.wait_for_change().await;
            },
            stellarator::sleep(sleep_time),
        )
        .await;
        self.try_increment_tick(last_timestamp);
    }
}

#[cfg(not(target_family = "wasm"))]
fn handle_unicast_stream(addr: SocketAddr, stream: Stream, db: Arc<DB>) {
    stellarator::struc_con::stellar(move || async move {
        info!("UDP unicasting to {}", addr);
        let mut socket = UdpSocket::ephemeral()?;
        socket.connect(addr);
        let (_, tx) = socket.split();
        let tx = Arc::new(Mutex::new(PacketSink::new(tx)));
        handle_stream(tx.clone(), stream.clone(), db.clone(), 0)
            .await
            .unwrap();
        Ok::<_, Error>(())
    });
}

fn handle_stream<A: AsyncWrite + 'static>(
    tx: Arc<Mutex<PacketSink<A>>>,
    stream: Stream,
    db: Arc<DB>,
    req_id: RequestId,
) -> stellarator::JoinHandle<()> {
    match stream.behavior {
        StreamBehavior::RealTime => stellarator::spawn(async move {
            match handle_real_time_stream(tx, req_id, db).await {
                Ok(_) => {}
                Err(err) if err.is_stream_closed() => {}
                Err(err) => {
                    warn!(?err, "error streaming data");
                }
            }
        }),
        StreamBehavior::FixedRate(fixed_rate) => {
            let state = Arc::new(FixedRateStreamState::new(
                stream.id,
                Duration::from_nanos(fixed_rate.timestep),
                match fixed_rate.initial_timestamp {
                    InitialTimestamp::Earliest => db.earliest_timestamp.latest(),
                    InitialTimestamp::Latest => db.last_updated.latest(),
                    InitialTimestamp::Manual(timestamp) => timestamp,
                },
                fixed_rate.frequency,
            ));
            debug!(stream.id = ?stream.id, "inserting stream");
            db.with_state_mut(|s| s.streams.insert(stream.id, state.clone()));
            stellarator::spawn(async move {
                let stream_id = stream.id;
                let res = handle_fixed_stream(tx, req_id, state.clone(), db.clone()).await;
                db.with_state_mut(|s| {
                    if s.streams
                        .get(&stream_id)
                        .is_some_and(|existing| Arc::ptr_eq(existing, &state))
                    {
                        s.streams.remove(&stream_id);
                    }
                });
                match res {
                    Ok(_) => {}
                    Err(err) if err.is_stream_closed() => {}
                    Err(err) => {
                        warn!(?err, "error streaming data");
                    }
                }
            })
        }
    }
}

async fn handle_real_time_stream<A: AsyncWrite + 'static>(
    sink: Arc<Mutex<PacketSink<A>>>,
    req_id: RequestId,
    db: Arc<DB>,
) -> Result<(), Error> {
    let mut visited_ids = HashSet::new();
    let mut _tasks: Vec<stellarator::JoinHandleDropGuard<Result<(), Error>>> = Vec::new();
    loop {
        db.with_state(|state| {
            DBVisitor.visit(&state.components, |component| {
                if visited_ids.contains(&component.component_id)
                    || state.is_component_hidden(&component.component_id)
                {
                    return Ok(());
                }
                visited_ids.insert(component.component_id);
                let sink = sink.clone();
                let component = component.clone();
                let metadata = state
                    .get_component_metadata(component.component_id)
                    .cloned();
                _tasks.push(
                    stellarator::spawn(handle_real_time_component(
                        sink, component, metadata, req_id,
                    ))
                    .drop_guard(),
                );
                Ok(())
            })
        })?;
        db.vtable_gen.wait().await;
    }
}

/// Streams one component's samples, preceded by its metadata so a peer that
/// joined before the component existed can name it.
async fn handle_real_time_component<A: AsyncWrite>(
    stream: Arc<Mutex<PacketSink<A>>>,
    component: Component,
    metadata: Option<ComponentMetadata>,
    req_id: RequestId,
) -> Result<(), Error> {
    let timestamp_loc = raw_table(0, size_of::<Timestamp>() as u32);
    let prim_type = component.schema.prim_type;
    let vtable = vtable([raw_field(
        (prim_type.padding(8) + size_of::<Timestamp>()) as u32,
        component.schema.size() as u32,
        timestamp(timestamp_loc, component.as_vtable_op()),
    )]);
    let waiter = component.time_series.waiter();
    let vtable_id = metor_proto::types::table_id(&vtable);
    {
        let stream = stream.lock().await;
        if let Some(metadata) = metadata {
            stream
                .send(SetComponentMetadata(metadata).with_request_id(req_id))
                .await
                .0?;
        }
        stream
            .send(
                VTableMsg {
                    id: vtable_id,
                    vtable,
                }
                .with_request_id(req_id),
            )
            .await
            .0?;
    }

    let mut table = LenPacket::table(vtable_id, 2048 - 16);
    loop {
        let _ = waiter.wait().await;
        let Some(latest) = component.time_series.latest() else {
            continue;
        };
        table.push_aligned(latest.timestamp());
        table.pad_for_type(prim_type);
        table.extend_from_slice(latest.data());
        {
            let stream = stream.lock().await;
            if let Err(err) = rent!(stream.send(table.with_request_id(req_id)).await, table) {
                debug!(%err, "error sending table");
                if Error::from(err).is_stream_closed() {
                    return Ok(());
                }
            }
        }
        table.clear();
    }
}

async fn handle_fixed_stream<A: AsyncWrite>(
    stream: Arc<Mutex<PacketSink<A>>>,
    req_id: RequestId,
    state: Arc<FixedRateStreamState>,
    db: Arc<DB>,
) -> Result<(), Error> {
    let mut current_vtable_gen = db.vtable_gen.latest();
    let mut last_fields: Vec<ComponentId> = Vec::new();
    let mut vtable_sent = false;
    let id: PacketId = state.stream_id.to_le_bytes();
    let mut table = LenPacket::table(id, 2048 - 16);
    let mut components = db.with_state(|state| state.fixed_rate_components());
    loop {
        if !state.wait_for_playing().await {
            return Ok(());
        }
        let start = Instant::now();
        let current_timestamp = state.current_timestamp();
        let vtable_gen = db.vtable_gen.latest();
        let mut needs_vtable = !vtable_sent;
        if vtable_gen != current_vtable_gen {
            components = db.with_state(|state| state.fixed_rate_components());
            current_vtable_gen = vtable_gen;
            needs_vtable = true;
        }
        table.clear();
        // Build the table and vtable layout from the exact same component
        // snapshot so a newly populated component can never desync them.
        let (vtable, field_ids) =
            DBVisitor.populate_table_and_vtable(&components, &mut table, current_timestamp);
        if needs_vtable || field_ids != last_fields {
            let stream = stream.lock().await;
            let msg = VTableMsg { id, vtable };
            stream.send(msg.with_request_id(req_id)).await.0?;
            last_fields = field_ids;
            vtable_sent = true;
        }
        {
            let stream = stream.lock().await;
            stream
                .send(
                    StreamTimestamp {
                        timestamp: current_timestamp,
                        stream_id: state.stream_id,
                    }
                    .with_request_id(req_id),
                )
                .await
                .0?;
            rent!(stream.send(table.with_request_id(req_id)).await, table)?;
        }
        state
            .wait_for_tick(start.elapsed(), current_timestamp)
            .await;
    }
}

struct DBVisitor;

impl DBVisitor {
    fn populate_table_and_vtable(
        &self,
        components: &HashMap<ComponentId, Component>,
        table: &mut LenPacket,
        timestamp: Timestamp,
    ) -> (VTable, Vec<ComponentId>) {
        let mut fields = Vec::new();
        let mut field_ids = Vec::new();
        let mut offset = 0usize;
        for entity in components.values() {
            let Some(start_timestamp) = entity.time_series.start_timestamp() else {
                continue;
            };
            let tick = start_timestamp.max(timestamp);
            let Some(nearest) = entity.time_series.binary_search_nearest(tick, true) else {
                continue;
            };
            offset += PrimType::U64.padding(offset);
            let op =
                builder::timestamp(builder::raw_table(offset as u32, 8), entity.as_vtable_op());
            offset += size_of::<Timestamp>();
            offset += entity.schema.prim_type.padding(offset);
            let len = entity.schema.size();
            fields.push(raw_field(offset as u32, len as u32, op));
            offset += len;

            table.push_aligned(nearest.timestamp());
            table.pad_for_type(entity.schema.prim_type);
            table.extend_from_slice(nearest.data());
            field_ids.push(entity.component_id);
        }
        (vtable(fields), field_ids)
    }

    fn visit(
        &self,
        components: &HashMap<ComponentId, Component>,
        mut f: impl for<'a> FnMut(&'a Component) -> Result<(), Error>,
    ) -> Result<(), Error> {
        components
            .iter()
            .try_for_each(|(_, component)| f(component))
    }
}

pub struct PlayingCell {
    is_playing: AtomicBool,
    pub(crate) wait_cell: WaitQueue,
}

impl PlayingCell {
    pub(crate) fn new(is_playing: bool) -> Self {
        Self {
            is_playing: AtomicBool::new(is_playing),
            wait_cell: WaitQueue::new(),
        }
    }

    pub fn set_playing(&self, playing: bool) {
        self.is_playing.store(playing, atomic::Ordering::SeqCst);
        self.wait_cell.wake_all();
    }

    fn is_playing(&self) -> bool {
        self.is_playing.load(atomic::Ordering::Relaxed)
    }

    pub async fn wait(&self) -> bool {
        self.wait_cell.wait_for(|| self.is_playing()).await.is_ok()
    }

    pub(crate) async fn wait_for_change(&self) {
        let _ = self.wait_cell.wait().await;
    }
}
