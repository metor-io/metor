use std::{
    collections::HashMap,
    ops::Range,
    path::Path,
    sync::{
        Arc,
        atomic::{self, AtomicBool, AtomicU64},
    },
    time::Duration,
};

use metor_proto::{
    schema::Schema,
    types::{ComponentId, ComponentView, PrimType, Timestamp},
    vtable::{
        RealizedField, RealizedOp, VTable,
        builder::{OpBuilder, component, schema},
    },
};
use metor_proto_wkt::{ComponentMetadata, DbConfig, EntityMetadata, MsgMetadata};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use smallvec::SmallVec;
use stellarator::util::AtomicCell;
use tracing::warn;
use zerocopy::{FromBytes, IntoBytes};

use crate::{
    AtomicTimestampExt, Error,
    background::{Background, Pending, Persister},
    disruptor::{self, Disruptor},
    time_series::{self, TimeSeries},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentSchema {
    pub prim_type: PrimType,
    pub dim: SmallVec<[usize; 4]>,
    size: usize,
}

impl Serialize for ComponentSchema {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let schema = self.to_schema();
        schema.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ComponentSchema {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let schema = Schema::<Vec<u64>>::deserialize(deserializer)?;
        Ok(schema.into())
    }
}

impl ComponentSchema {
    pub fn new(prim_type: PrimType, shape: impl Into<SmallVec<[usize; 4]>>) -> Self {
        let dim = shape.into();
        let size = dim
            .iter()
            .try_fold(prim_type.size(), |acc, &d| acc.checked_mul(d))
            .unwrap_or(usize::MAX);
        ComponentSchema {
            prim_type,
            dim,
            size,
        }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        let data = crate::fs::read(path)?;
        Ok(postcard::from_bytes(&data)?)
    }

    pub(crate) fn write(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        let data = postcard::to_allocvec(&self)?;
        atomic_write_path(path, &data)
    }

    pub fn to_schema(&self) -> Schema<Vec<u64>> {
        Schema::new(self.prim_type, self.shape()).expect("failed to create shape")
    }

    pub fn shape(&self) -> SmallVec<[u64; 4]> {
        self.dim.iter().map(|&x| x as u64).collect()
    }

    pub fn parse_value<'a>(&'a self, buf: &'a [u8]) -> Result<(usize, ComponentView<'a>), Error> {
        let size = self.size();
        let buf = buf
            .get(..size)
            .ok_or(Error::Impeller(metor_proto::error::Error::BufferOverflow))?;
        let view = ComponentView::try_from_bytes_shape(buf, &self.dim, self.prim_type)?;
        Ok((size, view))
    }
}

impl From<Schema<Vec<u64>>> for ComponentSchema {
    fn from(value: Schema<Vec<u64>>) -> Self {
        ComponentSchema::new(value.prim_type(), value.shape())
    }
}

impl From<ComponentSchema> for Schema<Vec<u64>> {
    fn from(value: ComponentSchema) -> Self {
        value.to_schema()
    }
}

/// Atomically replaces `path` with `data` via a sibling temp file and rename.
///
/// Avoids synchronous `fsync` because callers invoke this on the request path
/// (often under the state/structural lock); rename still guarantees readers
/// never see a truncated file.
fn atomic_write_path(path: &Path, data: &[u8]) -> Result<(), Error> {
    // A write in memory is one step already.
    if cfg!(target_family = "wasm") {
        return Ok(crate::fs::write(path, data)?);
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name")
    })?;
    let tmp = dir.join(format!(
        "{file_name}.{}.{:08x}.tmp",
        crate::fs::process_id(),
        fastrand::u32(..)
    ));
    let res = (|| -> std::io::Result<()> {
        crate::fs::write(&tmp, data)?;
        crate::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = crate::fs::remove_file(&tmp);
    }
    Ok(res?)
}

