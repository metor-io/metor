//! The [`Payload`] and [`Record`] traits, for values that travel through a ring.
//!
//! A record is either a frame, stored as its raw bytes, or a message, stored
//! in an encoding such as postcard or JSON.

use core::borrow::Borrow;

use metor_proto::types::{ComponentId, Msg, PacketId, PacketTy, Timestamp, msg_id, table_id};
use metor_proto::vtable::{Op, OpRef, VTable};
use metor_proto_wkt::{ComponentMetadata, FRAME_MAPS_KEY, FRAME_ROOT_KEY};
use postcard_schema::schema::owned::OwnedNamedType;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::frame::Frame;

/// A value that is encoded into a ring and decoded from it.
///
/// A [`Record`] is a payload with a name and a schema.
pub trait Payload {
    /// The alignment a payload's bytes need in the ring.
    ///
    /// An encoded message decodes from any address. A frame is borrowed in
    /// place, so `#[derive(Frame)]` sets this to the frame's own alignment.
    const ALIGN: usize = 1;

    /// The type a read returns.
    ///
    /// A frame is borrowed straight from the ring. Other payloads are decoded
    /// into an owned value.
    type Read<'a>: Borrow<Self>
    where
        Self: 'a;

    /// Returns the payload's timestamp, if it has one.
    fn timestamp(&self) -> Option<Timestamp> {
        None
    }

    /// Encodes this value into `buf`.
    ///
    /// Returns the encoded bytes, which may borrow from `buf` or from `self`.
    fn encode<'a>(&'a self, buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError>;

    /// Decodes one payload from `bytes`.
    fn decode(bytes: &[u8]) -> Result<Self::Read<'_>, DecodeError>;
}

/// A value that systems pass to each other through a ring.
///
/// Each record type has a unique name and ID, and announces a schema to the
/// ground.
pub trait Record: Payload {
    const NAME: &'static str;
    const ID: ComponentId = ComponentId::new(Self::NAME);
    /// The largest encoded size of this record, in bytes.
    const MAX_LEN: usize;
    /// The size of the encode buffer an output of this record holds.
    ///
    /// `#[derive(Frame)]` sets it to 0, since a frame encodes as its own bytes.
    const SCRATCH_LEN: usize = Self::MAX_LEN;
    /// How many records a producer expects to write per cycle.
    ///
    /// A ring holds `DEPTH * ring_depth` records, capped at what fits in
    /// 8 MiB and never fewer than two.
    const DEPTH: usize = 1;

    /// Returns the schema a port rooted at `root` announces.
    ///
    /// A frame names its fields under `root`. A message has no field paths, so
    /// it ignores `root`.
    fn schema_with_root(root: &str) -> RecordSchema;

    /// Returns the schema rooted at the record's own name.
    fn schema() -> RecordSchema {
        Self::schema_with_root(Self::NAME)
    }

    /// Returns a fingerprint of a frame's field layout, or `None` for a message.
    ///
    /// The fingerprint hashes [`Record::schema`], so it is the same for every
    /// port root.
    fn layout() -> Option<u64> {
        match Self::schema() {
            RecordSchema::Frame { vtable, .. } => Some(const_fnv1a_hash::fnv1a_hash_64(
                &vtable_bytes(&vtable),
                None,
            )),
            RecordSchema::Msg { .. } => None,
        }
    }
}

/// Describes a record to the ground, so it can decode what a port sends.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum RecordSchema {
    Frame {
        vtable: VTable,
        metadata: Vec<ComponentMetadata>,
    },
    Msg {
        id: PacketId,
        name: String,
        codec: MsgCodec,
    },
}

/// How a message record is encoded.
///
/// The ground uses it to decode the message's bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MsgCodec {
    Postcard(OwnedNamedType),
    Json,
    Bytes,
    Other(String),
}

impl RecordSchema {
    /// Creates the schema for frame `T`.
    ///
    /// Each field is announced at `{root}.{field}`, stamped from
    /// [`Frame::STAMP`], and tagged with the frame's name and root so the
    /// ground can gather every instance of `T`.
    pub fn frame<T: Frame>(root: &str) -> Self {
        let (offset, len) = T::STAMP;
        let stamp = metor_proto::vtable::builder::raw_table(offset, len);
        let fields = T::vtable_fields(root.to_string())
            .map(move |field| field.with_timestamp(stamp.clone()))
            .map(|field| field.with_frame(T::ID));
        Self::Frame {
            vtable: metor_proto::vtable::builder::vtable(fields),
            metadata: T::metadata(root.to_string())
                .map(|m| m.with_frame(T::NAME, root))
                .collect(),
        }
    }

