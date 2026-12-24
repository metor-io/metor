use core::{
    fmt::Display,
    mem,
    ops::{Add, AddAssign, Sub},
    time::Duration,
};

use nox_array::ArrayView;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes, Unaligned};

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::error::Error;
use stellarator_buf::{IoBuf, Slice};

#[derive(
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    IntoBytes,
    Immutable,
    Hash,
    FromBytes,
    postcard_schema::Schema,
)]
#[cfg_attr(feature = "facet", derive(facet::Facet))]
#[cfg_attr(feature = "facet", facet(transparent))]
#[repr(transparent)]
pub struct ComponentId(pub u64);

impl ComponentId {
    pub const fn new(str: &str) -> Self {
        ComponentId(const_fnv1a_hash::fnv1a_hash_str_64(str))
    }
}

impl From<&'_ str> for ComponentId {
    fn from(value: &'_ str) -> Self {
        ComponentId::new(value)
    }
}

impl From<String> for ComponentId {
    fn from(value: String) -> Self {
        ComponentId::new(&value)
    }
}

impl Display for ComponentId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        Display::fmt(&self.0, f)
    }
}

#[derive(
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    IntoBytes,
    Immutable,
    Hash,
    FromBytes,
    postcard_schema::Schema,
)]
#[repr(transparent)]
pub struct EntityId(pub u64);

impl From<u64> for EntityId {
    fn from(value: u64) -> Self {
        EntityId(value)
    }
}

impl Display for EntityId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        Display::fmt(&self.0, f)
    }
}

impl TryFrom<&[u8]> for EntityId {
    type Error = Error;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        let bytes: [u8; 8] = bytes.try_into().map_err(|_| Error::BufferUnderflow)?;
        Ok(EntityId(u64::from_le_bytes(bytes)))
    }
}

#[derive(
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    TryFromBytes,
    Immutable,
    IntoBytes,
    postcard_schema::Schema,
)]
#[cfg_attr(feature = "facet", derive(facet::Facet))]
#[repr(u64)]
#[serde(rename_all = "kebab-case")]
pub enum PrimType {
    U8 = 0,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    Bool,
    F32,
    F64,
}

impl PrimType {
    pub const fn padding(&self, offset: usize) -> usize {
        let align = self.alignment();
        let offset_rounded = (offset + align - 1) & !(align - 1);
        offset_rounded - offset
    }

    pub const fn alignment(&self) -> usize {
        match self {
            PrimType::U8 => mem::align_of::<u8>(),
            PrimType::U16 => mem::align_of::<u16>(),
            PrimType::U32 => mem::align_of::<u32>(),
            PrimType::U64 => mem::align_of::<u64>(),
            PrimType::I8 => mem::align_of::<i8>(),
            PrimType::I16 => mem::align_of::<i16>(),
            PrimType::I32 => mem::align_of::<i32>(),
            PrimType::I64 => mem::align_of::<i64>(),
            PrimType::Bool => mem::align_of::<bool>(),
            PrimType::F32 => mem::align_of::<f32>(),
            PrimType::F64 => mem::align_of::<f64>(),
        }
    }

    pub const fn size(&self) -> usize {
        match self {
            PrimType::U8 => mem::size_of::<u8>(),
            PrimType::U16 => mem::size_of::<u16>(),
            PrimType::U32 => mem::size_of::<u32>(),
            PrimType::U64 => mem::size_of::<u64>(),
            PrimType::I8 => mem::size_of::<i8>(),
            PrimType::I16 => mem::size_of::<i16>(),
            PrimType::I32 => mem::size_of::<i32>(),
            PrimType::I64 => mem::size_of::<i64>(),
            PrimType::Bool => mem::size_of::<bool>(),
            PrimType::F32 => mem::size_of::<f32>(),
            PrimType::F64 => mem::size_of::<f64>(),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            PrimType::U8 => "u8",
            PrimType::U16 => "u16",
            PrimType::U32 => "u32",
            PrimType::U64 => "u64",
            PrimType::I8 => "i8",
            PrimType::I16 => "i16",
            PrimType::I32 => "i32",
            PrimType::I64 => "i64",
            PrimType::Bool => "bool",
            PrimType::F32 => "f32",
            PrimType::F64 => "f64",
        }
    }
}

