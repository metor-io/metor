use std::{
    fmt::Debug,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
};

use metor_proto::{buf::UmbraBuf, types::Timestamp};
use metor_proto_wkt::MsgMetadata;
use stellarator::sync::WaitQueue;
use tracing::warn;
use zerocopy::{FromBytes, IntoBytes};

use crate::{
    Background, Error, MetadataExt,
    append_log::{AppendLog, AppendLogWriter},
    arc_ring::{AtomicNode, AtomicStack, AtomicStackIter},
    background::{Pending, Persister},
    disruptor::{ArcAtomic, Disruptor, Reader},
};

struct MsgLogPersistence {
    reader: Reader,
    writer: Option<MsgLogNodeWriter>,
}

#[derive(Clone)]
pub struct MsgLog {
    pub list: Arc<AtomicStack<MsgLogNode>>,
    path: PathBuf,
    data_waker: Arc<WaitQueue>,
    /// Woken once accepted messages are in `list`.
    stored_waker: Arc<WaitQueue>,
    metadata: Option<MsgMetadata>,
    wal: Disruptor,
    pending: Arc<Mutex<MsgLogPersistence>>,
    /// Whether the WAL is queued for the persist thread.
    pub(crate) queued: Arc<AtomicBool>,
    persister: Persister,
}

#[derive(Clone)]
pub struct MsgLogNode {
    pub timestamps: AppendLog<()>,
    pub bufs: BufLog,
}

pub struct MsgLogNodeWriter {
    timestamps: AppendLogWriter<()>,
    bufs: BufLogWriter,
}

impl Debug for MsgLogNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MsgLogNode").finish()
    }
}

impl MsgLogNode {
    pub fn create(path: impl AsRef<Path>) -> Result<(Self, MsgLogNodeWriter), Error> {
        Self::create_for(path, 0)
    }

    pub(crate) fn create_for(
        path: impl AsRef<Path>,
        min_data_bytes: usize,
    ) -> Result<(Self, MsgLogNodeWriter), Error> {
        let path = path.as_ref();
        crate::fs::create_dir_all(path)?;
        let timestamps = AppendLogWriter::create(path.join("timestamps"), ())?;
        let offsets = AppendLogWriter::create(path.join("offsets"), ())?;
        let data_log = if min_data_bytes == 0 {
            AppendLogWriter::create(path.join("data_log"), ())?
        } else {
            #[cfg(not(target_family = "wasm"))]
            const DEFAULT_DATA_SIZE: u64 = 1024 * 1024 * 1024 * 8;
            #[cfg(target_family = "wasm")]
            const DEFAULT_DATA_SIZE: u64 = 64 * 1024;
            let size = DEFAULT_DATA_SIZE.max((min_data_bytes as u64).saturating_add(64));
            AppendLogWriter::with_size(size, path.join("data_log"), ())?
        };
        let node = Self {
            timestamps: timestamps.log(),
            bufs: BufLog {
                offsets: offsets.log(),
                data_log: data_log.log(),
            },
        };
        let writer = MsgLogNodeWriter {
            timestamps,
            bufs: BufLogWriter { offsets, data_log },
        };
        Ok((node, writer))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let timestamps = AppendLog::open(path.join("timestamps"))?;
        let offsets = AppendLog::open(path.join("offsets"))?;
        let data_log = AppendLog::open(path.join("data_log"))?;
        let node = Self {
            timestamps,
            bufs: BufLog { offsets, data_log },
        };
        Ok(node)
    }

    pub(crate) fn open_writable(path: impl AsRef<Path>) -> Result<(Self, MsgLogNodeWriter), Error> {
        let path = path.as_ref();
        let timestamps = AppendLogWriter::open(path.join("timestamps"))?;
        let offsets = AppendLogWriter::open(path.join("offsets"))?;
        let data_log = AppendLogWriter::open(path.join("data_log"))?;
        let node = Self {
            timestamps: timestamps.log(),
            bufs: BufLog {
                offsets: offsets.log(),
                data_log: data_log.log(),
            },
        };
        let writer = MsgLogNodeWriter {
            timestamps,
            bufs: BufLogWriter { offsets, data_log },
        };
        Ok((node, writer))
    }