    /// Creates the schema for a postcard message.
    ///
    /// The message ID is the hash of its postcard schema name.
    pub fn postcard<T: Serialize + postcard_schema::Schema>(name: &str) -> Self {
        Self::Msg {
            id: <T as Msg>::ID,
            name: name.to_string(),
            codec: MsgCodec::Postcard(T::SCHEMA.into()),
        }
    }

    /// Creates the schema for a message in any other encoding.
    ///
    /// The message ID is the hash of `name`.
    pub fn msg(name: &str, codec: MsgCodec) -> Self {
        Self::Msg {
            id: msg_id(name),
            name: name.to_string(),
            codec,
        }
    }

    /// Returns the name of a component that a frame's fields hold twice.
    ///
    /// Metadata entries that no field holds, such as a group's, are ignored.
    pub fn duplicate_leaf(&self) -> Option<String> {
        let Self::Frame { vtable, metadata } = self else {
            return None;
        };
        let mut ids: Vec<ComponentId> = component_ids(vtable).collect();
        ids.sort_unstable_by_key(|id| id.0);
        let id = ids.windows(2).find(|w| w[0] == w[1])?[0];
        let name = metadata.iter().find(|m| m.component_id == id);
        Some(name.map_or_else(|| format!("{id:?}"), |m| m.name.clone()))
    }

    /// Returns the packet ID the ground uses to recognize this record.
    pub fn packet_id(&self) -> PacketId {
        match self {
            Self::Frame { vtable, .. } => table_id(vtable),
            Self::Msg { id, .. } => *id,
        }
    }

    /// Moves a frame's components from `{from}.*` to `{to}.*`.
    ///
    /// Each component's id becomes the hash of its new name. A message is
    /// returned unchanged.
    pub fn reroot(&self, from: &str, to: &str) -> Result<Self, RerootError> {
        let Self::Frame { vtable, metadata } = self else {
            return Ok(self.clone());
        };
        if from.is_empty() || to.is_empty() {
            return Err(RerootError::Malformed);
        }
        let moved: Vec<ComponentMetadata> = metadata
            .iter()
            .map(|m| renamed(m, from, to).ok_or(RerootError::Malformed))
            .collect::<Result<_, _>>()?;
        let mut vtable = vtable.clone();
        for (range, id) in reroot_ids(&vtable, metadata, &moved)? {
            vtable.data[range].copy_from_slice(&id.0.to_le_bytes());
        }
        Ok(Self::Frame {
            vtable,
            metadata: moved,
        })
    }

    /// Returns the packet type this record is sent as.
    ///
    /// A frame is sent as a table, and a message as a message.
    pub fn packet_ty(&self) -> PacketTy {
        match self {
            Self::Frame { .. } => PacketTy::Table,
            Self::Msg { .. } => PacketTy::Msg,
        }
    }
}

/// Why a frame cannot be re-rooted.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum RerootError {
    #[error("the frame holds a dynamic field")]
    Dynamic,
    #[error("component {0:?} has no metadata")]
    Unnamed(ComponentId),
    #[error("the frame's vtable is malformed")]
    Malformed,
}

/// `meta` with its name moved from under `from` to under `to`, and the
/// paths its frame tags name moved with it.
fn renamed(meta: &ComponentMetadata, from: &str, to: &str) -> Option<ComponentMetadata> {
    let name = moved(&meta.name, from, to)?;
    let mut metadata = meta.metadata.clone();
    if let Some(root) = metadata.get_mut(FRAME_ROOT_KEY)
        && let Some(root_moved) = moved(root, from, to)
    {
        *root = root_moved;
    }
    if let Some(maps) = metadata.get_mut(FRAME_MAPS_KEY) {
        *maps = maps
            .split(',')
            .map(|map| moved(map, from, to).unwrap_or_else(|| map.to_string()))
            .collect::<Vec<_>>()
            .join(",");
    }
    Some(ComponentMetadata {
        component_id: ComponentId::new(&name),
        name,
        metadata,
    })
}

