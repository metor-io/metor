use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};

use metor_proto::types::{IntoLenPacket, Msg, OwnedPacket};
use metor_proto_stellar::Client;
use metor_proto_wkt::{
    DbInfoResp, DumpSchema, DumpSchemaResp, ErrorResponse, FEATURE_RANGE_FETCH,
    FEATURE_UNSEALED_HEAD, FetchNode, FetchNodeDone, GetDbInfo, GetNodeManifest, GetTimeSeries,
    InstanceId, NODE_PROTOCOL_VERSION, NodeAck, NodeChunk, NodeManifestResp, NodeManifestRespV7,
    OfferNode, OfferNodeResp, PushNodeDone,
};
use stellarator::sync::{Mutex, MutexGuard};
use tracing::warn;

use crate::seal::SealRecord;

use super::{
    BoxFuture, CHUNK_BYTES, Listing, NodeKey, NodeStaging, NodeStore, SealedChunk, SealedNode,
    SeriesReply, StoreError,
};

/// Most range fetches one batch pipelines; also the request ids it uses.
pub const MAX_BATCH: usize = 64;

/// Longest a batch waits on the peer between sends or replies, so a wedged
/// peer fails the batch and the next one redials instead of parking every
/// waiting read. Reset per reply rather than spanning the batch: a batch of
/// full pages on a slow link takes as long as its bytes take, and a bound
/// on the whole would fail it every time, never converging.
const REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a peer found unable to answer range fetches is believed: past
/// this the range connection is redialed and the peer asked again, so one
/// upgraded in place is noticed without restarting.
const REPROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// This store owns its connection outright, so bulk streams can use a
/// fixed request id without colliding with anyone.
const BULK_REQ_ID: u8 = 251;

/// Timeout for connecting and completing the initial peer handshake.
pub(crate) const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Races `fut` against `timeout`, returning `ErrorKind::TimedOut` if the deadline elapses.
pub(crate) async fn bounded<T>(
    timeout: std::time::Duration,
    fut: impl Future<Output = T>,
) -> Result<T, std::io::Error> {
    futures_lite::future::or(async { Ok(fut.await) }, async {
        stellarator::sleep(timeout).await;
        Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
    })
    .await
}

/// [`NodeStore`] backed by a peer metor-db over the wire protocol
/// (`GetNodeManifest`/`FetchNode`/`OfferNode`…). Maintains one dedicated
/// TCP connection, separate from any live-telemetry subscription, so bulk
/// node transfer never head-of-line-blocks streaming. The connection is
/// dialed lazily, handshaken via [`GetDbInfo`] (mandatory — older servers
/// record unknown requests as telemetry), and redialed after any
/// transport error.
pub struct PeerStore {
    addr: SocketAddr,
    /// The database this store must be talking to, when the caller knows
    /// it (see [`crate::remote::RemoteDb::expect_instance`]); any other
    /// answer at `addr` is refused rather than fetched from or listed.
    expected: Option<InstanceId>,
    client: Mutex<Option<Client>>,
    /// A second connection, for range fetches only. Bulk transfers hold
    /// [`Self::client`] for a whole node, which can take seconds; a scrub's
    /// point reads must not queue behind one. Requests on it are pipelined
    /// in batches (see [`NodeStore::time_series`]).
    ranges: Mutex<Option<RangeConn>>,
    /// Whether the peer [`Self::client`] last dialed reports its unsealed
    /// head in manifest replies. Only read under that connection's lock.
    heads: AtomicBool,
}

/// The range-fetch connection, and whether the peer at its far end
/// answers range fetches at all.
struct RangeConn {
    client: Client,
    supported: bool,
    probed: std::time::Instant,
}

impl std::fmt::Debug for PeerStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerStore")
            .field("addr", &self.addr)
            .field("expected", &self.expected)
            .finish_non_exhaustive()
    }
}