    pub fn timestamps(&self) -> &[Timestamp] {
        <[Timestamp]>::ref_from_bytes(self.timestamps.data()).expect("timestamps mmap unaligned")
    }

    pub fn msg_count(&self) -> usize {
        self.timestamps.len() as usize / size_of::<Timestamp>()
    }
}

impl MsgLogNodeWriter {
    pub fn push(&mut self, timestamp: Timestamp, msg: &[u8]) -> Result<(), Error> {
        // Pre-check timestamp capacity before mutating `bufs` so a full node
        // triggers clean rollover without leaving a partial message behind.
        if self.timestamps.len() as usize + size_of::<Timestamp>() > self.timestamps.capacity() {
            return Err(Error::MapOverflow);
        }

        // Insert message into buffer log before committing the timestamp so
        // concurrent readers never observe a timestamp without its payload.
        self.bufs.insert_msg(msg)?;
        self.timestamps.write(&timestamp.to_le_bytes())?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct BufLog {
    pub(crate) offsets: AppendLog<()>,
    pub(crate) data_log: AppendLog<()>,
}

struct BufLogWriter {
    offsets: AppendLogWriter<()>,
    data_log: AppendLogWriter<()>,
}

impl BufLog {
    pub fn bufs(&self) -> &[UmbraBuf] {
        <[UmbraBuf]>::ref_from_bytes(self.offsets.data()).expect("offsets buf invalid")
    }

    pub fn get_msg(&self, index: usize) -> Option<&[u8]> {
        let buf = self.bufs().get(index)?;
        let data = match buf.len as usize {
            len @ ..=12 => unsafe { &buf.data.inline[..len] },
            len => {
                let offset = unsafe { buf.data.offset.offset } as usize;
                self.data_log.get(offset..offset + len)?
            }
        };
        Some(data)
    }
}

impl BufLogWriter {
    fn insert_msg(&mut self, msg: &[u8]) -> Result<(), Error> {
        let len = u32::try_from(msg.len()).map_err(|_| Error::MapOverflow)?;
        if self.offsets.len() as usize + size_of::<UmbraBuf>() > self.offsets.capacity() {
            return Err(Error::MapOverflow);
        }
        let buf = if len > 12 {
            // `UmbraBuf` stores a `u32` byte offset into `data_log`. Roll to a
            // new node rather than silently truncating past 4 GiB.
            let next_offset = self.data_log.len();
            if next_offset > u32::MAX as u64
                || (next_offset as usize)
                    .checked_add(msg.len())
                    .is_none_or(|end| end > self.data_log.capacity())
            {
                return Err(Error::MapOverflow);
            }
            let prefix = msg[..4].try_into().expect("trivial cast failed");
            let offset = self.data_log.write(msg)?;
            let offset = u32::try_from(offset).map_err(|_| Error::MapOverflow)?;
            UmbraBuf::with_offset(len, prefix, offset)
        } else {
            let mut inline = [0u8; 12];
            inline[..msg.len()].copy_from_slice(msg);
            UmbraBuf::with_inline(len, inline)
        };
        self.offsets.write(buf.as_bytes())?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct MsgRef {
    node: Arc<AtomicNode<MsgLogNode>>,
    timestamp: Timestamp,
    index: usize,
}

pub struct MsgLogNodeSlice {
    node: Arc<AtomicNode<MsgLogNode>>,
    range: std::ops::RangeInclusive<usize>,
}

impl MsgLogNodeSlice {
    pub fn timestamps(&self) -> &[Timestamp] {
        let timestamps = self.node.timestamps();
        let start = *self.range.start();
        let end = *self.range.end();
        if start > end || timestamps.is_empty() {
            return &[];
        }
        let end = end.min(timestamps.len() - 1);
        &timestamps[start..=end]
    }

    pub fn msgs(&self) -> impl Iterator<Item = (Timestamp, &[u8])> + '_ {
        let timestamps = self.node.timestamps();
        let start = *self.range.start();
        let end = *self.range.end();
        let iter_range = if start > end || timestamps.is_empty() {
            0..0
        } else {
            start..end.min(timestamps.len() - 1) + 1
        };

        iter_range.filter_map(move |i| {
            let timestamp = self.node.timestamps().get(i)?;
            let msg = self.node.bufs.get_msg(i)?;
            Some((*timestamp, msg))
        })
    }
}

pub struct MsgLogSlice {
    start: MsgRef,
    end: MsgRef,
}

impl MsgLogSlice {
    /// Per-node slices of the range, newest first. The node list's links
    /// only run newer → older, so iteration seeds from the range's newest
    /// node (`end`) and stops once the oldest (`start`) has been yielded —
    /// seeding from `start` can never reach the newer nodes that hold the
    /// rest of the range.
    pub fn as_iter(&self) -> impl Iterator<Item = MsgLogNodeSlice> + '_ {
        let iter: AtomicStackIter<MsgLogNode> =
            AtomicStackIter::new(ArcAtomic::from(self.end.node.clone()));
        let mut done = false;
        iter.map_while(move |node| {
            if done {
                return None;
            }
            let is_start = Arc::ptr_eq(&node, &self.start.node);
            done = is_start;
            let start = if is_start { self.start.index } else { 0 };
            let end = if Arc::ptr_eq(&node, &self.end.node) {
                self.end.index
            } else {
                node.msg_count().saturating_sub(1)
            };
            Some(MsgLogNodeSlice {
                range: start..=end,
                node,
            })
        })
    }

    pub fn len(&self) -> usize {
        self.as_iter().map(|node| node.timestamps().len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl MsgRef {
    pub fn timestamp(&self) -> Timestamp {
        self.timestamp
    }

    pub fn data(&self) -> Option<&[u8]> {
        self.node.bufs.get_msg(self.index)
    }
}

impl std::fmt::Debug for MsgLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MsgLog")
            .field("path", &self.path)
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl MsgLog {
    /// A new log, persisted by the db's [`Background`] threads.
    pub fn create(path: impl AsRef<Path>, background: &Background) -> Result<Self, Error> {
        Ok(Self::with_background(
            Arc::new(AtomicStack::new()),
            path.as_ref(),
            None,
            None,
            background,
        ))
    }

    pub fn open(path: impl AsRef<Path>, background: &Background) -> Result<Self, Error> {
        let path = path.as_ref();
        let list = Arc::new(AtomicStack::new());
        let metadata_path = path.join("metadata");
        let metadata = if crate::fs::path_exists(&metadata_path) {
            Some(MsgMetadata::read(metadata_path)?)
        } else {
            None
        };

        let dirs = crate::time_series::node_dirs_oldest_first(path)?;
        let last_idx = dirs.len().saturating_sub(1);
        let mut head_writer = None;
        for (i, node_path) in dirs.into_iter().enumerate() {
            if i == last_idx {
                match MsgLogNode::open_writable(&node_path) {
                    Ok((node, writer)) => {
                        list.push(node);
                        head_writer = Some(writer);
                    }
                    Err(e) => {
                        warn!(?node_path, ?e, "failed to open msg log node");
                    }
                }
            } else {
                match MsgLogNode::open(&node_path) {
                    Ok(node) => {
                        list.push(node);
                    }
                    Err(e) => {
                        warn!(?node_path, ?e, "failed to open msg log node");
                    }
                }
            }
        }

        Ok(Self::with_background(
            list,
            path,
            metadata,
            head_writer,
            background,
        ))
    }

    fn with_background(
        list: Arc<AtomicStack<MsgLogNode>>,
        path: &Path,
        metadata: Option<MsgMetadata>,
        writer: Option<MsgLogNodeWriter>,
        background: &Background,
    ) -> Self {
        let wal = Disruptor::new(1024 * 1024);
        let pending = Arc::new(Mutex::new(MsgLogPersistence {
            reader: wal.reader(),
            writer,
        }));
        Self {
            list,
            path: path.to_path_buf(),
            data_waker: Arc::new(WaitQueue::new()),
            stored_waker: Arc::new(WaitQueue::new()),
            metadata,
            wal,
            pending,
            queued: Default::default(),
            persister: background.persister.clone(),
        }
    }

    pub fn push(&self, timestamp: Timestamp, msg: &[u8]) -> Result<(), Error> {
        let grant_size = size_of::<Timestamp>() + size_of::<u32>() + msg.len();

        let Ok(mut grant) = self.wal.try_grant(grant_size) else {
            // WAL is full, could handle this differently (wait, error, etc.)
            return Err(Error::MapOverflow);
        };

        let mut offset = 0;

        // Write timestamp
        grant[offset..offset + size_of::<Timestamp>()].copy_from_slice(timestamp.as_bytes());
        offset += size_of::<Timestamp>();

        // Write message length
        let msg_len = u32::try_from(msg.len()).map_err(|_| Error::MapOverflow)?;
        grant[offset..offset + size_of::<u32>()].copy_from_slice(&msg_len.to_le_bytes());
        offset += size_of::<u32>();

        // Write message data
        grant[offset..offset + msg.len()].copy_from_slice(msg);

        drop(grant);
        self.data_waker.wake_all();
        if self
            .persister
            .queue(&self.queued, || Pending::MsgLog(self.clone()))
        {
            self.persister.wake();
        }
        Ok(())
    }

    pub fn get(&self, timestamp: Timestamp) -> Option<MsgRef> {
        for node in self.list.iter() {
            let timestamps = node.timestamps();
            let Ok(index) = timestamps.binary_search(&timestamp) else {
                continue;
            };
            if node.bufs.get_msg(index).is_none() {
                continue;
            }
            return Some(MsgRef {
                node,
                timestamp,
                index,
            });
        }
        None
    }

    pub fn binary_search_nearest(&self, timestamp: Timestamp, inclusive: bool) -> Option<MsgRef> {
        let head = self.list.head()?;
        Self::binary_search_nearest_from(head, timestamp, inclusive)
    }

    /// Nearest-sample search seeded from a captured `head`, so
    /// [`Self::get_range`] can run both endpoint searches over a single
    /// spine snapshot. See `TimeSeries::binary_search_nearest_from` for
    /// the two-snapshot race this avoids.
    fn binary_search_nearest_from(
        head: Arc<AtomicNode<MsgLogNode>>,
        timestamp: Timestamp,
        inclusive: bool,
    ) -> Option<MsgRef> {
        let mut prev_node: Option<MsgRef> = None;
        for node in AtomicStackIter::new(ArcAtomic::from(head)) {
            let timestamps = node.timestamps();
            let (Some(start), Some(end)) = (timestamps.first(), timestamps.last()) else {
                continue;
            };

            if timestamp.0 > end.0 {
                if let Some(prev) = &prev_node
                    && prev.timestamp.0.abs_diff(timestamp.0) < end.0.abs_diff(timestamp.0)
                {
                    return prev_node;
                }
                let index = timestamps.len() - 1;
                return Some(MsgRef {
                    timestamp: *end,
                    index,
                    node,
                });
            }
            if timestamp.0 < start.0 {
                prev_node = Some(MsgRef {
                    timestamp: *start,
                    index: 0,
                    node,
                });
                continue;
            }
            let index = if inclusive {
                timestamps
                    .partition_point(|t| t.0 <= timestamp.0)
                    .saturating_sub(1)
            } else {
                timestamps.partition_point(|t| t.0 < timestamp.0)
            };
            let timestamp = timestamps[index];
            return Some(MsgRef {
                timestamp,
                node,
                index,
            });
        }

        prev_node
    }

    pub fn get_nearest(&self, timestamp: Timestamp) -> Option<MsgRef> {
        self.binary_search_nearest(timestamp, true)
    }

    pub fn get_range(&self, range: Range<Timestamp>) -> Option<MsgLogSlice> {
        // Capture `head` once so both endpoint searches run over one spine.
        let head = self.list.head()?;
        let start = Self::first_at_or_after(head.clone(), range.start)?;
        let end = Self::last_at_or_before(head, range.end)?;
        // By place and not by time: clients stamp messages themselves, so the
        // last of a range can be older than its first.
        let in_order = match Arc::ptr_eq(&start.node, &end.node) {
            true => start.index <= end.index,
            false => AtomicStackIter::new(ArcAtomic::from(end.node.clone()))
                .any(|older| Arc::ptr_eq(&older, &start.node)),
        };
        in_order.then_some(MsgLogSlice { start, end })
    }

    fn first_at_or_after(
        head: Arc<AtomicNode<MsgLogNode>>,
        timestamp: Timestamp,
    ) -> Option<MsgRef> {
        let mut found = None;
        for node in AtomicStackIter::new(ArcAtomic::from(head)) {
            let timestamps = node.timestamps();
            let Some(last) = timestamps.last() else {
                continue;
            };
            if last.0 < timestamp.0 {
                break;
            }
            let index = timestamps.partition_point(|t| t.0 < timestamp.0);
            let stamp = timestamps[index];
            found = Some(MsgRef {
                timestamp: stamp,
                node,
                index,
            });
            if index > 0 {
                break;
            }
        }
        found
    }

    fn last_at_or_before(
        head: Arc<AtomicNode<MsgLogNode>>,
        timestamp: Timestamp,
    ) -> Option<MsgRef> {
        AtomicStackIter::new(ArcAtomic::from(head)).find_map(|node| {
            let timestamps = node.timestamps();
            let index = timestamps
                .partition_point(|t| t.0 <= timestamp.0)
                .checked_sub(1)?;
            let stamp = timestamps[index];
            Some(MsgRef {
                timestamp: stamp,
                node,
                index,
            })
        })
    }

    pub fn latest(&self) -> Option<MsgRef> {
        let head = self.list.head()?;
        let index = head.msg_count().checked_sub(1)?;
        let timestamp = head.timestamps()[index];
        Some(MsgRef {
            timestamp,
            node: head,
            index,
        })
    }

    pub async fn wait(&self) {
        let _ = self.data_waker.wait().await;
    }

    pub fn waiter(&self) -> Arc<WaitQueue> {
        self.data_waker.clone()
    }

    pub fn set_metadata(&mut self, metadata: MsgMetadata) -> Result<(), Error> {
        let metadata = self.metadata.insert(metadata);
        crate::fs::create_dir_all(&self.path)?;
        let metadata_path = self.path.join("metadata");
        metadata.write(&metadata_path)?;
        Ok(())
    }

    pub fn metadata(&self) -> Option<&MsgMetadata> {
        self.metadata.as_ref()
    }

    pub fn is_empty(&self) -> bool {
        self.list.head().is_none()
    }

    pub fn first_timestamp(&self) -> Option<Timestamp> {
        self.list
            .iter()
            .filter_map(|node| node.timestamps().first().copied())
            .min()
    }

    pub fn start_timestamp(&self) -> Option<Timestamp> {
        self.first_timestamp()
    }

    pub(crate) fn flush_pending(&self) -> Result<(), Error> {
        let mut pending = self.pending.lock().unwrap();
        let MsgLogPersistence { reader, writer } = &mut *pending;
        while let Some(buf) = reader.try_next() {
            let mut remaining = &buf[..];
            while let Some((rest, timestamp, msg)) = read_msg(remaining) {
                self.persist_msg(writer, timestamp, msg)?;
                remaining = rest;
            }
            self.stored_waker.wake_all();
        }
        Ok(())
    }

    /// Flush accepted messages even if the persistence executor has exited.
    pub fn flush(&self) -> Result<(), Error> {
        self.flush_pending()?;
        for node in self.list.iter() {
            node.timestamps.flush()?;
            node.bufs.offsets.flush()?;
            node.bufs.data_log.flush()?;
        }
        Ok(())
    }

    fn persist_msg(
        &self,
        writer: &mut Option<MsgLogNodeWriter>,
        timestamp: Timestamp,
        msg: &[u8],
    ) -> Result<(), Error> {
        if let Some(w) = writer.as_mut() {
            match w.push(timestamp, msg) {
                Ok(()) => return Ok(()),
                Err(Error::MapOverflow) => {}
                Err(err) => return Err(err),
            }
        }
        let node_path = next_node_dir(&self.path, timestamp);
        let (node, mut new_writer) = MsgLogNode::create_for(node_path, msg.len())?;
        new_writer.push(timestamp, msg)?;
        self.list.push(node);
        *writer = Some(new_writer);
        Ok(())
    }

    /// Reads messages as they are accepted. The log refuses new ones while
    /// this is a whole WAL behind; see [`stored_reader`](Self::stored_reader).
    pub fn wal_reader(&self) -> Reader {
        self.wal.reader()
    }

    /// Reads stored messages in order, from the latest one there is now.
    /// However far it falls behind, the log takes new messages.
    pub fn stored_reader(&self) -> Result<StoredReader, Error> {
        self.flush_pending()?;
        let at = self.latest().map(|latest| (latest.node, latest.index));
        Ok(StoredReader {
            list: self.list.clone(),
            stored: self.stored_waker.clone(),
            at,
        })
    }
}

/// Follows a log's stored messages; see [`MsgLog::stored_reader`].
pub struct StoredReader {
    list: Arc<AtomicStack<MsgLogNode>>,
    stored: Arc<WaitQueue>,
    /// The next message's node and index, or `None` until the log has a node.
    at: Option<(Arc<AtomicNode<MsgLogNode>>, usize)>,
}

impl StoredReader {
    pub async fn next(&mut self) -> MsgRef {
        let stored = self.stored.clone();
        stored
            .wait_for_value(|| self.try_next())
            .await
            .expect("queue closed")
    }

    pub fn try_next(&mut self) -> Option<MsgRef> {
        loop {
            let Some((node, index)) = &mut self.at else {
                self.at = Some((self.list.iter().last()?, 0));
                continue;
            };
            // Only the head is written to, so a node that wasn't the head
            // before its messages were counted has no more to come.
            let is_head = self.list.is_head(node);
            if let Some(timestamp) = node.timestamps().get(*index).copied() {
                let next = MsgRef {
                    node: node.clone(),
                    timestamp,
                    index: *index,
                };
                *index += 1;
                return Some(next);
            }
            if is_head {
                return None;
            }
            // The links run from newer to older.
            let newer = self
                .list
                .iter()
                .take_while(|newer| !Arc::ptr_eq(newer, node))
                .last()?;
            self.at = Some((newer, 0));
        }
    }
}

/// Picks a non-colliding node directory name under `parent` for `timestamp`.
///
/// The first node starting at `timestamp` uses `<timestamp>`; subsequent
/// rollovers at the same timestamp use `<timestamp>.<n>` so they sort in
/// order on reopen without colliding with `create_new`.
fn next_node_dir(parent: &Path, timestamp: Timestamp) -> PathBuf {
    let base = parent.join(timestamp.0.to_string());
    if !crate::fs::path_exists(&base) {
        return base;
    }
    let mut seq = 1u64;
    loop {
        let candidate = parent.join(format!("{}.{seq}", timestamp.0));
        if !crate::fs::path_exists(&candidate) {
            return candidate;
        }
        seq += 1;
    }
}

pub fn read_msg(mut buf: &[u8]) -> Option<(&[u8], Timestamp, &[u8])> {
    if buf.len() < size_of::<Timestamp>() + size_of::<u32>() {
        return None;
    }
    let timestamp_bytes = &buf[..size_of::<Timestamp>()];
    let timestamp = Timestamp::from_le_bytes(
        timestamp_bytes
            .try_into()
            .expect("timestamp bytes wrong size"),
    );
    buf = &buf[size_of::<Timestamp>()..];

    let msg_len_bytes = &buf[..size_of::<u32>()];
    let msg_len =
        u32::from_le_bytes(msg_len_bytes.try_into().expect("msg_len bytes wrong size")) as usize;
    buf = &buf[size_of::<u32>()..];

    if buf.len() < msg_len {
        return None;
    }
    let msg_data = &buf[..msg_len];
    buf = &buf[msg_len..];
    Some((buf, timestamp, msg_data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_and_range_across_multiple_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let list = Arc::new(AtomicStack::new());

        let (n1, mut w1) = MsgLogNode::create(dir.path().join("10")).unwrap();
        w1.push(Timestamp(10), b"a").unwrap();
        w1.push(Timestamp(20), b"b").unwrap();
        list.push(n1);

        let (n2, mut w2) = MsgLogNode::create(dir.path().join("40")).unwrap();
        w2.push(Timestamp(40), b"c").unwrap();
        w2.push(Timestamp(50), b"d").unwrap();
        list.push(n2);

        let log = MsgLog::with_background(
            list,
            dir.path(),
            None,
            Some(w2),
            crate::background::test_background(),
        );

        // Gap between nodes: 25 is closer to 20 than 40; 35 is closer to 40 than 20.
        let r25 = log.binary_search_nearest(Timestamp(25), true).unwrap();
        assert_eq!(r25.timestamp(), Timestamp(20));
        assert_eq!(r25.data(), Some(&b"b"[..]));

        let r35 = log.binary_search_nearest(Timestamp(35), true).unwrap();
        assert_eq!(r35.timestamp(), Timestamp(40));
        assert_eq!(r35.data(), Some(&b"c"[..]));

        // Before all nodes returns oldest sample (not node.end).
        let r5 = log.binary_search_nearest(Timestamp(5), true).unwrap();
        assert_eq!(r5.timestamp(), Timestamp(10));
        assert_eq!(r5.data(), Some(&b"a"[..]));

        // Past all nodes with inclusive=false stays in-bounds.
        let r60 = log.binary_search_nearest(Timestamp(60), false).unwrap();
        assert_eq!(r60.timestamp(), Timestamp(50));
        assert_eq!(r60.data(), Some(&b"d"[..]));

        // Range outside data returns None instead of panicking or returning out-of-range msgs.
        assert!(log.get_range(Timestamp(0)..Timestamp(5)).is_none());
        assert!(log.get_range(Timestamp(25)..Timestamp(35)).is_none());
        assert!(log.get_range(Timestamp(60)..Timestamp(70)).is_none());
    }

    /// Clients stamp their messages themselves, so a log's last may be older than its first.
    #[test]
    fn the_whole_range_holds_messages_out_of_order() {
        let dir = tempfile::tempdir().unwrap();
        let log = MsgLog::create(dir.path(), crate::background::test_background()).unwrap();
        let node = |name: &str, times: &[i64]| {
            let (node, mut writer) = MsgLogNode::create(dir.path().join(name)).unwrap();
            for time in times {
                writer.push(Timestamp(*time), b"m").unwrap();
            }
            log.list.push(node);
        };
        let whole = || log.get_range(Timestamp(i64::MIN)..Timestamp(i64::MAX));
        assert!(whole().is_none());
        node("1", &[20, 30, 10]);
        assert_eq!(whole().unwrap().len(), 3);
        node("2", &[5]);
        assert_eq!(whole().unwrap().len(), 4);
    }

    #[test]
    fn a_stored_reader_goes_on_through_new_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let log = MsgLog::create(dir.path(), crate::background::test_background()).unwrap();
        let node = |name: &str, msgs: &[&[u8]]| {
            let (node, mut writer) = MsgLogNode::create(dir.path().join(name)).unwrap();
            for msg in msgs {
                writer.push(Timestamp(1), msg).unwrap();
            }
            log.list.push(node);
            writer
        };
        let read = |reader: &mut StoredReader| {
            std::iter::from_fn(|| reader.try_next())
                .map(|msg| msg.data().unwrap().to_vec())
                .collect::<Vec<_>>()
        };
        let mut from_empty = log.stored_reader().unwrap();
        assert!(from_empty.try_next().is_none());

        let mut first = node("1", &[b"a", b"b"]);
        let mut from_latest = log.stored_reader().unwrap();
        assert_eq!(read(&mut from_latest), [b"b"]);
        assert!(from_latest.try_next().is_none());
        first.push(Timestamp(1), b"c").unwrap();
        node("2", &[b"d"]);
        node("3", &[]);
        node("4", &[b"e"]);
        assert_eq!(read(&mut from_latest), [b"c", b"d", b"e"]);
        assert_eq!(read(&mut from_empty), [b"a", b"b", b"c", b"d", b"e"]);
    }
}