/// `path` moved from under `from` to under `to`, when it is under `from`.
fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    let rest = path.strip_prefix(from)?;
    (rest.is_empty() || rest.starts_with('.')).then(|| format!("{to}{rest}"))
}

/// The data range of each component id in `vtable`, with its new id.
///
/// `old` holds the metadata before renaming and `new` after, in the same
/// order.
fn reroot_ids(
    vtable: &VTable,
    old: &[ComponentMetadata],
    new: &[ComponentMetadata],
) -> Result<Vec<(core::ops::Range<usize>, ComponentId)>, RerootError> {
    let mut moves = Vec::new();
    for op in &vtable.ops {
        let target = match op {
            Op::List { .. } | Op::Map { .. } => return Err(RerootError::Dynamic),
            Op::Component { component_id } => *component_id,
            _ => continue,
        };
        let range = data_range(vtable, target).ok_or(RerootError::Malformed)?;
        if moves.iter().any(|(known, _)| *known == range) {
            continue;
        }
        let bytes: [u8; 8] = vtable.data[range.clone()]
            .try_into()
            .map_err(|_| RerootError::Malformed)?;
        let id = ComponentId(u64::from_le_bytes(bytes));
        let index = old
            .iter()
            .position(|m| m.component_id == id)
            .ok_or(RerootError::Unnamed(id))?;
        moves.push((range, new[index].component_id));
    }
    Ok(moves)
}

/// The id of each `Component` op in `vtable`, skipping malformed ones.
fn component_ids(vtable: &VTable) -> impl Iterator<Item = ComponentId> + '_ {
    vtable.ops.iter().filter_map(|op| {
        let Op::Component { component_id } = op else {
            return None;
        };
        let bytes = vtable.data.get(data_range(vtable, *component_id)?)?;
        Some(ComponentId(u64::from_le_bytes(bytes.try_into().ok()?)))
    })
}

/// The data bytes the `Data` op at `op` holds.
fn data_range(vtable: &VTable, op: OpRef) -> Option<core::ops::Range<usize>> {
    match vtable.ops.get(op.to_index())? {
        Op::Data { offset, len } => {
            let start = offset.to_index();
            let range = start..start.checked_add(*len as usize)?;
            (range.end <= vtable.data.len()).then_some(range)
        }
        _ => None,
    }
}

/// Frames are compared by their encoded vtables, which is what the ground sees.
impl PartialEq for RecordSchema {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Frame { vtable, metadata },
                Self::Frame {
                    vtable: other_vtable,
                    metadata: other_metadata,
                },
            ) => metadata == other_metadata && vtable_bytes(vtable) == vtable_bytes(other_vtable),
            (
                Self::Msg { id, name, codec },
                Self::Msg {
                    id: i,
                    name: n,
                    codec: c,
                },
            ) => (id, name, codec) == (i, n, c),
            _ => false,
        }
    }
}

impl Eq for RecordSchema {}

/// Encodes a vtable with postcard.
///
/// An owned vtable always encodes, so the empty fallback is never used.
fn vtable_bytes(vtable: &VTable) -> Vec<u8> {
    ::postcard::to_allocvec(vtable).unwrap_or_default()
}

/// An error from encoding a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum EncodeError {
    #[error("value encodes to {len} bytes, more than the record's {max}")]
    Oversize { len: usize, max: usize },
    #[error("value cannot be encoded")]
    Codec,
}

/// An error from decoding a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum DecodeError {
    #[error("record is shorter than the type")]
    Truncated,
    #[error("record bytes do not decode")]
    Codec,
}

/// Decoding for frames, whose bytes are the value itself.
pub mod fixed {
    use zerocopy::{FromBytes, Immutable, KnownLayout};

    use super::DecodeError;

    /// Borrows the start of `bytes` as a `T`.
    ///
    /// Extra trailing bytes are ignored.
    pub fn decode<T: FromBytes + KnownLayout + Immutable>(bytes: &[u8]) -> Result<&T, DecodeError> {
        T::ref_from_prefix(bytes)
            .map(|(value, _)| value)
            .map_err(|err| match err {
                zerocopy::ConvertError::Alignment(_) => DecodeError::Codec,
                zerocopy::ConvertError::Size(_) | zerocopy::ConvertError::Validity(_) => {
                    DecodeError::Truncated
                }
            })
    }
}