impl PeerStore {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            expected: None,
            client: Mutex::new(None),
            ranges: Mutex::new(None),
            heads: AtomicBool::new(false),
        }
    }

    /// Refuse to talk to any database at `addr` but `id`.
    pub fn expect_instance(mut self, id: Option<InstanceId>) -> Self {
        self.expected = id;
        self
    }

    async fn lock_connected(&self) -> Result<(MutexGuard<'_, Option<Client>>, Client), StoreError> {
        let mut guard = self.client.lock().await;
        let client = match guard.take() {
            Some(client) => client,
            None => {
                let (client, info) = self.dial().await?;
                let heads =
                    info.protocol_version >= 8 && info.features & FEATURE_UNSEALED_HEAD != 0;
                self.heads.store(heads, Ordering::Relaxed);
                client
            }
        };
        // Taking `client` out of `guard` guarantees cancellation safety: if
        // the caller drops the future mid-request, `guard` stays `None` and
        // the next call redials instead of reading stale bytes from the socket.
        Ok((guard, client))
    }

    /// Connect and handshake. Bounded like `remote::db::handshake_request`:
    /// old-protocol peers record unknown requests as telemetry and never
    /// reply, which would otherwise park this future while it holds a
    /// connection mutex — wedging every store consumer forever.
    async fn dial(&self) -> Result<(Client, DbInfoResp), StoreError> {
        let mut client = bounded(HANDSHAKE_TIMEOUT, Client::connect(self.addr))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
        let info: DbInfoResp = bounded(HANDSHAKE_TIMEOUT, client.request(&GetDbInfo))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
        if let Some(expected) = self.expected
            && info.instance_id != Some(expected)
        {
            return Err(StoreError::Unavailable(format!(
                "{} is no longer database {expected}",
                self.addr
            )));
        }
        if info.protocol_version > NODE_PROTOCOL_VERSION {
            warn!(
                peer = info.protocol_version,
                ours = NODE_PROTOCOL_VERSION,
                "peer speaks a newer node protocol"
            );
        }
        Ok((client, info))
    }

    /// Send `requests` down the range connection back to back, then read
    /// their replies, matched by request id. One round trip for the batch,
    /// however many it holds.
    async fn pipeline(
        client: &mut Client,
        requests: &[GetTimeSeries],
    ) -> Result<Vec<Result<SeriesReply, StoreError>>, StoreError> {
        for (i, request) in requests.iter().enumerate() {
            let id = (i + 1) as u8;
            bounded(REPLY_TIMEOUT, client.send(request.with_request_id(id)))
                .await
                .map_err(unavailable)?
                .0
                .map_err(unavailable)?;
        }
        let mut replies: Vec<Option<Result<SeriesReply, StoreError>>> =
            (0..requests.len()).map(|_| None).collect();
        let mut pending = requests.len();
        while pending > 0 {
            // Each reply keeps its buffer, so none is reused; the length
            // the peer declares is checked before the buffer grows to it.
            let pkt = bounded(
                REPLY_TIMEOUT,
                client
                    .rx
                    .next_grow_max(vec![0u8; 1024], crate::series::SERIES_BUDGET),
            )
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
            let Some(slot) = (pkt.req_id() as usize)
                .checked_sub(1)
                .and_then(|i| replies.get_mut(i))
                .filter(|slot| slot.is_none())
            else {
                continue;
            };
            *slot = Some(match pkt {
                OwnedPacket::TimeSeries(series) => Ok(series),
                OwnedPacket::Msg(m) if m.id == ErrorResponse::ID => {
                    match m.parse::<ErrorResponse>() {
                        Ok(err) => Err(StoreError::Other(err.description)),
                        Err(err) => Err(StoreError::Other(err.to_string())),
                    }
                }
                _ => Err(StoreError::Other(
                    "unexpected reply to a range fetch".into(),
                )),
            });
            pending -= 1;
        }
        Ok(replies
            .into_iter()
            .map(|r| r.expect("every reply arrived"))
            .collect())
    }
}

fn unavailable(err: impl std::fmt::Display) -> StoreError {
    StoreError::Unavailable(err.to_string())
}

/// Map a request error: a server-side [`ErrorResponse`] leaves the
/// connection healthy (so `client` is returned to `guard`); anything else
/// drops the connection so the next call redials.
fn finish_request<T>(
    guard: &mut Option<Client>,
    client: Client,
    res: Result<Result<T, metor_proto_stellar::Error>, std::io::Error>,
) -> Result<T, StoreError> {
    match res {
        Ok(Ok(val)) => {
            *guard = Some(client);
            Ok(val)
        }
        Ok(Err(metor_proto_stellar::Error::Response(resp))) => {
            *guard = Some(client);
            Err(StoreError::Other(resp.description))
        }
        Ok(Err(err)) => Err(unavailable(err)),
        Err(timeout) => Err(unavailable(timeout)),
    }
}

impl PeerStore {
    /// Returns a snapshot of every component schema advertised by the peer.
    pub async fn dump_schema(&self) -> Result<DumpSchemaResp, StoreError> {
        let (mut guard, mut client) = self.lock_connected().await?;
        let res = bounded(REPLY_TIMEOUT, client.request(&DumpSchema)).await;
        finish_request(&mut guard, client, res)
    }
}

