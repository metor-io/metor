use serde::{Deserialize, Serialize};

use crate::{buf::Buf, error::Error, types::PrimType};

#[cfg(feature = "alloc")]
pub type DefaultSizeBuf = Vec<u64>;
#[cfg(not(feature = "alloc"))]
pub type DefaultSizeBuf = heapless::Vec<u64, 6>;

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Schema<S: Buf<u64> = DefaultSizeBuf> {
    prim_type: PrimType,
    #[serde(bound(deserialize = ""))]
    shape: S,
}

impl<D: Buf<u64>> Schema<D> {
    pub fn new<T, I>(prim_type: PrimType, shape: I) -> Result<Self, Error>
    where
        T: DimElem,
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        let mut data = D::default();
        let shape = shape.into_iter();
        for dim in shape {
            data.push(dim.into_u64())?;
        }
        Ok(Self {
            shape: data,
            prim_type,
        })
    }

    pub fn prim_type(&self) -> PrimType {
        self.prim_type
    }

    pub fn dim(&self) -> &[u64] {
        self.shape.as_slice()
    }

    pub fn shape(&self) -> &[usize] {
        usize_dims(self.shape.as_slice())
    }

    pub fn size(&self) -> usize {
        self.shape.as_slice().iter().copied().product::<u64>() as usize * self.prim_type.size()
    }
}

pub trait DimElem {
    fn into_u64(self) -> u64;
}

impl DimElem for u64 {
    fn into_u64(self) -> u64 {
        self
    }
}

impl DimElem for usize {
    fn into_u64(self) -> u64 {
        self as u64
    }
}

impl<T: DimElem + Copy> DimElem for &'_ T {
    fn into_u64(self) -> u64 {
        (*self).into_u64()
    }
}

/// `dim` as `usize`s. On a 64-bit target those are the same bytes. A
/// 32-bit target can't view a `u64` as one `usize` (each would read as two),
/// so there each distinct shape is copied once and kept for the life of the
/// process; a program sees few distinct shapes.
#[cfg(target_pointer_width = "64")]
pub fn usize_dims(dim: &[u64]) -> &[usize] {
    use zerocopy::{FromBytes, IntoBytes};
    <[usize]>::ref_from_bytes(dim.as_bytes()).expect("u64 and usize share a layout")
}

/// `dim` as `usize`s. On a 64-bit target those are the same bytes. A
/// 32-bit target can't view a `u64` as one `usize` (each would read as two),
/// so there each distinct shape is copied once and kept for the life of the
/// process; a program sees few distinct shapes.
#[cfg(all(not(target_pointer_width = "64"), feature = "std"))]
pub fn usize_dims(dim: &[u64]) -> &'static [usize] {
    use std::{collections::BTreeMap, sync::Mutex, vec::Vec};
    static SHAPES: Mutex<BTreeMap<Vec<u64>, &'static [usize]>> = Mutex::new(BTreeMap::new());
    let mut shapes = SHAPES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(shape) = shapes.get(dim) {
        return shape;
    }
    let shape: &'static [usize] = Vec::leak(dim.iter().map(|&d| d as usize).collect());
    shapes.insert(dim.to_vec(), shape);
    shape
}

/// `dim` as `usize`s. Without `std` a 32-bit target has nowhere to keep a
/// converted copy, and a `u64` reads as two `usize`s.
#[cfg(all(not(target_pointer_width = "64"), not(feature = "std")))]
pub fn usize_dims(_dim: &[u64]) -> &[usize] {
    unimplemented!("tensor shapes on a 32-bit target need metor-proto's `std` feature")
}