/// Encoding for records stored as postcard.
pub mod postcard {
    use serde::Serialize;
    use serde::de::DeserializeOwned;

    use super::{DecodeError, EncodeError};

    /// Serializes `value` into `buf` and returns the bytes it wrote.
    pub fn encode<'a, T: Serialize + ?Sized>(
        value: &T,
        buf: &'a mut [u8],
    ) -> Result<&'a [u8], EncodeError> {
        let max = buf.len();
        match ::postcard::to_slice(value, buf) {
            Ok(used) => Ok(used),
            Err(::postcard::Error::SerializeBufferFull) => {
                Err(::postcard::experimental::serialized_size(value)
                    .map_or(EncodeError::Codec, |len| EncodeError::Oversize { len, max }))
            }
            Err(_) => Err(EncodeError::Codec),
        }
    }

    /// Deserializes one value from `bytes`.
    pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DecodeError> {
        ::postcard::from_bytes(bytes).map_err(|_| DecodeError::Codec)
    }
}

/// Encoding for records stored as JSON.
pub mod json {
    use serde::Serialize;
    use serde::de::DeserializeOwned;

    use super::{DecodeError, EncodeError};

    /// Serializes `value` into `buf` and returns the bytes it wrote.
    pub fn encode<'a, T: Serialize + ?Sized>(
        value: &T,
        buf: &'a mut [u8],
    ) -> Result<&'a [u8], EncodeError> {
        let max = buf.len();
        let mut out = Buffer { bytes: buf, len: 0 };
        serde_json::to_writer(&mut out, value).map_err(|_| EncodeError::Codec)?;
        let len = out.len;
        if len > max {
            return Err(EncodeError::Oversize { len, max });
        }
        Ok(&buf[..len])
    }

    /// A writer that measures the full encoding but keeps only what fits.
    struct Buffer<'a> {
        bytes: &'a mut [u8],
        len: usize,
    }

    impl std::io::Write for Buffer<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let start = self.len.min(self.bytes.len());
            let copied = bytes.len().min(self.bytes.len() - start);
            self.bytes[start..start + copied].copy_from_slice(&bytes[..copied]);
            self.len = self.len.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Deserializes one value from `bytes`.
    pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DecodeError> {
        serde_json::from_slice(bytes).map_err(|_| DecodeError::Codec)
    }
}

/// The payload of a dynamic port: raw bytes, passed through undecoded.
///
/// A dynamic port announces the schema of whatever record the config connects
/// to it.
pub type Bytes = [u8];

impl Payload for Bytes {
    type Read<'a> = &'a [u8];

    fn encode<'a>(&'a self, _buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError> {
        Ok(self)
    }

    fn decode(bytes: &[u8]) -> Result<&[u8], DecodeError> {
        Ok(bytes)
    }
}

/// Implements [`Payload`] and [`Record`] for a postcard-encoded message type.
macro_rules! postcard_record {
    (
        $ty:ty,
        name = $name:expr,
        max_len = $max_len:expr
        $(, depth = $depth:expr)?
        $(, schema = $schema:ty)?
        $(, timestamp = |$s:ident| $ts:expr)?
        $(,)?
    ) => {
        impl $crate::record::Payload for $ty {
            type Read<'a> = Self;

            $(
                fn timestamp(&self) -> Option<$crate::Timestamp> {
                    let $s = self;
                    $ts
                }
            )?

            fn encode<'a>(&'a self, buf: &'a mut [u8]) -> Result<&'a [u8], $crate::record::EncodeError> {
                $crate::record::postcard::encode(self, buf)
            }

            fn decode(bytes: &[u8]) -> Result<Self, $crate::record::DecodeError> {
                $crate::record::postcard::decode(bytes)
            }
        }

        impl $crate::record::Record for $ty {
            const NAME: &'static str = $name;
            const MAX_LEN: usize = $max_len;
            $(const DEPTH: usize = $depth;)?

            fn schema_with_root(_root: &str) -> $crate::record::RecordSchema {
                $crate::record::RecordSchema::postcard::<$crate::record::postcard_record!(@schema $ty $(, $schema)?)>(Self::NAME)
            }
        }
    };
    (@schema $ty:ty) => { $ty };
    (@schema $ty:ty, $schema:ty) => { $schema };
}

pub(crate) use postcard_record;