#[cfg(test)]
impl PeerStore {
    /// Make the range connection believe its peer can't answer range
    /// fetches, as of `ago`.
    pub(crate) async fn pretend_unsupported(&self, ago: std::time::Duration) {
        if let Some(conn) = self.ranges.lock().await.as_mut() {
            conn.supported = false;
            conn.probed = std::time::Instant::now() - ago;
        }
    }
}

impl NodeStore for PeerStore {
    fn put<'a>(
        &'a self,
        key: NodeKey<'a>,
        node: SealedNode<'a>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let (mut guard, mut client) = self.lock_connected().await?;
            let offer = OfferNode {
                component_id: key.component_id,
                component_name: key.component_name.to_string(),
                schema: key.schema.clone(),
                seal: node.seal,
            };
            let resp: OfferNodeResp = match bounded(REPLY_TIMEOUT, client.request(&offer)).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(metor_proto_stellar::Error::Response(resp))) => {
                    *guard = Some(client);
                    return Err(StoreError::Other(resp.description));
                }
                Ok(Err(err)) => return Err(unavailable(err)),
                Err(timeout) => return Err(unavailable(timeout)),
            };
            if resp.already_have {
                *guard = Some(client);
                return Ok(());
            }
            if !resp.accept {
                *guard = Some(client);
                return Err(StoreError::Other("peer rejected the offer".to_string()));
            }
            for chunk in node.chunks(CHUNK_BYTES) {
                let msg = NodeChunk {
                    component_id: key.component_id,
                    start_ts: key.start_ts,
                    file: chunk.file,
                    offset: chunk.offset,
                    payload: chunk.bytes.to_vec(),
                };
                match bounded(
                    REPLY_TIMEOUT,
                    client.send((&msg).with_request_id(BULK_REQ_ID)),
                )
                .await
                {
                    Ok((Ok(()), _)) => {}
                    Ok((Err(err), _)) => return Err(unavailable(err)),
                    Err(timeout) => return Err(unavailable(timeout)),
                }
            }
            let done = PushNodeDone {
                component_id: key.component_id,
                start_ts: key.start_ts,
                checksum: key.checksum,
            };
            let res = bounded(REPLY_TIMEOUT, client.request(&done)).await;
            let ack: NodeAck = finish_request(&mut guard, client, res)?;
            if ack.durable {
                Ok(())
            } else {
                Err(StoreError::Other(
                    "peer failed to persist the node".to_string(),
                ))
            }
        })
    }

    fn get<'a>(
        &'a self,
        key: NodeKey<'a>,
        dst: &'a mut NodeStaging,
    ) -> BoxFuture<'a, Result<SealRecord, StoreError>> {
        Box::pin(async move {
            let (mut guard, mut client) = self.lock_connected().await?;
            let req = FetchNode {
                component_id: key.component_id,
                start_ts: key.start_ts,
                chunk_bytes: CHUNK_BYTES as u32,
            };
            match bounded(
                REPLY_TIMEOUT,
                client.send((&req).with_request_id(BULK_REQ_ID)),
            )
            .await
            {
                Ok((Ok(()), _)) => {}
                Ok((Err(err), _)) => return Err(unavailable(err)),
                Err(timeout) => return Err(unavailable(timeout)),
            }
            let mut buf = vec![0u8; CHUNK_BYTES + 1024];
            loop {
                let pkt = match bounded(
                    REPLY_TIMEOUT,
                    client.rx.next_grow_max(buf, crate::MAX_PACKET_LEN),
                )
                .await
                {
                    Ok(Ok(pkt)) => pkt,
                    Ok(Err(err)) => return Err(unavailable(err)),
                    Err(timeout) => return Err(unavailable(timeout)),
                };
                let mut finished: Option<SealRecord> = None;
                match &pkt {
                    OwnedPacket::Msg(m) if m.id == NodeChunk::ID => {
                        let chunk: NodeChunk = match m.parse() {
                            Ok(chunk) => chunk,
                            Err(err) => return Err(unavailable(err)),
                        };
                        if chunk.component_id != key.component_id || chunk.start_ts != key.start_ts
                        {
                            return Err(StoreError::Other("unexpected node chunk".to_string()));
                        }
                        if let Err(err) = dst.append(&SealedChunk {
                            file: chunk.file,
                            offset: chunk.offset,
                            bytes: &chunk.payload,
                        }) {
                            // The stream is mid-flight; drop the connection rather than resync.
                            return Err(StoreError::Other(err.to_string()));
                        }
                    }
                    OwnedPacket::Msg(m) if m.id == FetchNodeDone::ID => {
                        let done: FetchNodeDone = match m.parse() {
                            Ok(done) => done,
                            Err(err) => return Err(unavailable(err)),
                        };
                        finished = Some(done.seal);
                    }
                    OwnedPacket::Msg(m) if m.id == ErrorResponse::ID => {
                        let err = match m.parse::<ErrorResponse>() {
                            Ok(resp)
                                if resp.description.contains("out of bounds")
                                    || resp.description.contains("not found") =>
                            {
                                StoreError::NotFound
                            }
                            Ok(resp) => StoreError::Other(resp.description),
                            Err(err) => return Err(unavailable(err)),
                        };
                        *guard = Some(client);
                        return Err(err);
                    }
                    _ => {}
                }
                buf = pkt.into_buf().into_inner();
                if let Some(seal) = finished {
                    *guard = Some(client);
                    return Ok(seal);
                }
            }
        })
    }

    fn list<'a>(
        &'a self,
        component_id: metor_proto::types::ComponentId,
        component_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<SealRecord>, StoreError>> {
        Box::pin(async move { Ok(self.listing(component_id, component_name).await?.nodes) })
    }

    /// One `GetNodeManifest`, read in the layout the peer's version sends.
    fn listing<'a>(
        &'a self,
        component_id: metor_proto::types::ComponentId,
        _component_name: &'a str,
    ) -> BoxFuture<'a, Result<Listing, StoreError>> {
        Box::pin(async move {
            let (mut guard, mut client) = self.lock_connected().await?;
            let request = GetNodeManifest { component_id };
            let res = if self.heads.load(Ordering::Relaxed) {
                bounded(REPLY_TIMEOUT, client.request(&request))
                    .await
                    .map(|r| {
                        r.map(|r: NodeManifestResp| Listing {
                            nodes: r.nodes,
                            head: r.head,
                        })
                    })
            } else {
                // The request is the same; only the reply's layout differs.
                bounded(REPLY_TIMEOUT, async {
                    client.send((&request).with_request_id(1)).await.0?;
                    client.recv(1).await.map(|r: NodeManifestRespV7| Listing {
                        nodes: r.nodes,
                        head: None,
                    })
                })
                .await
            };
            finish_request(&mut guard, client, res)
        })
    }

    /// Pipelined on the range connection, at most [`MAX_BATCH`] at a time:
    /// the server answers a connection's requests in order and each reply
    /// is small, so a batch costs one round trip. A transport error, or
    /// [`REPLY_TIMEOUT`] without progress, fails the batch and drops the
    /// connection. A peer that could not answer range fetches is asked
    /// again after [`REPROBE_INTERVAL`].
    fn time_series<'a>(
        &'a self,
        requests: &'a [GetTimeSeries],
    ) -> BoxFuture<'a, Result<Vec<Result<SeriesReply, StoreError>>, StoreError>> {
        Box::pin(async move {
            if requests.len() > MAX_BATCH {
                return Err(StoreError::Other(format!(
                    "a batch holds at most {MAX_BATCH} range fetches"
                )));
            }
            let mut guard = self.ranges.lock().await;
            if guard
                .as_ref()
                .is_some_and(|conn| !conn.supported && conn.probed.elapsed() >= REPROBE_INTERVAL)
            {
                *guard = None;
            }
            let mut conn = match guard.take() {
                Some(conn) => conn,
                None => {
                    let (client, info) = self.dial().await?;
                    let supported =
                        info.protocol_version >= 7 && info.features & FEATURE_RANGE_FETCH != 0;
                    RangeConn {
                        client,
                        supported,
                        probed: std::time::Instant::now(),
                    }
                }
            };
            if !conn.supported {
                *guard = Some(conn);
                return Err(StoreError::Unsupported);
            }
            // `conn` is taken out of `guard` during pipelining so cancelling
            // this future drops the socket instead of leaving unread replies.
            match Self::pipeline(&mut conn.client, requests).await {
                Ok(replies) => {
                    *guard = Some(conn);
                    Ok(replies)
                }
                Err(err) => Err(err),
            }
        })
    }

    fn contains<'a>(&'a self, key: NodeKey<'a>) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let nodes = self.list(key.component_id, key.component_name).await?;
            Ok(nodes
                .iter()
                .any(|s| s.start_ts == key.start_ts && s.checksum == key.checksum))
        })
    }
}