pub trait MetadataExt: Sized + Serialize + DeserializeOwned {
    fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        let data = crate::fs::read(path)?;
        Ok(postcard::from_bytes(&data)?)
    }
    fn write(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        let data = postcard::to_allocvec(&self)?;
        atomic_write_path(path, &data)
    }
}

impl MetadataExt for EntityMetadata {}
impl MetadataExt for ComponentMetadata {}
impl MetadataExt for MsgMetadata {}

/// Dev knob: `METOR_MAX_NODE_AGE_SECS` rolls (and so seals) every
/// component's head after that much data time, instead of waiting for the
/// 32 MB node to fill. Lets manual verification see sealed spans — and
/// the LoD buckets derived from them — in seconds.
pub(crate) fn max_node_age_override() -> Option<Duration> {
    static OVERRIDE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    OVERRIDE
        .get_or_init(|| {
            std::env::var("METOR_MAX_NODE_AGE_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
        })
        .map(Duration::from_secs)
}

/// What sinking a table under the read lock did.
pub(crate) enum StaticIngest {
    /// The table is static, and these samples were pushed.
    Pushed(Pushed),
    /// The table is dynamic, so it sinks through the dynamic path.
    Dynamic,
}

/// The newest timestamp pushed, whether a push began an empty series, and
/// whether the persist thread needs a wake for the pushes.
#[derive(Default)]
pub(crate) struct Pushed {
    pub(crate) min_ts: Option<Timestamp>,
    pub(crate) max_ts: Option<Timestamp>,
    pub(crate) new_series: bool,
    pub(crate) wake: bool,
}

impl Pushed {
    pub(crate) fn merge(&mut self, other: Pushed) {
        self.min_ts = match (self.min_ts, other.min_ts) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.max_ts = self.max_ts.max(other.max_ts);
        self.new_series |= other.new_series;
        self.wake |= other.wake;
    }
}

/// How a table reached this db: when, and whether through a mirror.
#[derive(Clone, Copy)]
pub(crate) struct Arrival {
    pub(crate) received: Timestamp,
    pub(crate) mirror: Option<time_series::MirrorRun>,
}

impl Arrival {
    #[cfg(test)]
    pub(crate) fn local(received: Timestamp) -> Self {
        Self {
            received,
            mirror: None,
        }
    }
}

/// Pushes one realized field into `component`, stamped with its arrival
/// when its vtable names no timestamp.
pub(crate) fn push_field(
    component: &Component,
    rf: &RealizedField,
    arrival: Arrival,
) -> Result<Pushed, Error> {
    // PANIC Safety: the callers walk a table, so every field realizes a view.
    let view = rf.view.as_ref().expect("table provided to for_each_field");
    push_value(component, rf.timestamp, view.as_bytes(), arrival)
}

/// Pushes one value into `component` at `timestamp`, or stamped with its
/// arrival when its vtable names no timestamp.
fn push_value(
    component: &Component,
    timestamp: Option<Timestamp>,
    value: &[u8],
    arrival: Arrival,
) -> Result<Pushed, Error> {
    if let Some(run) = arrival.mirror {
        component.time_series.enter_mirror_run(run);
    }
    let new_series = component.time_series.is_empty();
    let (ts, wake) = match timestamp {
        Some(ts) => (ts, component.push_unwoken(ts, value)?),
        None => component.push_received_unwoken(arrival.received, value),
    };
    Ok(Pushed {
        min_ts: Some(ts),
        max_ts: Some(ts),
        new_series,
        wake,
    })
}

/// The largest sample a fixed-rate stream carries.
pub(crate) const FIXED_RATE_MAX_SAMPLE: usize = 32 * 1024;

/// Upper bound on a component's WAL, unless `WAL_MIN_ENTRIES` needs more.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const WAL_BUDGET: usize = 64 * 1024 * 1024;
pub(crate) const WAL_MIN_ENTRIES: usize = 4;
pub(crate) const WAL_CREATE_ENTRIES: usize = 1024;
pub(crate) const WAL_OPEN_ENTRIES: usize = 256;

/// WAL bytes for up to `entries` timestamped samples of `size` bytes,
/// trimmed to `WAL_BUDGET`. A multiple of the entry, so no grant wraps.
pub(crate) fn wal_capacity(size: usize, entries: usize) -> usize {
    let entry = size + size_of::<Timestamp>();
    entry * (WAL_BUDGET / entry).max(WAL_MIN_ENTRIES).min(entries)
}

/// Bytes a component's WAL starts at, unless `WAL_MIN_ENTRIES` needs more.
const WAL_START_BYTES: usize = 256;

/// A component's WAL, holding up to `entries` samples of `size` bytes. It
/// starts with room for a few, since the persist thread empties it within
/// milliseconds: allocated in full, the WALs of a peer with tens of thousands
/// of components take hundreds of MB.
fn component_wal(size: usize, entries: usize) -> Disruptor {
    let entry = size + size_of::<Timestamp>();
    let capacity = wal_capacity(size, entries);
    let initial = entry * (WAL_START_BYTES / entry).max(WAL_MIN_ENTRIES);
    Disruptor::growable(initial.min(capacity), capacity, entry)
}

/// A static vtable resolved once at registration: each field's bytes, shape
/// and timestamp, and the component it lands in. A table ingests through it
/// without walking the vtable's ops or looking up each component, reading and
/// checking the table just as the walk does.
pub(crate) struct StaticPlan {
    fields: Vec<PlannedField>,
}

struct PlannedField {
    component: Component,
    value: Range<usize>,
    shape: Vec<usize>,
    ty: PrimType,
    timestamp: PlannedTimestamp,
}

/// Where a planned field's timestamp comes from.
enum PlannedTimestamp {
    /// The table's arrival, when the vtable names no timestamp.
    Received,
    Fixed(Timestamp),
    /// These bytes of the table.
    Table(Range<usize>),
}

impl StaticPlan {
    /// Plans `vtable`, or `None` when it is dynamic or a field's ops are any
    /// but a static chain, so the walk ingests it. A chain op that reads the
    /// table fails to realize without one, so all a plan reads from a table
    /// is each field's value and timestamp.
    pub(crate) fn new(
        vtable: &VTable,
        components: &HashMap<ComponentId, Component>,
    ) -> Option<Self> {
        if vtable.is_dynamic() {
            return None;
        }
        let fields = vtable
            .fields
            .iter()
            .map(|field| {
                let mut op = vtable.realize(field.arg, None).ok()?;
                let mut schema = None;
                let mut timestamp = None;
                let component_id = loop {
                    op = match op {
                        RealizedOp::Component(component) => break component.component_id,
                        RealizedOp::Schema(s) => vtable.realize(schema.insert(s).arg, None).ok()?,
                        // The walk reads and checks every timestamp in a chain,
                        // though only the last stamps the field, so a chain of
                        // several stays with the walk.
                        RealizedOp::Timestamp(t) if timestamp.is_none() => {
                            timestamp = Some(match (t.range, t.timestamp) {
                                (Some(range), _) => PlannedTimestamp::Table(range),
                                (None, Some(ts)) => PlannedTimestamp::Fixed(ts),
                                (None, None) => PlannedTimestamp::Received,
                            });
                            vtable.realize(t.arg, None).ok()?
                        }
                        RealizedOp::Frame(frame) => vtable.realize(frame.arg, None).ok()?,
                        RealizedOp::Ext(ext) => vtable.realize(ext.arg, None).ok()?,
                        _ => return None,
                    };
                };
                let schema = schema?;
                let start = field.offset.to_index();
                Some(PlannedField {
                    component: components.get(&component_id)?.clone(),
                    value: start..start + field.len as usize,
                    shape: schema.dim.iter().map(|&dim| dim as usize).collect(),
                    ty: schema.ty,
                    timestamp: timestamp.unwrap_or(PlannedTimestamp::Received),
                })
            })
            .collect::<Option<_>>()?;
        Some(StaticPlan { fields })
    }

    pub(crate) fn push(&self, table: &[u8], arrival: Arrival) -> Result<Pushed, Error> {
        use metor_proto::error::Error as ProtoError;
        let mut pushed = Pushed::default();
        for field in &self.fields {
            let ts = match &field.timestamp {
                PlannedTimestamp::Received => None,
                PlannedTimestamp::Fixed(ts) => Some(*ts),
                PlannedTimestamp::Table(range) => {
                    let bytes = table
                        .get(range.clone())
                        .ok_or(ProtoError::BufferUnderflow)?;
                    Some(Timestamp::read_from_bytes(bytes).map_err(ProtoError::from)?)
                }
            };
            let value = table
                .get(field.value.clone())
                .ok_or(ProtoError::BufferUnderflow)?;
            let view = ComponentView::try_from_bytes_shape(value, &field.shape, field.ty)?;
            pushed.merge(push_value(&field.component, ts, view.as_bytes(), arrival)?);
        }
        Ok(pushed)
    }
}

#[derive(Clone)]
pub struct Component {
    pub component_id: ComponentId,
    pub time_series: TimeSeries,
    pub wal: Disruptor,
    pub schema: ComponentSchema,
    pub last_timestamp: Arc<AtomicCell<Timestamp>>,
    /// `None` for a component nothing persists ([`Self::from_time_series`]).
    persistence: Option<Arc<ComponentPersistence>>,
    /// Samples dropped because the WAL was full, to rate-limit the warning.
    pub(crate) wal_dropped: Arc<AtomicU64>,
}

/// What it takes to move a component's WAL into its series. Nearly every push
/// queues one for the persist thread, so it is shared behind one pointer
/// rather than queued as a clone of the whole [`Component`].
pub(crate) struct ComponentPersistence {
    /// Whether the WAL is queued for the persist thread.
    queued: AtomicBool,
    persister: Persister,
    time_series: TimeSeries,
    /// Bytes of one timestamped sample in the WAL.
    entry_size: usize,
    drain: std::sync::Mutex<WalDrain>,
}

struct WalDrain {
    reader: disruptor::Reader,
    writer: Option<time_series::TimeSeriesWriter>,
    engine_owned: bool,
}

impl std::fmt::Debug for Component {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Component")
            .field("component_id", &self.component_id)
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

impl ComponentPersistence {
    /// Persists what a queued WAL holds. The flag clears before draining, so
    /// a push that lands after the drain queues the WAL again.
    pub(crate) fn persist(&self) -> Result<(), Error> {
        self.queued.swap(false, atomic::Ordering::AcqRel);
        self.flush()
    }

    fn flush(&self) -> Result<(), Error> {
        let mut drain = self.drain.lock().unwrap();
        let WalDrain {
            reader,
            writer,
            engine_owned,
        } = &mut *drain;
        while let Some(buf) = reader.try_next() {
            // LoD writes directly to its time series; its WAL is drain-only.
            if *engine_owned {
                warn!("wal traffic for engine-owned component; dropping samples");
                continue;
            }
            if writer.is_none() {
                *writer = self.time_series.writer();
            }
            let writer = writer.as_mut().ok_or_else(|| {
                Error::Io(std::io::Error::other("component writer owned elsewhere"))
            })?;
            writer.push_bufs(buf.chunks_exact(self.entry_size).map(|msg| {
                let (timestamp, value) = msg.split_at(size_of::<Timestamp>());
                // PANIC Safety: `split_at` leaves exactly a timestamp's bytes.
                let timestamp = Timestamp(i64::from_le_bytes(timestamp.try_into().unwrap()));
                (timestamp, value)
            }))?;
        }
        Ok(())
    }
}

impl Component {
    /// Wrap existing storage for read-only consumers without starting an executor.
    /// Use `create` or `open` when the component needs live WAL persistence.
    pub fn from_time_series(
        component_id: ComponentId,
        schema: ComponentSchema,
        time_series: TimeSeries,
    ) -> Self {
        let last_timestamp = time_series
            .latest()
            .map(|t| t.timestamp())
            .unwrap_or(Timestamp(i64::MIN));
        Self {
            component_id,
            time_series,
            wal: component_wal(schema.size(), WAL_CREATE_ENTRIES),
            schema,
            last_timestamp: Arc::new(AtomicCell::new(last_timestamp)),
            persistence: None,
            wal_dropped: Default::default(),
        }
    }

    /// `engine_owned` marks a component whose writer belongs to the LoD
    /// engine (it emits buckets directly); its WAL persists in drain mode
    /// so it never races [`lod`]'s `setup_levels` for the writer claim.
    pub fn create(
        db_path: &Path,
        component_id: ComponentId,
        schema: ComponentSchema,
        engine_owned: bool,
        background: &Background,
    ) -> Result<Self, Error> {
        let component_path = db_path.join(component_id.to_string());
        crate::fs::create_dir_all(&component_path)?;
        let component_schema_path = component_path.join("schema");
        if !crate::fs::path_exists(&component_schema_path) {
            schema.write(component_schema_path)?;
        }
        let time_series = TimeSeries::create(component_path.clone())?;
        if let Some(age) = max_node_age_override() {
            time_series.set_max_node_age(age);
        }
        Ok(Self::with_background(
            component_wal(schema.size(), WAL_CREATE_ENTRIES),
            component_id,
            time_series,
            schema,
            Timestamp(i64::MIN),
            engine_owned,
            background,
        ))
    }

    pub fn open(
        path: impl AsRef<Path>,
        component_id: ComponentId,
        schema: ComponentSchema,
        engine_owned: bool,
        background: &Background,
    ) -> Result<Self, Error> {
        let time_series = TimeSeries::open(path)?;
        if let Some(age) = max_node_age_override() {
            time_series.set_max_node_age(age);
        }

        let last_timestamp = time_series
            .latest()
            .map(|t| t.timestamp())
            .unwrap_or(Timestamp(i64::MIN));
        Ok(Self::with_background(
            component_wal(schema.size(), WAL_OPEN_ENTRIES),
            component_id,
            time_series,
            schema,
            last_timestamp,
            engine_owned,
            background,
        ))
    }

    /// A component persisted, and its rolled nodes sealed, by the db's
    /// [`Background`] threads. Its WAL reader and writer stay with the
    /// component, so [`DB::flush`] can drain it however those threads fare.
    fn with_background(
        wal: Disruptor,
        component_id: ComponentId,
        time_series: TimeSeries,
        schema: ComponentSchema,
        last_timestamp: Timestamp,
        engine_owned: bool,
        background: &Background,
    ) -> Self {
        let persistence = ComponentPersistence {
            queued: AtomicBool::new(false),
            persister: background.persister.clone(),
            time_series: time_series.clone(),
            entry_size: schema.size() + size_of::<Timestamp>(),
            drain: std::sync::Mutex::new(WalDrain {
                reader: wal.reader(),
                writer: None,
                engine_owned,
            }),
        };
        let lifecycle = time_series.clone();
        background.sealer.spawn(move || lifecycle.lifecycle());
        Component {
            wal,
            component_id,
            time_series,
            schema,
            last_timestamp: Arc::new(AtomicCell::new(last_timestamp)),
            persistence: Some(Arc::new(persistence)),
            wal_dropped: Default::default(),
        }
    }

    pub(crate) fn flush_pending(&self) -> Result<(), Error> {
        self.persistence.as_ref().map_or(Ok(()), |p| p.flush())
    }

    pub(crate) fn as_vtable_op(&self) -> Arc<OpBuilder> {
        schema(
            self.schema.prim_type,
            &self.schema.shape(),
            component(self.component_id),
        )
    }

    /// Logs the 1st, 2nd, 4th, 8th, ... dropped sample.
    fn warn_wal_drop(&self, timestamp: Timestamp) {
        let dropped = self.wal_dropped.fetch_add(1, atomic::Ordering::Relaxed) + 1;
        if dropped.is_power_of_two() {
            let reader_count = self.wal.reader_count();
            warn!(component.id = ?self.component_id.0, ?timestamp, ?reader_count, dropped, "wal full; dropped sample");
        }
    }

    /// Pushes a sample at `timestamp`, refusing one older than the series.
    pub fn push_buf(&self, timestamp: Timestamp, value_buf: &[u8]) -> Result<(), Error> {
        if self.push_unwoken(timestamp, value_buf)?
            && let Some(persistence) = &self.persistence
        {
            persistence.persister.wake();
        }
        Ok(())
    }

    /// Pushes a sample and queues the WAL for persisting, but leaves the
    /// persist thread to a [`Persister::wake`] once the caller's pushes are
    /// done. Returns whether that wake is needed.
    fn push_unwoken(&self, timestamp: Timestamp, value_buf: &[u8]) -> Result<bool, Error> {
        if timestamp < self.last_timestamp.latest() {
            return Err(Error::TimeTravel);
        }
        Ok(self.write_wal(timestamp, value_buf, false)?.1)
    }

    /// Pushes a sample this db stamped with its own clock when the table
    /// arrived, returning the timestamp it was written at.
    ///
    /// Connections stamp their tables before they contend for the WAL, so
    /// when two write one component at once the later stamp can land
    /// first. Neither sample is stale, so rather than refuse the other one
    /// as time travel, it lands at the latest timestamp: the db's arrival
    /// clock stays monotonic per component.
    pub fn push_buf_received(&self, received: Timestamp, value_buf: &[u8]) -> Timestamp {
        let (timestamp, wake) = self.push_received_unwoken(received, value_buf);
        if wake && let Some(persistence) = &self.persistence {
            persistence.persister.wake();
        }
        timestamp
    }

    /// [`Self::push_buf_received`], leaving the persist thread's wake to the
    /// caller as [`Self::push_unwoken`] does.
    fn push_received_unwoken(&self, received: Timestamp, value_buf: &[u8]) -> (Timestamp, bool) {
        self.write_wal(received, value_buf, true)
            .expect("restamped write never returns TimeTravel")
    }

    /// Writes one sample to the WAL at `timestamp` and queues the WAL for
    /// persisting. With `restamp`, a timestamp a concurrent writer has since
    /// passed is moved up to the series' latest, settled under the grant's
    /// write lock where `last_timestamp` is exact. Without `restamp`, an
    /// out-of-order timestamp cancels the grant and returns `Error::TimeTravel`.
    fn write_wal(
        &self,
        timestamp: Timestamp,
        value_buf: &[u8],
        restamp: bool,
    ) -> Result<(Timestamp, bool), Error> {
        let Ok(mut grant) = self.wal.try_grant(value_buf.len() + size_of::<Timestamp>()) else {
            self.warn_wal_drop(timestamp);
            return Ok((timestamp, false));
        };
        let latest = self.last_timestamp.latest();
        let timestamp = if restamp {
            timestamp.max(latest)
        } else if timestamp < latest {
            grant.cancel();
            return Err(Error::TimeTravel);
        } else {
            timestamp
        };
        grant[..size_of::<Timestamp>()].copy_from_slice(timestamp.as_bytes());
        grant[size_of::<Timestamp>()..].copy_from_slice(value_buf);
        // Before the grant releases the write lock, so the next writer's
        // stamp sees this one.
        self.last_timestamp.update_max(timestamp);
        drop(grant);
        let wake = self.persistence.as_ref().is_some_and(|p| {
            p.persister
                .queue(&p.queued, || Pending::Component(p.clone()))
        });
        Ok((timestamp, wake))
    }
}

impl MetadataExt for DbConfig {}