impl core::fmt::Display for PrimType {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            PrimType::U8 => "u8",
            PrimType::U16 => "u16",
            PrimType::U32 => "u32",
            PrimType::U64 => "u64",
            PrimType::I8 => "i8",
            PrimType::I16 => "i16",
            PrimType::I32 => "i32",
            PrimType::I64 => "i64",
            PrimType::Bool => "bool",
            PrimType::F32 => "f32",
            PrimType::F64 => "f64",
        };
        core::fmt::Display::fmt(s, f)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ComponentView<'a> {
    U8(ArrayView<'a, u8>),
    U16(ArrayView<'a, u16>),
    U32(ArrayView<'a, u32>),
    U64(ArrayView<'a, u64>),
    I8(ArrayView<'a, i8>),
    I16(ArrayView<'a, i16>),
    I32(ArrayView<'a, i32>),
    I64(ArrayView<'a, i64>),
    Bool(ArrayView<'a, bool>),
    F32(ArrayView<'a, f32>),
    F64(ArrayView<'a, f64>),
}

impl<'a> From<ComponentView<'a>> for i64 {
    fn from(value: ComponentView<'a>) -> Self {
        match value {
            ComponentView::I64(view) => view.buf()[0],
            _ => panic!("invalid component type"),
        }
    }
}

impl<'a> From<ComponentView<'a>> for f32 {
    fn from(value: ComponentView<'a>) -> Self {
        match value {
            ComponentView::F32(view) => view.buf()[0],
            _ => panic!("invalid component type"),
        }
    }
}

impl<'a> From<ComponentView<'a>> for [f32; 3] {
    fn from(value: ComponentView<'a>) -> Self {
        match value {
            ComponentView::F32(view) => view.buf().try_into().unwrap(),
            _ => panic!("invalid component type"),
        }
    }
}

#[cfg(feature = "std")]
impl core::fmt::Display for ComponentView<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ComponentView::U8(array) => {
                f.write_str("u8")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::U16(array) => {
                f.write_str("u16")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::U32(array) => {
                f.write_str("u32")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::U64(array) => {
                f.write_str("u64")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::I8(array) => {
                f.write_str("i8")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::I16(array) => {
                f.write_str("i16")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::I32(array) => {
                f.write_str("i32")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::I64(array) => {
                f.write_str("i64")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::Bool(array) => {
                f.write_str("bool")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::F32(array) => {
                f.write_str("f32")?;
                core::fmt::Display::fmt(array, f)
            }
            ComponentView::F64(array) => {
                f.write_str("f64")?;
                core::fmt::Display::fmt(array, f)
            }
        }
    }
}

impl<'a> ComponentView<'a> {
    pub fn shape(&self) -> &[usize] {
        match *self {
            Self::U8(ref view) => view.shape(),
            Self::U16(ref view) => view.shape(),
            Self::U32(ref view) => view.shape(),
            Self::U64(ref view) => view.shape(),
            Self::I8(ref view) => view.shape(),
            Self::I16(ref view) => view.shape(),
            Self::I32(ref view) => view.shape(),
            Self::I64(ref view) => view.shape(),
            Self::Bool(ref view) => view.shape(),
            Self::F32(ref view) => view.shape(),
            Self::F64(ref view) => view.shape(),
        }
    }

    pub fn to_f64(&self) -> f64 {
        match *self {
            Self::U8(ref v) => v.buf()[0] as f64,
            Self::U16(ref v) => v.buf()[0] as f64,
            Self::U32(ref v) => v.buf()[0] as f64,
            Self::U64(ref v) => v.buf()[0] as f64,
            Self::I8(ref v) => v.buf()[0] as f64,
            Self::I16(ref v) => v.buf()[0] as f64,
            Self::I32(ref v) => v.buf()[0] as f64,
            Self::I64(ref v) => v.buf()[0] as f64,
            Self::F32(ref v) => v.buf()[0] as f64,
            Self::F64(ref v) => v.buf()[0],
            Self::Bool(ref v) => v.buf()[0] as u8 as f64,
        }
    }

    pub fn prim_type(&self) -> PrimType {
        match *self {
            Self::U8(_) => PrimType::U8,
            Self::U16(_) => PrimType::U16,
            Self::U32(_) => PrimType::U32,
            Self::U64(_) => PrimType::U64,
            Self::I8(_) => PrimType::I8,
            Self::I16(_) => PrimType::I16,
            Self::I32(_) => PrimType::I32,
            Self::I64(_) => PrimType::I64,
            Self::Bool(_) => PrimType::Bool,
            Self::F32(_) => PrimType::F32,
            Self::F64(_) => PrimType::F64,
        }
    }

    pub fn try_from_bytes_shape(
        buf: &'a [u8],
        shape: &'a [usize],
        ty: PrimType,
    ) -> Result<Self, Error> {
        let len = shape.iter().try_fold(1usize, |x, &xs| {
            x.checked_mul(xs).ok_or(Error::OffsetOverflow)
        })?;

        match ty {
            PrimType::U8 => {
                let (buf, _) = <[u8]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::U8(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::U16 => {
                let (buf, _) = <[u16]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::U16(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::U32 => {
                let (buf, _) = <[u32]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::U32(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::U64 => {
                let (buf, _) = <[u64]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::U64(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::I8 => {
                let (buf, _) = <[i8]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::I8(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::I16 => {
                let (buf, _) = <[i16]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::I16(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::I32 => {
                let (buf, _) = <[i32]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::I32(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::I64 => {
                let (buf, _) = <[i64]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::I64(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::Bool => {
                let (buf, _) = <[bool]>::try_ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::Bool(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::F32 => {
                let (buf, _) = <[f32]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::F32(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
            PrimType::F64 => {
                let (buf, _) = <[f64]>::ref_from_prefix_with_elems(buf, len)?;
                Ok(Self::F64(ArrayView::from_buf_shape_unchecked(buf, shape)))
            }
        }
    }
    pub fn as_bytes(&self) -> &[u8] {
        match *self {
            Self::U8(ref view) => view.as_bytes(),
            Self::U16(ref view) => view.as_bytes(),
            Self::U32(ref view) => view.as_bytes(),
            Self::U64(ref view) => view.as_bytes(),
            Self::I8(ref view) => view.as_bytes(),
            Self::I16(ref view) => view.as_bytes(),
            Self::I32(ref view) => view.as_bytes(),
            Self::I64(ref view) => view.as_bytes(),
            Self::Bool(ref view) => view.as_bytes(),
            Self::F32(ref view) => view.as_bytes(),
            Self::F64(ref view) => view.as_bytes(),
        }
    }

    #[cfg(feature = "std")]
    pub fn iter<'i>(&'i self) -> Box<dyn Iterator<Item = ElementValue> + 'i> {
        match self {
            ComponentView::U8(u8) => Box::new(u8.buf().iter().map(|&x| ElementValue::U8(x))),
            ComponentView::U16(u16) => Box::new(u16.buf().iter().map(|&x| ElementValue::U16(x))),
            ComponentView::U32(u32) => Box::new(u32.buf().iter().map(|&x| ElementValue::U32(x))),
            ComponentView::U64(u64) => Box::new(u64.buf().iter().map(|&x| ElementValue::U64(x))),
            ComponentView::I8(i8) => Box::new(i8.buf().iter().map(|&x| ElementValue::I8(x))),
            ComponentView::I16(i16) => Box::new(i16.buf().iter().map(|&x| ElementValue::I16(x))),
            ComponentView::I32(i32) => Box::new(i32.buf().iter().map(|&x| ElementValue::I32(x))),
            ComponentView::I64(i64) => Box::new(i64.buf().iter().map(|&x| ElementValue::I64(x))),
            ComponentView::Bool(bool) => {
                Box::new(bool.buf().iter().map(|&x| ElementValue::Bool(x)))
            }
            ComponentView::F32(f32) => Box::new(f32.buf().iter().map(|&x| ElementValue::F32(x))),
            ComponentView::F64(f64) => Box::new(f64.buf().iter().map(|&x| ElementValue::F64(x))),
        }
    }

    pub fn get(&self, i: usize) -> Option<ElementValue> {
        match self {
            Self::U8(x) => x.buf().get(i).map(|&x| ElementValue::U8(x)),
            Self::U16(x) => x.buf().get(i).map(|&x| ElementValue::U16(x)),
            Self::U32(x) => x.buf().get(i).map(|&x| ElementValue::U32(x)),
            Self::U64(x) => x.buf().get(i).map(|&x| ElementValue::U64(x)),
            Self::I8(x) => x.buf().get(i).map(|&x| ElementValue::I8(x)),
            Self::I16(x) => x.buf().get(i).map(|&x| ElementValue::I16(x)),
            Self::I32(x) => x.buf().get(i).map(|&x| ElementValue::I32(x)),
            Self::I64(x) => x.buf().get(i).map(|&x| ElementValue::I64(x)),
            Self::Bool(x) => x.buf().get(i).map(|&x| ElementValue::Bool(x)),
            Self::F32(x) => x.buf().get(i).map(|&x| ElementValue::F32(x)),
            Self::F64(x) => x.buf().get(i).map(|&x| ElementValue::F64(x)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Copy)]
pub enum ElementValue {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    F64(f64),
    F32(f32),
    Bool(bool),
}

impl ElementValue {
    pub fn as_f64(&self) -> f64 {
        match *self {
            ElementValue::U8(x) => x as f64,
            ElementValue::U16(x) => x as f64,
            ElementValue::U32(x) => x as f64,
            ElementValue::U64(x) => x as f64,
            ElementValue::I8(x) => x as f64,
            ElementValue::I16(x) => x as f64,
            ElementValue::I32(x) => x as f64,
            ElementValue::I64(x) => x as f64,
            ElementValue::F64(x) => x,
            ElementValue::F32(x) => x as f64,
            ElementValue::Bool(x) => {
                if x {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    pub fn as_f32(&self) -> f32 {
        match *self {
            ElementValue::U8(x) => x as f32,
            ElementValue::U16(x) => x as f32,
            ElementValue::U32(x) => x as f32,
            ElementValue::U64(x) => x as f32,
            ElementValue::I8(x) => x as f32,
            ElementValue::I16(x) => x as f32,
            ElementValue::I32(x) => x as f32,
            ElementValue::I64(x) => x as f32,
            ElementValue::F32(x) => x,
            ElementValue::F64(x) => x as f32,
            ElementValue::Bool(x) => {
                if x {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    pub fn as_usize(&self) -> usize {
        match *self {
            ElementValue::U8(x) => x as usize,
            ElementValue::U16(x) => x as usize,
            ElementValue::U32(x) => x as usize,
            ElementValue::U64(x) => x as usize,
            ElementValue::I8(x) => x as usize,
            ElementValue::I16(x) => x as usize,
            ElementValue::I32(x) => x as usize,
            ElementValue::I64(x) => x as usize,
            ElementValue::F64(x) => x as usize,
            ElementValue::F32(x) => x as usize,
            ElementValue::Bool(x) => {
                if x {
                    1
                } else {
                    0
                }
            }
        }
    }
}

#[derive(
    TryFromBytes,
    Unaligned,
    Immutable,
    KnownLayout,
    PartialEq,
    Eq,
    Hash,
    Debug,
    Clone,
    Copy,
    IntoBytes,
)]
#[repr(u8)]
pub enum PacketTy {
    Msg = 0,
    Table = 1,
    TimeSeries = 2,
    MsgWithTimestamp = 3,
}

pub type PacketId = [u8; 8];

pub type RequestId = u8;

pub const PACKET_HEADER_LEN: usize = 12;

#[derive(TryFromBytes, Unaligned, Immutable, KnownLayout, Debug, IntoBytes)]
#[repr(C)]
pub struct PacketHeader {
    pub packet_ty: PacketTy,
    pub id: PacketId,
    pub req_id: RequestId,
    pub _pad: [u8; 2],
}

impl PacketHeader {
    pub const fn new(packet_ty: PacketTy, id: PacketId, req_id: RequestId) -> Self {
        Self {
            packet_ty,
            id,
            req_id,
            _pad: [0; 2],
        }
    }
}

#[derive(TryFromBytes, Unaligned, Immutable, KnownLayout, Debug, IntoBytes)]
#[repr(C)]
pub struct Packet {
    pub header: PacketHeader,
    pub body: [u8],
}

/// A time series packet's body: a sample count, the range the sender
/// vouches for (see [`OwnedTimeSeries::covered`]), then the timestamps and
/// the samples, oldest first.
#[derive(TryFromBytes, Unaligned, Immutable, KnownLayout)]
#[repr(C)]
pub struct TimeSeries {
    pub len: [u8; 8],
    pub covered_start: [u8; 8],
    pub covered_end: [u8; 8],
    pub body: [u8],
}

impl TimeSeries {
    /// Bytes ahead of the timestamps.
    pub const HEAD: usize = 3 * size_of::<u64>();

    fn len(&self) -> Result<usize, Error> {
        u64::from_le_bytes(self.len)
            .try_into()
            .map_err(|_| Error::OffsetOverflow)
    }

    fn covered(&self) -> core::ops::Range<Timestamp> {
        Timestamp(i64::from_le_bytes(self.covered_start))
            ..Timestamp(i64::from_le_bytes(self.covered_end))
    }
}

pub trait Msg: Serialize {
    const ID: PacketId;
}

/// Note that this blanket id is the bare fold: unlike [`msg_id`] it does not apply the
/// reserved-row remap, so a schema name whose fold lands on `[224, _]` keeps it.
impl<T: Serialize + postcard_schema::Schema> Msg for T {
    const ID: PacketId =
        short_id(const_fnv1a_hash::fnv1a_hash_str_16_xor(T::SCHEMA.name).to_le_bytes());
}

/// Zero-extends a 16-bit id: a message's fold or a hand-allocated protocol id.
pub const fn short_id(bytes: [u8; 2]) -> PacketId {
    [bytes[0], bytes[1], 0, 0, 0, 0, 0, 0]
}

/// Moves an id off the reserved protocol row: a first byte of 224 becomes 223.
pub const fn off_reserved(mut id: PacketId) -> PacketId {
    if id[0] == 224 {
        id[0] = 223;
    }
    id
}

pub const fn msg_id(name: &str) -> PacketId {
    off_reserved(short_id(
        const_fnv1a_hash::fnv1a_hash_str_16_xor(name).to_le_bytes(),
    ))
}

/// A table's packet id: the 64-bit hash of its announced vtable's postcard bytes, off the reserved row.
#[cfg(feature = "alloc")]
pub fn table_id(vtable: &crate::vtable::VTable) -> PacketId {
    let bytes = postcard::to_allocvec(vtable).expect("vtable with owned buffers cannot fail");
    off_reserved(const_fnv1a_hash::fnv1a_hash_64(&bytes, None).to_le_bytes())
}

#[cfg(feature = "alloc")]
pub trait IntoLenPacket {
    fn into_len_packet(self) -> LenPacket;

    fn with_request_id(self, request_id: RequestId) -> LenPacket
    where
        Self: Sized,
    {
        self.into_len_packet().with_request_id(request_id)
    }
}

#[cfg(feature = "alloc")]
impl<M: Msg> IntoLenPacket for &'_ M {
    fn into_len_packet(self) -> LenPacket {
        let mut msg = LenPacket::msg(M::ID, 0);
        postcard::serialize_with_flavor(&self, &mut msg).expect("postcard failed");
        msg
    }
}

#[cfg(feature = "alloc")]
impl IntoLenPacket for LenPacket {
    fn into_len_packet(self) -> LenPacket {
        self
    }
}

#[cfg(feature = "alloc")]
#[derive(Clone)]
pub struct LenPacket {
    pub inner: Vec<u8>,
}

#[cfg(feature = "alloc")]
impl LenPacket {
    pub fn new(ty: PacketTy, id: PacketId, cap: usize) -> Self {
        let mut inner = Vec::with_capacity(cap + size_of::<u32>() + PACKET_HEADER_LEN);
        inner.extend_from_slice(&(PACKET_HEADER_LEN as u32).to_le_bytes());
        inner.extend_from_slice(PacketHeader::new(ty, id, 0).as_bytes());
        Self { inner }
    }

    pub fn msg(id: PacketId, cap: usize) -> Self {
        Self::new(PacketTy::Msg, id, cap)
    }

    pub fn msg_with_timestamp(id: PacketId, timestamp: Timestamp, cap: usize) -> Self {
        let mut pkt = Self::new(PacketTy::MsgWithTimestamp, id, cap + size_of::<Timestamp>());
        pkt.extend_from_slice(timestamp.as_bytes());
        pkt
    }

    pub fn table(id: PacketId, cap: usize) -> Self {
        Self::new(PacketTy::Table, id, cap)
    }

    pub fn time_series(id: PacketId, cap: usize) -> Self {
        Self::new(PacketTy::TimeSeries, id, cap)
    }

    pub fn set_request_id(&mut self, request_id: u8) {
        self.inner[core::mem::offset_of!(Packet, header.req_id) + 4] = request_id;
    }

    pub fn with_request_id(mut self, request_id: u8) -> Self {
        self.inner[core::mem::offset_of!(Packet, header.req_id) + 4] = request_id;
        self
    }

    fn pkt_len(&self) -> u32 {
        let len = &self.inner[..4];
        u32::from_le_bytes(len.try_into().expect("len wrong size"))
    }

    pub fn pad_for_type(&mut self, ty: PrimType) {
        for _ in 0..ty.padding(self.inner.len()) {
            self.push(0);
        }
    }

    pub fn push(&mut self, elem: u8) {
        let len = self.pkt_len() + 1;
        self.inner.push(elem);
        self.inner[..4].copy_from_slice(&len.to_le_bytes());
    }

    pub fn push_aligned<V: zerocopy::IntoBytes + zerocopy::Immutable>(&mut self, val: V) {
        use crate::buf::ByteBufExt;
        let old_len = self.inner.len();
        let _ = self.inner.push_aligned(val);
        let new_len = self.inner.len();
        let len = self.pkt_len() + (new_len - old_len) as u32;
        self.inner[..4].copy_from_slice(&len.to_le_bytes());
    }

    pub fn extend_aligned<V: zerocopy::IntoBytes + zerocopy::Immutable>(&mut self, val: &[V]) {
        use crate::buf::ByteBufExt;
        let old_len = self.inner.len();
        let _ = self.inner.extend_aligned(val);
        let new_len = self.inner.len();
        let len = self.pkt_len() + (new_len - old_len) as u32;
        self.inner[..4].copy_from_slice(&len.to_le_bytes());
    }

    pub fn extend_from_slice(&mut self, buf: &[u8]) {
        let len = self.pkt_len() + buf.len() as u32;
        self.inner.extend_from_slice(buf);
        self.inner[..4].copy_from_slice(&len.to_le_bytes());
    }

    #[inline]
    pub fn as_packet(&self) -> &Packet {
        let len = self.pkt_len() as usize;
        Packet::try_ref_from_bytes_with_elems(
            &self.inner[4..],
            len.saturating_sub(PACKET_HEADER_LEN),
        )
        .expect("len packet was not a valid `Packet`")
    }

    #[inline]
    pub fn as_mut_packet(&mut self) -> &mut Packet {
        let len = self.pkt_len() as usize;
        Packet::try_mut_from_bytes_with_elems(
            &mut self.inner[4..],
            len.saturating_sub(PACKET_HEADER_LEN),
        )
        .expect("len packet was not a valid `Packet`")
    }

    pub fn clear(&mut self) {
        self.inner[..4].copy_from_slice(&(PACKET_HEADER_LEN as u32).to_le_bytes());
        self.inner.truncate(PACKET_HEADER_LEN + 4);
    }
}

#[cfg(feature = "alloc")]
impl postcard::ser_flavors::Flavor for &'_ mut LenPacket {
    type Output = ();

    fn try_push(&mut self, data: u8) -> postcard::Result<()> {
        self.push(data);
        Ok(())
    }

    fn finalize(self) -> postcard::Result<Self::Output> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum OwnedPacket<B: IoBuf> {
    Msg(MsgBuf<B>),
    Table(OwnedTable<B>),
    TimeSeries(OwnedTimeSeries<B>),
}

impl<B: IoBuf> OwnedPacket<B> {
    pub fn parse_with_offset(packet_buf: B, offset: usize) -> Result<Self, Error> {
        let buf = &stellarator_buf::deref(&packet_buf)[offset..];
        let Packet {
            header:
                PacketHeader {
                    packet_ty,
                    req_id,
                    id,
                    ..
                },
            ..
        } = Packet::try_ref_from_bytes(buf)?;
        let packet_ty = *packet_ty;
        let id = *id;
        let req_id = *req_id;
        let buf = packet_buf
            .try_slice(PACKET_HEADER_LEN + offset..)
            .ok_or(Error::InvalidPacket)?;
        Ok(match packet_ty {
            PacketTy::Msg => OwnedPacket::Msg(MsgBuf {
                id,
                req_id,
                buf,
                timestamp: None,
            }),
            PacketTy::MsgWithTimestamp => {
                let timestamp_buf = buf
                    .get(..size_of::<Timestamp>())
                    .ok_or(Error::InvalidPacket)?;
                let timestamp = Timestamp::read_from_bytes(timestamp_buf)?;
                let buf = buf
                    .into_inner()
                    .try_slice(PACKET_HEADER_LEN + offset + size_of::<Timestamp>()..)
                    .ok_or(Error::InvalidPacket)?;
                OwnedPacket::Msg(MsgBuf {
                    id,
                    req_id,
                    buf,
                    timestamp: Some(timestamp),
                })
            }
            PacketTy::Table => OwnedPacket::Table(OwnedTable { id, req_id, buf }),
            PacketTy::TimeSeries => {
                let time_series = TimeSeries::try_ref_from_bytes(&buf)?;
                let len = time_series.len()?;
                let covered = time_series.covered();
                OwnedPacket::TimeSeries(OwnedTimeSeries {
                    id,
                    req_id,
                    buf,
                    len,
                    covered,
                })
            }
        })
    }
    pub fn parse(packet_buf: B) -> Result<Self, Error> {
        Self::parse_with_offset(packet_buf, 0)
    }

    pub fn req_id(&self) -> RequestId {
        match self {
            OwnedPacket::Msg(msg_buf) => msg_buf.req_id,
            OwnedPacket::Table(table) => table.req_id,
            OwnedPacket::TimeSeries(time_series) => time_series.req_id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OwnedTable<B: IoBuf> {
    pub id: PacketId,
    pub req_id: RequestId,
    pub buf: Slice<B>,
}

impl<B: IoBuf> OwnedTable<B> {
    pub fn sink<D: crate::com_de::Decomponentize>(
        &self,
        registry: &impl crate::registry::VTableRegistry,
        sink: &mut D,
    ) -> Result<Result<(), D::Error>, Error> {
        let vtable = registry.get(&self.id).ok_or(Error::VTableNotFound)?;
        vtable.apply(stellarator_buf::deref(&self.buf), sink)
    }
}

#[derive(Debug, Clone)]
pub struct MsgBuf<B: IoBuf> {
    pub id: PacketId,
    pub req_id: RequestId,
    pub timestamp: Option<Timestamp>,
    pub buf: Slice<B>,
}

impl<B: IoBuf> MsgBuf<B> {
    pub fn parse<'a, T: Deserialize<'a> + 'a>(&'a self) -> Result<T, Error> {
        let msg = postcard::from_bytes(stellarator_buf::deref(&self.buf))?;
        Ok(msg)
    }

    pub fn try_parse<'a, T: Msg + Deserialize<'a> + 'a>(&'a self) -> Option<Result<T, Error>> {
        if T::ID == self.id {
            return None;
        }
        Some(self.parse())
    }
}

#[derive(Debug, Clone)]
pub struct OwnedTimeSeries<B: IoBuf> {
    pub id: PacketId,
    pub req_id: RequestId,
    pub len: usize,
    /// The stretch of time the sender vouches for: it has no samples in
    /// this range other than the ones in this reply. Narrower than what was
    /// asked when a limit or the size budget cut the reply short, or when
    /// the sender doesn't hold part of the range itself; empty when it
    /// could answer nothing.
    pub covered: core::ops::Range<Timestamp>,
    pub buf: Slice<B>,
}

impl<B: IoBuf> OwnedTimeSeries<B> {
    /// Where the timestamps end and the samples begin. `len` comes off the
    /// wire, so a malformed count is an error rather than an overflow.
    fn stamps_end(&self) -> Result<usize, Error> {
        self.len
            .checked_mul(size_of::<i64>())
            .and_then(|stamps| stamps.checked_add(TimeSeries::HEAD))
            .ok_or(Error::OffsetOverflow)
    }

    pub fn timestamps(&self) -> Result<&[Timestamp], Error> {
        let end = self.stamps_end()?;
        let timestamps = stellarator_buf::deref(&self.buf)
            .get(TimeSeries::HEAD..end)
            .ok_or(Error::BufferUnderflow)?;
        Ok(<[Timestamp]>::ref_from_bytes(timestamps)?)
    }

    pub fn data(&self) -> Result<&[u8], Error> {
        let end = self.stamps_end()?;
        stellarator_buf::deref(&self.buf)
            .get(end..)
            .ok_or(Error::BufferUnderflow)
    }
}

impl<B: IoBuf> OwnedPacket<B> {
    pub fn into_buf(self) -> B {
        match self {
            Self::Msg(msg_buf) => msg_buf.buf.into_inner(),
            Self::Table(table) => table.buf.into_inner(),
            Self::TimeSeries(time_series) => time_series.buf.into_inner(),
        }
    }
}

#[derive(
    Copy,
    Clone,
    Hash,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Debug,
    IntoBytes,
    Immutable,
    FromBytes,
    KnownLayout,
    Serialize,
    Deserialize,
    Default,
    postcard_schema::Schema,
)]
#[repr(transparent)]
pub struct Timestamp(pub i64);

#[cfg(feature = "hifitime")]
impl From<Timestamp> for hifitime::Epoch {
    fn from(val: Timestamp) -> Self {
        // Integer-nanosecond path: the f64 unix-milliseconds constructors
        // lose sub-microsecond precision at present-day epochs.
        hifitime::Epoch::from_unix_duration(hifitime::Duration::from_total_nanoseconds(
            val.0 as i128 * 1000,
        ))
    }
}

#[cfg(feature = "hifitime")]
impl From<hifitime::Epoch> for Timestamp {
    fn from(epoch: hifitime::Epoch) -> Self {
        let unix = epoch.to_utc_duration() - hifitime::UNIX_REF_EPOCH.to_utc_duration();
        Timestamp((unix.total_nanoseconds() / 1000) as i64)
    }
}

impl Timestamp {
    pub const EPOCH: Timestamp = Timestamp(0);

    #[cfg(feature = "std")]
    pub fn now() -> Self {
        // std's clock panics in the browser; web-time's reads `Date.now()`.
        #[cfg(all(target_family = "wasm", feature = "web-time"))]
        return match web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH) {
            Ok(dur) => Self(dur.as_micros() as i64),
            Err(err) => Self(-(err.duration().as_micros() as i64)),
        };
        #[cfg(not(all(target_family = "wasm", feature = "web-time")))]
        std::time::SystemTime::now().into()
    }

    #[inline]
    pub const fn from_le_bytes(bytes: [u8; 8]) -> Self {
        Self(i64::from_le_bytes(bytes))
    }

    pub const fn to_le_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }
}

impl Add<Duration> for Timestamp {
    type Output = Timestamp;

    fn add(self, rhs: Duration) -> Self::Output {
        Timestamp(self.0 + rhs.as_micros() as i64)
    }
}

impl Sub<Duration> for Timestamp {
    type Output = Timestamp;

    fn sub(self, rhs: Duration) -> Self::Output {
        Timestamp(self.0 - rhs.as_micros() as i64)
    }
}

impl Sub<Timestamp> for Timestamp {
    type Output = Duration;

    fn sub(self, rhs: Timestamp) -> Self::Output {
        Duration::from_micros((self.0 - rhs.0) as u64)
    }
}

impl AddAssign<Duration> for Timestamp {
    fn add_assign(&mut self, rhs: Duration) {
        self.0 += rhs.as_micros() as i64;
    }
}

#[cfg(feature = "std")]
impl stellarator_buf::AtomicValue for Timestamp {
    type Atomic = std::sync::atomic::AtomicI64;
    type Value = i64;

    fn atomic(self) -> Self::Atomic {
        std::sync::atomic::AtomicI64::new(self.0)
    }

    fn load(atomic: &Self::Atomic, order: core::sync::atomic::Ordering) -> Self {
        Timestamp(atomic.load(order))
    }

    fn store(atomic: &Self::Atomic, val: Self, order: core::sync::atomic::Ordering) {
        atomic.store(val.0, order);
    }

    fn swap(atomic: &Self::Atomic, val: Self, order: core::sync::atomic::Ordering) -> Self {
        Timestamp(atomic.swap(val.0, order))
    }

    fn from_value(val: Self::Value) -> Self {
        Timestamp(val)
    }
}

#[cfg(feature = "std")]
impl From<std::time::SystemTime> for Timestamp {
    fn from(value: std::time::SystemTime) -> Self {
        match value.duration_since(std::time::SystemTime::UNIX_EPOCH) {
            Ok(dur) => Self(dur.as_micros() as i64),
            Err(err) => Self(-(err.duration().as_micros() as i64)),
        }
    }
}

pub trait Request {
    type Reply<B: IoBuf + Clone>: TryFromPacket<B>;
}

pub trait TryFromPacket<B: IoBuf>: Sized {
    fn try_from_packet(packet: &OwnedPacket<B>) -> Result<Self, Error>;
}

impl<M: Msg + DeserializeOwned, B: IoBuf> TryFromPacket<B> for M {
    fn try_from_packet(packet: &OwnedPacket<B>) -> Result<Self, Error> {
        match packet {
            OwnedPacket::Msg(m) if m.id == M::ID => m.parse::<M>(),
            _ => Err(Error::InvalidPacket),
        }
    }
}

impl<B: IoBuf + Clone> TryFromPacket<B> for MsgBuf<B> {
    fn try_from_packet(packet: &OwnedPacket<B>) -> Result<Self, Error> {
        match packet {
            OwnedPacket::Msg(m) => Ok(m.clone()),
            _ => Err(Error::InvalidPacket),
        }
    }
}

impl<B: IoBuf + Clone> TryFromPacket<B> for OwnedTimeSeries<B> {
    fn try_from_packet(packet: &OwnedPacket<B>) -> Result<Self, Error> {
        match packet {
            OwnedPacket::TimeSeries(m) => Ok(m.clone()),
            _ => Err(Error::InvalidPacket),
        }
    }
}

impl<B: IoBuf + Clone> TryFromPacket<B> for OwnedPacket<B> {
    fn try_from_packet(packet: &OwnedPacket<B>) -> Result<Self, Error> {
        Ok(packet.clone())
    }
}

impl<B: IoBuf + Clone> TryFromPacket<B> for OwnedTable<B> {
    fn try_from_packet(packet: &OwnedPacket<B>) -> Result<Self, Error> {
        match packet {
            OwnedPacket::Table(m) => Ok(m.clone()),
            _ => Err(Error::InvalidPacket),
        }
    }
}

impl<R: Request> Request for &'_ R {
    type Reply<B: IoBuf + Clone> = R::Reply<B>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A count off the wire too large for the buffer, or for `usize`
    /// arithmetic, is an error, never a panic.
    #[cfg(feature = "std")]
    #[test]
    fn malformed_time_series_counts_are_errors() {
        use stellarator_buf::IoBuf;
        for len in [usize::MAX, usize::MAX / 8, 4] {
            let series = OwnedTimeSeries {
                id: [0; 8],
                req_id: 0,
                len,
                covered: Timestamp(0)..Timestamp(1),
                buf: vec![0u8; TimeSeries::HEAD + 8].try_slice(..).unwrap(),
            };
            assert!(series.timestamps().is_err());
            assert!(series.data().is_err());
        }
    }

    #[test]
    fn test_padding() {
        assert_eq!(PrimType::F64.padding(1), 7);
        assert_eq!(PrimType::F64.padding(11), 5);
        assert_eq!(PrimType::F32.padding(2), 2);
        assert_eq!(PrimType::F32.padding(22), 2);
        assert_eq!(PrimType::F32.padding(0), 0);
        assert_eq!(PrimType::U8.padding(5), 0);
        assert_eq!(PrimType::U16.padding(12), 0);
        assert_eq!(PrimType::U16.padding(11), 1);
    }

    #[cfg(feature = "alloc")]
    fn test_vtable(name: &str, dim: &[u64]) -> crate::vtable::VTable {
        use crate::vtable::builder::{component, raw_field, schema, vtable};
        vtable([raw_field(
            0u32,
            dim.iter().product::<u64>() as u32 * 4,
            schema(PrimType::F32, dim, component(name)),
        )])
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn table_id_is_stable_and_schema_keyed() {
        let a = test_vtable("gps", &[3]);
        assert_eq!(table_id(&a), table_id(&test_vtable("gps", &[3])));
        assert_ne!(table_id(&a), table_id(&test_vtable("imu", &[3])));
        assert_ne!(table_id(&a), table_id(&test_vtable("gps", &[4])));
    }

    #[test]
    fn off_reserved_moves_the_protocol_row() {
        assert_eq!(off_reserved(short_id([224, 7])), short_id([223, 7]));
        assert_eq!(off_reserved(short_id([223, 7])), short_id([223, 7]));
        assert_eq!(off_reserved(short_id([1, 0])), short_id([1, 0]));
        assert_eq!(
            off_reserved([224, 7, 1, 2, 3, 4, 5, 6]),
            [223, 7, 1, 2, 3, 4, 5, 6]
        );

        let mut on_the_row = None;
        for i in 0..100_000u32 {
            let name = alloc::format!("reserved_row_probe_{i}");
            let raw = const_fnv1a_hash::fnv1a_hash_str_16_xor(&name).to_le_bytes();
            if raw[0] == 224 {
                on_the_row = Some((name, raw));
                break;
            }
        }
        let (name, raw) = on_the_row.expect("no name folds onto the reserved row");
        assert_eq!(msg_id(&name), off_reserved(short_id(raw)));
        assert_eq!(msg_id(&name)[0], 223);
    }

    const WIDE: PacketId = [1, 2, 3, 4, 5, 6, 7, 8];

    /// Parses `pkt` as a receiver does, with the length prefix still at the start of the buffer.
    #[cfg(feature = "alloc")]
    fn parse(pkt: LenPacket) -> Result<OwnedPacket<Vec<u8>>, Error> {
        OwnedPacket::parse_with_offset(pkt.inner, size_of::<u32>())
    }

    #[test]
    fn header_layout_keeps_the_body_at_byte_16() {
        assert_eq!(size_of::<PacketHeader>(), PACKET_HEADER_LEN);
        assert_eq!(core::mem::offset_of!(PacketHeader, id), 1);
        assert_eq!(core::mem::offset_of!(PacketHeader, req_id), 9);
        assert_eq!(core::mem::offset_of!(PacketHeader, _pad), 10);
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn len_packet_writes_the_wire_layout() {
        let mut pkt = LenPacket::table(WIDE, 1).with_request_id(9);
        pkt.extend_from_slice(&[0xab]);
        assert_eq!(
            pkt.inner,
            [
                13,
                0,
                0,
                0,
                PacketTy::Table as u8,
                1,
                2,
                3,
                4,
                5,
                6,
                7,
                8,
                9,
                0,
                0,
                0xab
            ]
        );
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn every_packet_type_round_trips_the_full_id() {
        let mut series = LenPacket::time_series(WIDE, TimeSeries::HEAD);
        series.extend_from_slice(&[0; TimeSeries::HEAD]);
        let packets = [
            LenPacket::msg(WIDE, 0),
            LenPacket::msg_with_timestamp(WIDE, Timestamp(5), 0),
            LenPacket::table(WIDE, 0),
            series,
        ];
        for pkt in packets {
            let parsed = parse(pkt.with_request_id(9)).expect("valid packet");
            assert_eq!(parsed.req_id(), 9);
            let id = match &parsed {
                OwnedPacket::Msg(msg) => msg.id,
                OwnedPacket::Table(table) => table.id,
                OwnedPacket::TimeSeries(series) => series.id,
            };
            assert_eq!(id, WIDE);
        }
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn aligned_writes_stay_aligned_relative_to_the_body() {
        let mut pkt = LenPacket::table(WIDE, 16);
        pkt.push_aligned(1u8);
        pkt.extend_aligned(&[2.5f64]);
        let parsed = parse(pkt).expect("valid packet");
        let OwnedPacket::Table(table) = parsed else {
            panic!("not a table");
        };
        let body = stellarator_buf::deref(&table.buf);
        assert_eq!(body.len(), 16);
        assert_eq!(body[8..], 2.5f64.to_le_bytes());
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn padding_bytes_are_ignored_on_receive() {
        let mut pkt = LenPacket::table(WIDE, 1);
        pkt.extend_from_slice(&[0xab]);
        let pad = size_of::<u32>() + core::mem::offset_of!(PacketHeader, _pad);
        pkt.inner[pad..pad + 2].fill(0xff);
        let OwnedPacket::Table(table) = parse(pkt).expect("valid packet") else {
            panic!("not a table");
        };
        assert_eq!(table.id, WIDE);
        assert_eq!(stellarator_buf::deref(&table.buf), [0xab]);
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn short_or_unknown_frames_are_rejected() {
        let mut short = LenPacket::msg(WIDE, 0);
        short
            .inner
            .truncate(size_of::<u32>() + PACKET_HEADER_LEN - 1);
        assert!(parse(short).is_err());

        let mut unknown = LenPacket::msg(WIDE, 0);
        unknown.inner[size_of::<u32>()] = 0xff;
        assert!(parse(unknown).is_err());
    }

    #[test]
    fn short_ids_keep_their_16_bit_values() {
        assert_eq!(short_id([0x34, 0x12]), [0x34, 0x12, 0, 0, 0, 0, 0, 0]);
        let fold = const_fnv1a_hash::fnv1a_hash_str_16_xor("imu").to_le_bytes();
        assert_eq!(msg_id("imu"), off_reserved(short_id(fold)));
        assert_eq!(msg_id("imu")[2..], [0; 6]);
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn table_ids_separate_vtables_the_16_bit_fold_could_not() {
        let mut folds = alloc::collections::BTreeMap::new();
        for i in 0..100_000u32 {
            let vtable = test_vtable(&alloc::format!("collide_{i}"), &[3]);
            let bytes = postcard::to_allocvec(&vtable).expect("vtable with owned buffers");
            let fold = const_fnv1a_hash::fnv1a_hash_16_xor(&bytes, None);
            let id = table_id(&vtable);
            if let Some(other) = folds.insert(fold, id) {
                assert_ne!(other, id);
                return;
            }
        }
        panic!("no 16-bit fold collision found");
    }
}
