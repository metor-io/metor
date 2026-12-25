use alloc::{vec, vec::Vec};
use core::marker::PhantomData;

use smallvec::SmallVec;

use crate::{
    Elem,
    utils::{calculate_strides, checked_calculate_strides},
};

/// Heap-allocated buffer with runtime shape and strides for dynamic arrays.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DynBuf<T: Elem, S = Vec<T>> {
    pub(crate) storage: S,
    pub(crate) shape: SmallVec<[usize; 4]>,
    pub(crate) strides: SmallVec<[usize; 4]>,
    #[cfg_attr(feature = "serde", serde(skip))]
    _phantom: PhantomData<T>,
}

impl<T: Elem, S> DynBuf<T, S> {
    pub fn shape(&self) -> &[usize] {
        &self.shape
    }

    pub fn strides(&self) -> &[usize] {
        &self.strides
    }

    pub fn into_storage(self) -> S {
        self.storage
    }

    pub fn as_storage(&self) -> &S {
        &self.storage
    }
}

impl<T: Elem> DynBuf<T, Vec<T>> {
    pub fn from_shape_vec(shape: SmallVec<[usize; 4]>, storage: Vec<T>) -> Option<Self> {
        let expected_len = shape
            .iter()
            .try_fold(1usize, |acc, &d| acc.checked_mul(d))?;
        if expected_len != storage.len() {
            return None;
        }
        let strides = checked_calculate_strides(&shape)?;
        Some(DynBuf {
            storage,
            shape,
            strides,
            _phantom: PhantomData,
        })
    }

    pub fn zeroed(dims: &[usize]) -> Self {
        let len = dims
            .iter()
            .try_fold(1usize, |acc, &d| acc.checked_mul(d))
            .expect("array shape element count overflow");
        let strides = calculate_strides(dims);
        let shape = SmallVec::from_slice(dims);
        let storage = vec![T::default(); len];
        Self {
            storage,
            shape,
            strides,
            _phantom: PhantomData,
        }
    }
}
