//! Record schemas for frames declared in Python.

use convert_case::{Case, Casing};
use metor_lang::manifest::{Field, FieldType, Frame};
use metor_proto::types::{ComponentId, PrimType, Timestamp};
use metor_proto::vtable::builder::{self, FieldBuilder, raw_field, raw_table};
use metor_proto_wkt::ComponentMetadata;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::def::DefCx;
use crate::record::{DecodeError, EncodeError, Payload, RecordSchema};
use crate::system::PortDef;

use super::value::{byte_len, fits};
use crate::wasm::WasmError;

/// Bytes of the timestamp that starts every frame.
const STAMP_LEN: u32 = size_of::<Timestamp>() as u32;
/// Maximum byte size of a single frame accepted from a manifest (16 MiB).
const MAX_FRAME_SIZE: u32 = 16 * 1024 * 1024;

/// Bytes of any frame, which all start with their timestamp.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
pub(super) struct Stamped {
    timestamp: Timestamp,
    rest: [u64],
}

impl Payload for Stamped {
    const ALIGN: usize = align_of::<Timestamp>();

    type Read<'a> = &'a Self;

    fn timestamp(&self) -> Option<Timestamp> {
        Some(self.timestamp)
    }

    fn encode<'a>(&'a self, _buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError> {
        Ok(self.as_bytes())
    }

    fn decode(bytes: &[u8]) -> Result<&Self, DecodeError> {
        Self::ref_from_bytes(bytes).map_err(|_| DecodeError::Truncated)
    }
}

/// Frame checked to have a timestamp and fields that lie within it.
pub(super) struct PortFrame<'a> {
    frame: &'a Frame,
    record: String,
}

impl<'a> PortFrame<'a> {
    pub(super) fn new(frame: &'a Frame) -> Result<Self, WasmError> {
        let record = frame.name.to_case(Case::Snake);
        if record.is_empty() || matches!(record.as_str(), "log" | "status") {
            let message = format!("frame `{}` has an invalid or reserved name", frame.name);
            return Err(WasmError::Manifest(message));
        }
        let stamp = frame.fields.first().is_some_and(|field| {
            field.offset == 0 && field.ty == FieldType::Scalar("Timestamp".into())
        });
        let aligned = (frame.align == 8 || frame.align == 16)
            && frame.size <= MAX_FRAME_SIZE
            && frame.size.is_multiple_of(frame.align);
        if !stamp || !aligned || !fits(&frame.fields, frame.size) {
            let message = format!("frame `{}` has a bad layout", frame.name);
            return Err(WasmError::Manifest(message));
        }
        Ok(Self {
            // The name `#[derive(Frame)]` gives a struct of the same name.
            record,
            frame,
        })
    }

    pub(super) fn record(&self) -> &str {
        &self.record
    }

    /// Describes a port `name` that carries this frame.
    pub(super) fn port(&self, cx: &DefCx<'_>, name: &str) -> PortDef {
        PortDef {
            name: name.to_string().into(),
            record: self.record.clone().into(),
            id: ComponentId::new(&self.record),
            max_len: self.frame.size as usize,
            alignment: self.frame.align as usize,
            depth: 1,
            layout: self.schema(&self.record).layout(),
            schema: self.schema(&cx.port_path(name)),
        }
    }

    /// Builds what [`RecordSchema::frame`] does for a Rust frame.
    fn schema(&self, root: &str) -> RecordSchema {
        let mut leaves = Vec::new();
        for field in &self.frame.fields[1..] {
            field_leaves(field, root, 0, &mut leaves);
        }
        let stamp = raw_table(0, STAMP_LEN);
        let id = ComponentId::new(&self.record);
        let fields = leaves
            .iter()
            .map(|leaf| leaf.field().with_timestamp(stamp.clone()).with_frame(id));
        RecordSchema::Frame {
            vtable: builder::vtable(fields),
            metadata: leaves
                .iter()
                .map(|leaf| leaf.metadata().with_frame(&self.record, root))
                .collect(),
        }
    }
}

/// One component of a frame.
struct Leaf<'a> {
    path: String,
    offset: u32,
    len: u32,
    prim: PrimType,
    shape: Vec<u64>,
    members: &'a [(String, u64)],
    is_text: bool,
}

impl Leaf<'_> {
    fn field(&self) -> FieldBuilder {
        let component = builder::component(ComponentId::new(&self.path));
        let schema = builder::schema(self.prim, &self.shape, component);
        raw_field(self.offset, self.len, schema)
    }

    fn metadata(&self) -> ComponentMetadata {
        let metadata = ComponentMetadata {
            component_id: ComponentId::new(&self.path),
            name: self.path.clone(),
            metadata: Default::default(),
        };
        if self.is_text {
            return metadata.with_string();
        }
        // Readers look a variant up by its position.
        let ordered = (0..).zip(self.members).all(|(i, (_, value))| i == *value);
        if self.members.is_empty() || !ordered {
            return metadata;
        }
        metadata.with_enum(self.members.iter().map(|(name, _)| name.as_str()))
    }
}

fn field_leaves<'a>(field: &'a Field, path: &str, base: u32, leaves: &mut Vec<Leaf<'a>>) {
    // `#[derive(Frame)]` leaves these out too.
    if field.name.starts_with('_') {
        return;
    }
    let path = format!("{path}.{}", field.name);
    type_leaves(&field.ty, path, base + field.offset, leaves);
}

fn type_leaves<'a>(ty: &'a FieldType, path: String, offset: u32, leaves: &mut Vec<Leaf<'a>>) {
    let mut leaf = |prim, shape, members| {
        leaves.push(Leaf {
            path: path.clone(),
            offset,
            len: byte_len(ty),
            prim,
            shape,
            members,
            is_text: matches!(ty, FieldType::Text { .. }),
        });
    };
    match ty {
        // Rust frames hold flags as `u8`, since a `bool` cannot be read from
        // arbitrary bytes.
        FieldType::Bool => leaf(PrimType::U8, Vec::new(), &[]),
        FieldType::Scalar(name) => leaf(prim(name), Vec::new(), &[]),
        FieldType::Tensor { element, shape } => {
            let shape = shape.iter().map(|n| u64::from(*n)).collect();
            leaf(prim(element), shape, &[]);
        }
        FieldType::Text { len } => leaf(PrimType::U8, vec![u64::from(*len)], &[]),
        FieldType::Enum { size, members } => {
            let prim = match size {
                1 => PrimType::U8,
                2 => PrimType::U16,
                4 => PrimType::U32,
                _ => PrimType::U64,
            };
            leaf(prim, Vec::new(), members);
        }
        FieldType::Array { element, len } => {
            for i in 0..*len {
                let offset = offset + i * byte_len(element);
                type_leaves(element, format!("{path}.{i}"), offset, leaves);
            }
        }
        FieldType::Struct { fields, .. } => {
            for field in fields {
                field_leaves(field, &path, offset, leaves);
            }
        }
    }
}

fn prim(name: &str) -> PrimType {
    match name {
        "i8" => PrimType::I8,
        "u8" => PrimType::U8,
        "i16" => PrimType::I16,
        "u16" => PrimType::U16,
        "i32" => PrimType::I32,
        "u32" | "usize" => PrimType::U32,
        "u64" => PrimType::U64,
        "f32" => PrimType::F32,
        "f64" => PrimType::F64,
        // `i64` and `Timestamp`. The manifest was checked for any other name.
        _ => PrimType::I64,
    }
}
