use smallvec::SmallVec;

use crate::{
    Array, ArrayRef, ConstDim, Dim, Dyn, Elem, OwnedStorage, array::dynamic::DynBuf,
    utils::calculate_strides,
};

pub use nox_array::{ArrayView, ArrayViewMut};

pub trait ArrayViewExt<T: Elem> {
    /// Returns a dynamic [`ArrayRef`] wrapping this view with zero copies.
    fn as_array_ref(&self) -> ArrayRef<'_, T, Dyn>;

    /// Retrieves a single element by N-dimensional index.
    fn get(&self, index: &[usize]) -> T;

    /// Copies the view into an owned dynamic array.
    fn to_dyn_owned(&self) -> Array<T, Dyn>;

    /// Copies the view into an owned fixed-shape array if the shapes match.
    fn try_to_owned<D: ConstDim + Dim>(&self) -> Option<Array<T, D>>;

    /// Borrows the view as a typed [`ArrayRef`] if the runtime shape matches `D`.
    fn try_as_ref<D: Dim>(&self) -> Option<ArrayRef<'_, T, D>>;
}

impl<T: Elem> ArrayViewExt<T> for ArrayView<'_, T> {
    fn as_array_ref(&self) -> ArrayRef<'_, T, Dyn> {
        Array::from_buf(*self)
    }

    fn get(&self, index: &[usize]) -> T {
        assert_eq!(
            index.len(),
            self.shape.len(),
            "index rank {} does not match array rank {}",
            index.len(),
            self.shape.len()
        );
        for (&idx, &dim) in index.iter().zip(self.shape.iter()) {
            assert!(
                idx < dim,
                "index {:?} out of bounds for shape {:?}",
                index,
                self.shape
            );
        }
        let i: usize = calculate_strides(self.shape)
            .iter()
            .zip(index.iter())
            .map(|(s, i)| s * i)
            .sum();
        self.buf[i]
    }

    fn to_dyn_owned(&self) -> Array<T, Dyn> {
        Array::from_buf(
            DynBuf::from_shape_vec(SmallVec::from_slice(self.shape), self.buf.to_vec()).unwrap(),
        )
    }

    fn try_to_owned<D: ConstDim + Dim>(&self) -> Option<Array<T, D>> {
        if self.shape != D::DIM {
            return None;
        }
        let mut buf = D::Owned::<T>::zeroed(D::DIM);
        let dst = crate::StorageMut::as_mut_slice(&mut buf);
        if self.buf.len() != dst.len() {
            return None;
        }
        dst.copy_from_slice(self.buf);
        Some(Array::from_buf(buf))
    }

    fn try_as_ref<D: Dim>(&self) -> Option<ArrayRef<'_, T, D>> {
        D::try_ref_from_parts(self.buf, self.shape).map(Array::from_buf)
    }
}