#[cfg(test)]
mod tests {
    use metor_proto::types::ComponentId;
    use serde::{Deserialize, Serialize};
    use zerocopy::IntoBytes;

    use super::*;
    use crate::MaxSize;
    use crate::tests::utils::{BareName, Fixed, Imu, Nested, Note};

    /// A message whose codec is JSON, written by hand as a pack author would.
    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct NoteJson {
        text: String,
    }

    impl Payload for NoteJson {
        type Read<'a> = Self;

        fn encode<'a>(&'a self, buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError> {
            json::encode(self, buf)
        }

        fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
            json::decode(bytes)
        }
    }

    impl Record for NoteJson {
        const NAME: &'static str = "note_json";
        const MAX_LEN: usize = 64;

        fn schema_with_root(_root: &str) -> RecordSchema {
            RecordSchema::msg(Self::NAME, MsgCodec::Json)
        }
    }

    fn component_names(schema: &RecordSchema) -> Vec<&str> {
        let RecordSchema::Frame { metadata, .. } = schema else {
            panic!("a frame announces a vtable")
        };
        metadata.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn test_frame_schema_with_root() {
        let schema = Imu::schema_with_root("cube_sat.plant.imu");
        assert_eq!(component_names(&schema), vec!["cube_sat.plant.imu.sample"]);
        let RecordSchema::Frame { vtable, metadata } = &schema else {
            panic!("a frame announces a vtable")
        };
        let leaf = ComponentId::new("cube_sat.plant.imu.sample");
        assert_eq!(metadata[0].component_id, leaf);
        assert!(vtable.data.windows(8).any(|w| w == leaf.0.to_le_bytes()));
        assert_ne!(schema.packet_id(), Imu::schema().packet_id());
    }

    #[derive(
        crate::Frame,
        zerocopy::IntoBytes,
        zerocopy::Immutable,
        zerocopy::KnownLayout,
        zerocopy::FromBytes,
    )]
    #[frame(name = "procs", max_len = 128)]
    #[repr(C)]
    struct Procs {
        #[frame(timestamp)]
        timestamp: Timestamp,
        procs: metor_component::FrameMap<u32, u64>,
    }

    #[test]
    fn test_reroot_matches_schema_with_root() {
        let moved = Imu::schema()
            .reroot("imu", "ns.mux.imu")
            .expect("a fixed frame");
        assert_eq!(moved, Imu::schema_with_root("ns.mux.imu"));
        let nested = Nested::schema()
            .reroot("nested", "a.b")
            .expect("a fixed frame");
        assert_eq!(nested, Nested::schema_with_root("a.b"));
        assert_ne!(moved.packet_id(), Imu::schema().packet_id());
    }

    #[test]
    fn test_reroot_in_place_and_message() {
        assert_eq!(Imu::schema().reroot("imu", "imu"), Ok(Imu::schema()));
        assert_eq!(Note::schema().reroot("note", "x.note"), Ok(Note::schema()));
    }

    #[test]
    fn test_reroot_refusals() {
        assert_eq!(
            Procs::schema().reroot("procs", "x"),
            Err(RerootError::Dynamic)
        );
        let RecordSchema::Frame { vtable, .. } = Imu::schema() else {
            panic!("a frame announces a vtable")
        };
        let bare = RecordSchema::Frame {
            vtable,
            metadata: Vec::new(),
        };
        assert!(matches!(
            bare.reroot("imu", "x"),
            Err(RerootError::Unnamed(id)) if id == ComponentId::new("imu.sample")
        ));
    }

    #[test]
    fn test_layout() {
        assert!(Imu::layout().is_some());
        assert_ne!(Imu::layout(), BareName::layout());
        assert_eq!(Note::layout(), None);
        assert_eq!(NoteJson::layout(), None);
    }

    #[test]
    fn test_message_schema_ignores_root() {
        assert_eq!(Note::schema_with_root("cube_sat.note"), Note::schema());
    }

    #[test]
    fn test_bytes_pass_through() {
        let bytes: &Bytes = b"raw";
        assert_eq!(bytes.encode(&mut []), Ok(b"raw".as_slice()));
        assert_eq!(<Bytes as Payload>::decode(b""), Ok(b"".as_slice()));
        assert_eq!(bytes.timestamp(), None);
    }

    #[test]
    fn test_frame_schema_paths() {
        let schema = Imu::schema();
        assert_eq!(component_names(&schema), vec!["imu.sample"]);
        let RecordSchema::Frame { vtable, metadata } = &schema else {
            panic!("a frame announces a vtable")
        };
        assert_eq!(metadata[0].component_id, ComponentId::new("imu.sample"));
        // The sample plus the timestamp the derive applies to it.
        assert_eq!(vtable.fields.len(), 1);
        assert!(
            vtable
                .ops
                .iter()
                .any(|op| matches!(op, metor_proto::vtable::Op::Timestamp { .. }))
        );
    }

    #[test]
    fn test_derived_postcard_schema() {
        let schema = Fixed::schema();
        let RecordSchema::Msg { id, name, codec } = &schema else {
            panic!("a message announces an id")
        };
        assert_eq!(*id, <Fixed as metor_proto::types::Msg>::ID);
        assert_eq!(name, "fixed");
        assert!(matches!(codec, MsgCodec::Postcard(ty) if ty.name == "Fixed"));
        assert_eq!(schema.packet_id(), *id);
        assert_ne!(schema, Note::schema());
    }

    #[test]
    fn test_json_record_roundtrip_and_schema() {
        let mut buf = [0u8; 64];
        let note = NoteJson { text: "hi".into() };
        let bytes = note.encode(&mut buf).expect("fits");
        assert_eq!(bytes, br#"{"text":"hi"}"#);
        assert_eq!(NoteJson::decode(bytes), Ok(note));
        assert_eq!(
            NoteJson::schema(),
            RecordSchema::Msg {
                id: msg_id("note_json"),
                name: "note_json".into(),
                codec: MsgCodec::Json,
            }
        );
    }

    #[test]
    fn test_json_oversize_error() {
        let mut buf = [0u8; 8];
        let note = NoteJson {
            text: "0123456789".into(),
        };
        assert_eq!(
            note.encode(&mut buf),
            Err(EncodeError::Oversize { len: 21, max: 8 })
        );
        assert_eq!(NoteJson::decode(b"not json"), Err(DecodeError::Codec));
    }

    #[test]
    fn test_json_escape_lengths() {
        let text = "\"\n";
        let mut exact = [0; 6];
        assert_eq!(
            json::encode(&text, &mut exact),
            Ok(b"\"\\\"\\n\"".as_slice())
        );
        assert_eq!(
            json::encode(&text, &mut []),
            Err(EncodeError::Oversize { len: 6, max: 0 })
        );
    }

    #[test]
    fn test_derived_message_metadata() {
        assert_eq!(Fixed::NAME, "fixed");
        assert_eq!(Fixed::MAX_LEN, Fixed::POSTCARD_MAX_SIZE);
        assert_eq!(Fixed::DEPTH, 1);
        assert_eq!(Note::NAME, "note");
        assert_eq!(Note::MAX_LEN, 64);
        assert_eq!(Note::DEPTH, 4);
    }

    #[test]
    fn test_message_roundtrip() {
        let mut buf = [0u8; 64];
        let value = Fixed { a: 7, b: 2.5 };
        let bytes = value.encode(&mut buf).expect("fits");
        assert!(bytes.len() <= Fixed::MAX_LEN);
        assert_eq!(Fixed::decode(bytes), Ok(value));
    }

    #[test]
    fn test_message_oversize_error() {
        let mut buf = [0u8; 8];
        let note = Note {
            text: "0123456789".into(),
        };
        assert_eq!(
            note.encode(&mut buf),
            Err(EncodeError::Oversize { len: 11, max: 8 })
        );
    }

    #[test]
    fn test_message_invalid_bytes() {
        assert_eq!(Fixed::decode(&[0xff; 3]), Err(DecodeError::Codec));
    }

    #[test]
    fn test_frame_encoding() {
        let imu = Imu::new(3, 1.5);
        let mut buf = [0xaau8; 4];
        let bytes = imu.encode(&mut buf).expect("frames always encode");
        assert_eq!(bytes, imu.as_bytes());
        assert_eq!(buf, [0xaa; 4]);
    }

    #[test]
    fn test_frame_decode_and_truncation() {
        let imu = Imu::new(3, 1.5);
        assert_eq!(Imu::decode(imu.as_bytes()), Ok(&imu));
        assert_eq!(
            Imu::decode(&imu.as_bytes()[..4]),
            Err(DecodeError::Truncated)
        );
    }
}
