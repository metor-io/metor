//! Unified N-dimensional array parameterized by element type, dimension, and storage.
use alloc::vec::Vec;
use approx::{AbsDiffEq, RelativeEq};
use core::{
    cmp, fmt, iter,
    iter::Sum,
    marker::PhantomData,
    mem::MaybeUninit,
    ops::{Add, AddAssign, Div, DivAssign, Index, IndexMut, Mul, MulAssign, Neg, Sub, SubAssign},
};
use faer::{
    MatMut, Par,
    linalg::{
        cholesky::llt::factor::{LltRegularization, cholesky_in_place, cholesky_in_place_scratch},
        lu::partial_pivoting::{factor::lu_in_place_scratch, inverse::inverse_scratch},
    },
    reborrow::ReborrowMut,
};
use smallvec::SmallVec;

use crate::{
    ArrayShape, BroadcastDim, BroadcastedDim, Const, ConstDim, Dim, DimGet, DimRow, DotDim,
    DotElem, DottedOutput, Dyn, Elem, Error, Field, MappableDim, NonScalarDim, NonTupleDim,
    Primitive, RealField, RowDim, ScalarDim, ShapeConstraint, SquareDim, TransposeDim,
    TransposedDim, utils::calculate_strides,
};

pub mod dynamic;
mod storage;
mod view;

pub use dynamic::DynBuf;
pub use storage::{OwnedStorage, Storage, StorageMut};
pub use view::{ArrayView, ArrayViewExt, ArrayViewMut};

/// Borrowed immutable view of an [`Array`] with dimension `D`.
pub type ArrayRef<'a, T, D = Dyn> = Array<T, D, <D as Dim>::Ref<'a, T>>;

/// Borrowed mutable view of an [`Array`] with dimension `D`.
pub type ArrayMut<'a, T, D = Dyn> = Array<T, D, <D as Dim>::Mut<'a, T>>;

/// 0-dimensional scalar [`Array`].
pub type Scalar<T, S = T> = Array<T, ScalarDim, S>;

/// An N-dimensional array with element type `T`, shape `D`, and backing storage `S`.
///
/// By default `S` is the owned storage for `D` (stack arrays for fixed dimensions,
/// [`DynBuf`] for dynamic dimensions). Passing a borrowed storage yields [`ArrayRef`]
/// or [`ArrayMut`], which support the same operations without copying.
#[repr(transparent)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[derive(zerocopy::IntoBytes, zerocopy::Immutable, zerocopy::KnownLayout, zerocopy::FromBytes)]
pub struct Array<T: Elem, D: Dim, S = <D as Dim>::Owned<T>> {
    #[cfg_attr(
        feature = "serde",
        serde(bound(
            deserialize = "S: serde::Deserialize<'de>",
            serialize = "S: serde::Serialize"
        ))
    )]
    pub buf: S,
    pub(crate) phantom: PhantomData<(T, D)>,
}

impl<T: Elem, D: Dim, S: Clone> Clone for Array<T, D, S> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            buf: self.buf.clone(),
            phantom: PhantomData,
        }
    }
}

impl<T: Elem, D: Dim, S: Copy> Copy for Array<T, D, S> {}

impl<T: Elem, D: Dim, S: Default> Default for Array<T, D, S> {
    #[inline]
    fn default() -> Self {
        Self {
            buf: S::default(),
            phantom: PhantomData,
        }
    }
}

impl<T: Elem, D: Dim, S: fmt::Debug> fmt::Debug for Array<T, D, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.buf.fmt(f)
    }
}

impl<T: Elem + PartialEq, D: Dim, S1: Storage<T, D>, S2: Storage<T, D>> PartialEq<Array<T, D, S2>>
    for Array<T, D, S1>
{
    #[inline]
    fn eq(&self, other: &Array<T, D, S2>) -> bool {
        self.shape() == other.shape() && self.as_slice() == other.as_slice()
    }
}

impl<T: AbsDiffEq + Elem, D: Dim, S1: Storage<T, D>, S2: Storage<T, D>> AbsDiffEq<Array<T, D, S2>>
    for Array<T, D, S1>
where
    T::Epsilon: Elem,
{
    type Epsilon = T::Epsilon;

    fn default_epsilon() -> Self::Epsilon {
        T::default_epsilon()
    }

    fn abs_diff_eq(&self, other: &Array<T, D, S2>, epsilon: Self::Epsilon) -> bool {
        self.shape() == other.shape() && self.as_slice().abs_diff_eq(other.as_slice(), epsilon)
    }
}

impl<T: RelativeEq + Elem, D: Dim, S1: Storage<T, D>, S2: Storage<T, D>> RelativeEq<Array<T, D, S2>>
    for Array<T, D, S1>
where
    T::Epsilon: Elem,
{
    fn default_max_relative() -> Self::Epsilon {
        T::default_max_relative()
    }

    fn relative_eq(
        &self,
        other: &Array<T, D, S2>,
        epsilon: Self::Epsilon,
        max_relative: Self::Epsilon,
    ) -> bool {
        self.shape() == other.shape()
            && self
                .as_slice()
                .relative_eq(other.as_slice(), epsilon, max_relative)
    }
}

impl<T: Field, D: Dim> Sum for Array<T, D>
where
    ShapeConstraint: BroadcastDim<D, D, Output = D>,
{
    fn sum<I: Iterator<Item = Self>>(mut iter: I) -> Self {
        if let Some(first) = iter.next() {
            iter.fold(first, |acc, x| acc + x)
        } else {
            panic!("Cannot compute `sum` of empty iterator.")
        }
    }
}

// --- Core constructors & accessors ---

impl<T: Elem, D: Dim, S> Array<T, D, S> {
    #[inline]
    pub const fn from_buf(buf: S) -> Self {
        Self {
            buf,
            phantom: PhantomData,
        }
    }

    #[inline]
    pub fn into_buf(self) -> S {
        self.buf
    }

    #[inline]
    pub fn cast_dyn<D2: Dim>(self) -> Array<T, D2, S>
    where
        S: Storage<T, D2>,
    {
        Array {
            buf: self.buf,
            phantom: PhantomData,
        }
    }
}

impl<T: Elem, D: Dim> Array<T, D> {
    pub fn zeroed(dims: &[usize]) -> Self {
        Self::from_buf(D::Owned::<T>::zeroed(dims))
    }

    pub fn from_scalars(iter: impl IntoIterator<Item = T>) -> Self
    where
        D: ConstDim,
        T: Field,
    {
        Self::from_scalars_with_shape(iter, D::DIM)
    }

    pub fn from_scalars_with_shape(iter: impl IntoIterator<Item = T>, shape: &[usize]) -> Self
    where
        T: Field,
    {
        let mut out = Self::zeroed(shape);
        for (dst, src) in out
            .as_mut_slice()
            .iter_mut()
            .zip(iter.into_iter().chain(iter::repeat(T::ZERO)))
        {
            *dst = src;
        }
        out
    }

    pub fn eye() -> Self
    where
        D: SquareDim + ConstDim,
        T: Field,
    {
        let mut out = Self::zeroed(D::DIM);
        let n = D::order(D::DIM);
        let buf = out.as_mut_slice();
        for i in 0..n {
            buf[i * n + i] = T::ONE;
        }
        out
    }

    pub fn from_diag<S: Storage<T, D::SideDim>>(diag: Array<T, D::SideDim, S>) -> Self
    where
        D: SquareDim,
        T: Field,
    {
        let n = diag.shape()[0];
        let mut out = Self::zeroed(&[n, n]);
        let src = diag.as_slice();
        let dst = out.as_mut_slice();
        for i in 0..n {
            dst[i * n + i] = src[i];
        }
        out
    }
}

impl<T: Field, D: Dim + NonScalarDim + ConstDim> Array<T, D> {
    pub fn zeros() -> Self {
        let mut out = Self::zeroed(D::DIM);
        out.as_mut_slice().fill(T::ZERO);
        out
    }

    pub fn ones() -> Self {
        let mut out = Self::zeroed(D::DIM);
        out.as_mut_slice().fill(T::ONE);
        out
    }
}

impl<T: Elem> Array<T, Dyn> {
    pub fn from_shape_vec(shape: SmallVec<[usize; 4]>, storage: Vec<T>) -> Option<Self> {
        DynBuf::from_shape_vec(shape, storage).map(Self::from_buf)
    }
}

impl<'a, T: Elem, D: Dim> ArrayRef<'a, T, D> {
    pub fn try_from_view(view: ArrayView<'a, T>) -> Option<Self> {
        D::try_ref_from_parts(view.buf, view.shape).map(Array::from_buf)
    }

    pub fn try_from_slice(slice: &'a [T]) -> Option<Self>
    where
        D: ConstDim,
    {
        D::try_ref_from_parts(slice, D::DIM).map(Array::from_buf)
    }
}

impl<'a, T: Elem, D: Dim> ArrayMut<'a, T, D> {
    pub fn try_from_view_mut(view: ArrayViewMut<'a, T>) -> Option<Self> {
        D::try_mut_from_parts(view.buf, view.shape).map(Array::from_buf)
    }

    pub fn try_from_slice_mut(slice: &'a mut [T]) -> Option<Self>
    where
        D: ConstDim,
    {
        D::try_mut_from_parts(slice, D::DIM).map(Array::from_buf)
    }
}

impl<T: Elem, D: Dim, S: Storage<T, D>> Array<T, D, S> {
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        self.buf.as_slice()
    }

    #[inline]
    pub fn shape(&self) -> &[usize] {
        self.buf.shape()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.buf.as_slice().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.as_slice().is_empty()
    }

    #[inline]
    pub fn as_ref(&self) -> ArrayRef<'_, T, D> {
        Array::from_buf(self.buf.as_ref())
    }

    #[inline]
    pub fn view(&self) -> ArrayView<'_, T> {
        ArrayView {
            buf: self.as_slice(),
            shape: self.shape(),
        }
    }

    pub fn to_owned(&self) -> Array<T, D> {
        let mut out = Array::<T, D>::zeroed(self.shape());
        out.as_mut_slice().copy_from_slice(self.as_slice());
        out
    }

    pub fn to_dyn(&self) -> Array<T, Dyn> {
        let shape = SmallVec::from_slice(self.shape());
        let buf = DynBuf::from_shape_vec(shape, self.as_slice().to_vec()).unwrap();
        Array::from_buf(buf)
    }

    #[inline]
    pub fn get(&self, index: D::Index) -> T
    where
        D: DimGet,
    {
        let i = D::linear_index(index, self.shape());
        self.as_slice()[i]
    }

    pub fn get_nd(&self, index: &[usize]) -> T {
        let shape = self.shape();
        assert_eq!(
            index.len(),
            shape.len(),
            "index rank {} does not match array rank {}",
            index.len(),
            shape.len()
        );
        for (&idx, &dim) in index.iter().zip(shape.iter()) {
            assert!(
                idx < dim,
                "index {:?} out of bounds for shape {:?}",
                index,
                shape
            );
        }
        let strides = calculate_strides(shape);
        let flat: usize = strides.iter().zip(index.iter()).map(|(s, i)| s * i).sum();
        self.as_slice()[flat]
    }

    /// Zero-copy view of row `index` along axis 0.
    pub fn row(&self, index: usize) -> ArrayRef<'_, T, RowDim<D>>
    where
        ShapeConstraint: DimRow<D>,
    {
        let shape = self.shape();
        let rows = shape[0];
        assert!(index < rows, "row index {index} out of bounds for {rows}");
        let row_shape = &shape[1..];
        let row_len: usize = row_shape.iter().copied().product();
        let start = index * row_len;
        let slice = &self.as_slice()[start..start + row_len];
        Array::from_buf(
            RowDim::<D>::try_ref_from_parts(slice, row_shape).expect("row shape matches RowDim"),
        )
    }

    /// Zero-copy iterator over rows along axis 0.
    pub fn rows_iter(&self) -> impl ExactSizeIterator<Item = ArrayRef<'_, T, RowDim<D>>> + '_
    where
        ShapeConstraint: DimRow<D>,
    {
        let len = self.shape()[0];
        (0..len).map(move |i| self.row(i))
    }

    pub fn fixed_slice<D2: Dim + ConstDim>(&self, offsets: &[usize]) -> Array<T, D2> {
        let mut out = Array::<T, D2>::zeroed(D2::DIM);
        let in_dim = self.shape();
        assert_eq!(
            in_dim.len(),
            D2::DIM.len(),
            "source array rank is different than slice array"
        );
        assert_eq!(
            offsets.len(),
            in_dim.len(),
            "offsets rank {} does not match array rank {}",
            offsets.len(),
            in_dim.len()
        );
        for ((&out_dim, &in_dim), &offset) in D2::DIM.iter().zip(in_dim.iter()).zip(offsets.iter())
        {
            assert!(
                offset.checked_add(out_dim).is_some_and(|end| end <= in_dim),
                "slice out of bounds {:?}",
                offsets
            );
        }
        let iter = self.offset_iter(offsets);
        let iter = StrideIterator {
            buf: iter.buf,
            stride: iter.stride,
            indexes: iter.indexes,
            offsets: iter.offsets,
            dims: D2::DIM,
            phantom: PhantomData,
            bump_index: false,
            done: D2::DIM.contains(&0),
        };
        for (a, out) in iter.zip(out.as_mut_slice().iter_mut()) {
            *out = *a;
        }
        out
    }

    pub fn reshape<D2: Dim + ConstDim>(&self) -> Array<T, D2> {
        self.reshape_with_shape(D2::DIM)
    }

    pub fn reshape_with_shape<D2: Dim>(&self, shape: &[usize]) -> Array<T, D2> {
        let mut out = Array::<T, D2>::zeroed(shape);
        assert_eq!(
            self.as_slice().len(),
            out.as_mut_slice().len(),
            "cannot reshape array of {} elements into shape {:?}",
            self.as_slice().len(),
            shape
        );
        out.as_mut_slice().copy_from_slice(self.as_slice());
        out
    }

    pub fn broadcast<D2: Dim + ConstDim>(&self) -> Array<T, BroadcastedDim<D, D2>>
    where
        ShapeConstraint: BroadcastDim<D, D2>,
    {
        self.broadcast_with_shape(D2::const_dim())
    }

    pub fn broadcast_with_shape<D2: Dim>(
        &self,
        mut broadcast_dims: impl AsMut<[usize]> + AsRef<[usize]> + Clone,
    ) -> Array<T, BroadcastedDim<D, D2>>
    where
        ShapeConstraint: BroadcastDim<D, D2>,
    {
        let d1 = self.shape();
        if !cobroadcast_dims(broadcast_dims.as_mut(), d1) {
            panic!(
                "cannot broadcast shape {:?} to {:?}",
                d1,
                broadcast_dims.as_ref()
            );
        }
        let mut out = Array::<T, BroadcastedDim<D, D2>>::zeroed(broadcast_dims.as_ref());
        if broadcast_dims.as_ref().is_empty() {
            out.as_mut_slice().copy_from_slice(&self.as_slice()[..1]);
            return out;
        }
        for (a, dst) in self
            .broadcast_iter(broadcast_dims)
            .unwrap()
            .zip(out.as_mut_slice().iter_mut())
        {
            *dst = *a;
        }
        out
    }

    /// Concatenates two arrays along axis 0 into output dimension `DOut`.
    pub fn concat<D2: Dim, DOut: Dim, S2: Storage<T, D2>>(
        &self,
        right: &Array<T, D2, S2>,
    ) -> Array<T, DOut> {
        let d1 = self.shape();
        let d2 = right.shape();
        assert!(!d1.is_empty(), "cannot concat 0-dimensional arrays");
        assert_eq!(d1.len(), d2.len(), "concat requires matching ranks");
        assert!(
            d1[1..] == d2[1..],
            "concat trailing dims mismatch: {:?} vs {:?}",
            d1,
            d2
        );
        let mut out_dims: SmallVec<[usize; 4]> = SmallVec::from_slice(d1);
        out_dims[0] = out_dims[0]
            .checked_add(d2[0])
            .expect("concat output dimension overflow");
        let mut out = Array::<T, DOut>::zeroed(&out_dims);
        assert_eq!(
            out.shape(),
            out_dims.as_slice(),
            "concat output dimension mismatch: expected {:?}, got {:?}",
            out_dims,
            out.shape()
        );
        let left_len = self.as_slice().len();
        out.as_mut_slice()[..left_len].copy_from_slice(self.as_slice());
        out.as_mut_slice()[left_len..].copy_from_slice(right.as_slice());
        out
    }

    pub fn transpose(&self) -> Array<T, TransposedDim<D>>
    where
        ShapeConstraint: TransposeDim<D>,
    {
        let mut dim = self.buf.dim_shape();
        dim.as_mut().swap(0, 1);
        let mut out = Array::<T, TransposedDim<D>>::zeroed(dim.as_ref());
        for (a, dst) in self.transpose_iter().zip(out.as_mut_slice().iter_mut()) {
            *dst = *a;
        }
        out
    }

    pub fn transpose_iter(&self) -> impl Iterator<Item = &'_ T> {
        let mut dims = self.buf.dim_shape();
        dims.as_mut().reverse();
        let done = dims.as_ref().contains(&0);
        let stride = RevStridesIter(self.buf.strides());
        let mut indexes = dims.clone();
        for index in indexes.as_mut().iter_mut() {
            *index = 0;
        }
        StrideIterator {
            buf: self.as_slice(),
            stride,
            offsets: indexes.clone(),
            indexes,
            dims,
            phantom: PhantomData,
            bump_index: false,
            done,
        }
    }

    pub fn offset_iter<'o>(
        &self,
        offsets: &'o [usize],
    ) -> StrideIterator<
        '_,
        T,
        impl StridesIter,
        impl AsRef<[usize]> + AsMut<[usize]> + Clone,
        impl AsRef<[usize]>,
        &'o [usize],
    > {
        let dims = self.buf.dim_shape();
        let done = dims.as_ref().contains(&0);
        let stride = self.buf.strides();
        let mut indexes = dims.clone();
        for (offset, index) in offsets
            .iter()
            .copied()
            .chain(iter::repeat(0))
            .zip(indexes.as_mut().iter_mut())
        {
            *index = offset;
        }
        StrideIterator {
            buf: self.as_slice(),
            stride,
            indexes,
            offsets,
            dims,
            phantom: PhantomData,
            bump_index: false,
            done,
        }
    }

    pub fn broadcast_iter<'a>(
        &'a self,
        new_dims: impl AsMut<[usize]> + AsRef<[usize]> + Clone + 'a,
    ) -> Option<impl Iterator<Item = &'a T>> {
        let existing_dims = self.buf.dim_shape();
        let existing_strides = self.buf.strides();
        let mut new_strides = new_dims.clone();
        for s in new_strides.as_mut().iter_mut() {
            *s = 0;
        }
        let done = new_dims.as_ref().contains(&0);
        let out_dims = new_dims.clone();
        let mut indexes = new_dims.clone();
        for i in indexes.as_mut().iter_mut() {
            *i = 0;
        }
        for ((dim, existing_stride), (i, new_dim)) in existing_dims
            .as_ref()
            .iter()
            .rev()
            .zip(existing_strides.as_ref().iter().rev())
            .zip(new_dims.as_ref().iter().enumerate().rev())
        {
            if dim == new_dim {
                new_strides.as_mut()[i] = *existing_stride;
            } else if *dim == 1 {
                new_strides.as_mut()[i] = 0;
            } else {
                return None;
            }
        }
        Some(StrideIterator {
            buf: self.as_slice(),
            stride: new_strides,
            offsets: indexes.clone(),
            indexes,
            dims: out_dims,
            phantom: PhantomData,
            bump_index: false,
            done,
        })
    }

    pub fn map<T2: Elem, D2: Dim, S2: Storage<T2, D2>>(
        &self,
        func: impl Fn(ArrayRef<'_, T, D::ElemDim>) -> Array<T2, D2, S2>,
    ) -> Array<T2, D::MappedDim<D2>>
    where
        D: MappableDim,
        D::MappedDim<D2>: Dim,
    {
        let dim = self.shape();
        let len = dim[0];
        let elem_dim = &dim[1..];
        let elem_size: usize = elem_dim.iter().copied().product();
        #[allow(clippy::type_complexity)]
        let mut out: Option<(SmallVec<[usize; 4]>, Array<T2, D::MappedDim<D2>>)> = None;
        for (i, chunk) in self.as_slice().chunks_exact(elem_size).enumerate() {
            let elem = Array::from_buf(
                D::ElemDim::try_ref_from_parts(chunk, elem_dim).expect("chunk matches ElemDim"),
            );
            let new_elem = func(elem);
            let new_elem_dim = new_elem.shape();
            let (out_elem_dim, arr) = out.get_or_insert_with(|| {
                let out_dim = <D::MappedDim<D2> as Dim>::Shape::from_len_elem(len, 0, new_elem_dim);
                (
                    SmallVec::from_slice(new_elem_dim),
                    Array::<T2, D::MappedDim<D2>>::zeroed(out_dim.as_ref()),
                )
            });
            assert_eq!(
                out_elem_dim.as_slice(),
                new_elem_dim,
                "map must return the same dimension elements"
            );
            let out_elem_size: usize = out_elem_dim.iter().copied().product();
            arr.as_mut_slice()[i * out_elem_size..(i + 1) * out_elem_size]
                .copy_from_slice(new_elem.as_slice());
        }
        out.expect("map requires non-empty outer dimension").1
    }

    pub fn outer<D2, S2>(&self, other: &Array<T, D2, S2>) -> Array<T, (D, D2)>
    where
        T: Field,
        (D, D2): Dim,
        D: NonTupleDim + NonScalarDim,
        D2: Dim + NonTupleDim + NonScalarDim,
        S2: Storage<T, D2>,
    {
        let a = self.as_slice();
        let b = other.as_slice();
        let m = a.len();
        let n = b.len();
        let mut out = Array::<T, (D, D2)>::zeroed(&[m, n]);
        let dst = out.as_mut_slice();
        for (i, &ai) in a.iter().enumerate() {
            let row = &mut dst[i * n..(i + 1) * n];
            for (d, &bj) in row.iter_mut().zip(b.iter()) {
                *d = ai * bj;
            }
        }
        out
    }

    pub fn try_lu_inverse(&self) -> Result<Array<T, D>, Error>
    where
        T: RealField,
        D: SquareDim,
    {
        let mut out = self.to_owned();
        out.try_lu_inverse_mut()?;
        Ok(out)
    }

    pub fn try_cholesky(&self) -> Result<Array<T, D>, Error>
    where
        T: RealField,
        D: SquareDim,
    {
        let mut out = self.to_owned();
        out.try_cholesky_mut()?;
        Ok(out)
    }

    pub fn atan2<S2: Storage<T, D>>(&self, other: &Array<T, D, S2>) -> Array<T, D>
    where
        T: RealField,
    {
        assert_eq!(self.shape(), other.shape());
        let mut out = Array::<T, D>::zeroed(self.shape());
        for ((&a, &b), dst) in self
            .as_slice()
            .iter()
            .zip(other.as_slice().iter())
            .zip(out.as_mut_slice().iter_mut())
        {
            *dst = a.atan2(b);
        }
        out
    }
}

// --- Mutable operations (work on both owned Array and borrowed ArrayMut) ---

impl<T: Elem, D: Dim, S: StorageMut<T, D>> Array<T, D, S> {
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.buf.as_mut_slice()
    }

    #[inline]
    pub fn as_mut(&mut self) -> ArrayMut<'_, T, D> {
        Array::from_buf(self.buf.as_mut())
    }

    #[inline]
    pub fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        self.buf.view_mut()
    }

    #[inline]
    pub fn get_mut(&mut self, index: D::Index) -> &mut T
    where
        D: DimGet,
    {
        let i = D::linear_index(index, self.shape());
        &mut self.as_mut_slice()[i]
    }

    pub fn get_nd_mut(&mut self, index: &[usize]) -> &mut T {
        let shape = self.shape();
        assert_eq!(
            index.len(),
            shape.len(),
            "index rank {} does not match array rank {}",
            index.len(),
            shape.len()
        );
        for (&idx, &dim) in index.iter().zip(shape.iter()) {
            assert!(
                idx < dim,
                "index {:?} out of bounds for shape {:?}",
                index,
                shape
            );
        }
        let strides = calculate_strides(shape);
        let flat: usize = strides.iter().zip(index.iter()).map(|(s, i)| s * i).sum();
        &mut self.as_mut_slice()[flat]
    }

    pub fn offset_iter_mut<'o>(
        &mut self,
        offsets: &'o [usize],
    ) -> StrideIteratorMut<
        '_,
        T,
        impl StridesIter,
        impl AsMut<[usize]> + AsRef<[usize]> + Clone + '_,
        impl AsRef<[usize]>,
        &'o [usize],
    > {
        let dims = self.buf.dim_shape();
        let done = dims.as_ref().contains(&0);
        let stride = self.buf.strides();
        let mut indexes = dims.clone();
        for (offset, index) in offsets
            .iter()
            .copied()
            .chain(iter::repeat(0))
            .zip(indexes.as_mut().iter_mut())
        {
            *index = offset;
        }
        StrideIteratorMut {
            buf: self.as_mut_slice(),
            stride,
            indexes,
            offsets,
            dims,
            phantom: PhantomData,
            bump_index: false,
            done,
        }
    }

    /// Returns an iterator yielding the N-dimensional index and a mutable reference to each element.
    pub fn indexed_iter_mut(&mut self) -> impl Iterator<Item = (D::Shape, &mut T)> {
        let dims = self.buf.dim_shape();
        let mut cur = dims.clone();
        for x in cur.as_mut().iter_mut() {
            *x = 0;
        }
        self.as_mut_slice().iter_mut().map(move |elem| {
            let idx = cur.clone();
            let dims_s = dims.as_ref();
            let cur_s = cur.as_mut();
            for (c, &d) in cur_s.iter_mut().zip(dims_s.iter()).rev() {
                *c += 1;
                if *c < d {
                    break;
                }
                *c = 0;
            }
            (idx, elem)
        })
    }

    pub fn try_lu_inverse_mut(&mut self) -> Result<(), Error>
    where
        T: RealField,
        D: SquareDim,
    {
        let shape = self.shape();
        if shape.len() != 2 || shape[0] != shape[1] {
            return Err(Error::NonSquareMatrix);
        }
        let n = D::order(shape);
        let expected = n.checked_mul(n).ok_or(Error::SizeOverflow)?;
        if self.as_slice().len() != expected {
            return Err(Error::NonSquareMatrix);
        }
        let mut inv = self.to_owned();
        lu_inverse(inv.as_mut_slice(), self.as_slice(), n)?;
        self.as_mut_slice().copy_from_slice(inv.as_slice());
        Ok(())
    }

    pub fn try_cholesky_mut(&mut self) -> Result<(), Error>
    where
        T: RealField,
        D: SquareDim,
    {
        let shape = self.shape();
        if shape.len() != 2 || shape[0] != shape[1] {
            return Err(Error::NonSquareMatrix);
        }
        let n = D::order(shape);
        let expected = n.checked_mul(n).ok_or(Error::SizeOverflow)?;
        if self.as_slice().len() != expected {
            return Err(Error::NonSquareMatrix);
        }
        if !self.as_slice().iter().all(|x| x.is_finite()) {
            return Err(Error::NonFinite);
        }
        if n == 0 {
            return Ok(());
        }
        cholesky_faer(self.as_mut_slice(), n)?;
        let buf = self.as_mut_slice();
        for i in 0..n {
            for j in i + 1..n {
                buf[i * n + j] = T::ZERO;
            }
        }
        Ok(())
    }
}

// --- Indexing traits ---

impl<T: Elem, D: DimGet, S: Storage<T, D>> Index<D::Index> for Array<T, D, S> {
    type Output = T;

    #[inline]
    fn index(&self, index: D::Index) -> &Self::Output {
        let i = D::linear_index(index, self.shape());
        &self.as_slice()[i]
    }
}

impl<T: Elem, D: DimGet, S: StorageMut<T, D>> IndexMut<D::Index> for Array<T, D, S> {
    #[inline]
    fn index_mut(&mut self, index: D::Index) -> &mut Self::Output {
        let i = D::linear_index(index, self.shape());
        &mut self.as_mut_slice()[i]
    }
}

// --- Concat / Stack ---

impl<T: Elem, D2: Dim> Array<T, D2> {
    /// Concatenates or stacks multiple arrays (owned or borrowed) along `dim`.
    pub fn concat_many<D1: Dim, S1: Storage<T, D1>, I: IntoIterator<Item = Array<T, D1, S1>>>(
        args: I,
        dim: usize,
    ) -> Result<Array<T, D2>, Error>
    where
        I::IntoIter: ExactSizeIterator,
    {
        let args = args.into_iter();
        let len = args.len();
        if D1::is_scalar() {
            if dim != 0 {
                return Err(Error::InvalidConcatDims);
            }
            let mut out = Array::<T, D2>::zeroed(&[len]);
            if out.shape() != [len] || out.as_slice().len() != len {
                return Err(Error::InvalidConcatDims);
            }
            let mut out_iter = out.as_mut_slice().iter_mut();
            for arg in args {
                for (a, b) in arg.as_slice().iter().zip(&mut out_iter) {
                    *b = *a;
                }
            }
            Ok(out)
        } else {
            if len == 0 {
                return Err(Error::InvalidConcatDims);
            }
            let mut first_shape: Option<SmallVec<[usize; 4]>> = None;
            let mut out: Option<Array<T, D2>> = None;
            let mut offset = 0usize;
            for arg in args {
                let arg_shape = arg.shape();
                if let Some(ref expected) = first_shape {
                    if arg_shape != expected.as_slice() {
                        return Err(Error::InvalidConcatDims);
                    }
                } else {
                    let out_shape = D2::Shape::try_from_len_elem(len, dim, arg_shape)
                        .ok_or(Error::InvalidConcatDims)?;
                    out_shape
                        .as_ref()
                        .iter()
                        .try_fold(1usize, |acc, &d| acc.checked_mul(d))
                        .ok_or(Error::InvalidConcatDims)?;
                    let arr = Array::<T, D2>::zeroed(out_shape.as_ref());
                    if arr.shape() != out_shape.as_ref() {
                        return Err(Error::InvalidConcatDims);
                    }
                    first_shape = Some(SmallVec::from_slice(arg_shape));
                    out = Some(arr);
                }
                let out = out.as_mut().unwrap();
                let mut current_offsets = out.buf.dim_shape();
                let mut elem_shape = out.buf.dim_shape();
                if dim >= elem_shape.as_ref().len() {
                    return Err(Error::InvalidConcatDims);
                }
                for x in elem_shape.as_mut() {
                    *x = 1;
                }
                let start = elem_shape
                    .as_ref()
                    .len()
                    .checked_sub(arg_shape.len())
                    .ok_or(Error::InvalidConcatDims)?;
                elem_shape
                    .as_mut()
                    .get_mut(start..)
                    .ok_or(Error::InvalidConcatDims)?
                    .copy_from_slice(arg_shape);
                let offset_delta = elem_shape.as_ref()[dim];

                for (i, a) in current_offsets.as_mut().iter_mut().enumerate() {
                    *a = if i == dim { offset } else { 0 };
                }
                let done = elem_shape.as_ref().contains(&0);
                let iter = out.offset_iter_mut(current_offsets.as_ref());
                let iter = StrideIteratorMut {
                    buf: iter.buf,
                    stride: iter.stride,
                    indexes: iter.indexes,
                    offsets: &current_offsets,
                    dims: elem_shape,
                    phantom: PhantomData,
                    bump_index: false,
                    done,
                };
                for (dst, &src) in iter.zip(arg.as_slice().iter()) {
                    *dst = src;
                }
                offset = offset
                    .checked_add(offset_delta)
                    .ok_or(Error::InvalidConcatDims)?;
            }
            out.ok_or(Error::InvalidConcatDims)
        }
    }

    /// Concatenates arrays along `dim`, panicking on invalid dimensions.
    pub fn concat_in_dim<D1: Dim, S1: Storage<T, D1>, I: IntoIterator<Item = Array<T, D1, S1>>>(
        args: I,
        dim: usize,
    ) -> Array<T, D2>
    where
        I::IntoIter: ExactSizeIterator,
    {
        Self::concat_many(args, dim).unwrap()
    }

    /// Stacks arrays along `dim`, panicking on invalid dimensions.
    pub fn stack<D1: Dim, S1: Storage<T, D1>, I: IntoIterator<Item = Array<T, D1, S1>>>(
        args: I,
        dim: usize,
    ) -> Array<T, D2>
    where
        I::IntoIter: ExactSizeIterator,
    {
        Self::concat_many(args, dim).unwrap()
    }
}

// --- Dot product ---

impl<T: DotElem, D1: Dim, S1: Storage<T, D1>> Array<T, D1, S1> {
    /// The matrix product, or the dot product of two vectors. Integers wrap.
    #[inline]
    pub fn dot<D2: Dim, S2: Storage<T, D2>>(
        &self,
        right: &Array<T, D2, S2>,
    ) -> DottedOutput<T, D1, D2>
    where
        ShapeConstraint: DotDim<D1, D2>,
    {
        ShapeConstraint::dot(self, right)
    }
}

// --- Elementwise binary arithmetic ---

macro_rules! impl_binary_op {
    ($op:tt, $trait:ident, $method:ident, $assign_trait:ident, $assign_method:ident) => {
        impl<T: Elem + $trait<Output = T>, D1: Dim, S1: Storage<T, D1>> Array<T, D1, S1> {
            fn $method<D2: Dim, S2: Storage<T, D2>>(
                &self,
                rhs: &Array<T, D2, S2>,
            ) -> Array<T, BroadcastedDim<D1, D2>>
            where
                ShapeConstraint: BroadcastDim<D1, D2>,
            {
                let d1 = self.shape();
                let d2 = rhs.shape();

                // Fast path: identical shapes (covers all fixed Vec/Mat ops without striding).
                if d1 == d2 {
                    let mut out = Array::<T, BroadcastedDim<D1, D2>>::zeroed(d1);
                    for ((&a, &b), dst) in self
                        .as_slice()
                        .iter()
                        .zip(rhs.as_slice().iter())
                        .zip(out.as_mut_slice().iter_mut())
                    {
                        *dst = a $op b;
                    }
                    return out;
                }

                // General broadcasting path.
                let mut broadcast_dims = match d1.len().cmp(&d2.len()) {
                    cmp::Ordering::Less | cmp::Ordering::Equal => {
                        let mut dims = SmallVec::<[usize; 4]>::from_slice(d2);
                        assert!(
                            cobroadcast_dims(&mut dims, d1),
                            "unbroadcastable shapes {:?} and {:?}",
                            d1,
                            d2
                        );
                        dims
                    }
                    cmp::Ordering::Greater => {
                        let mut dims = SmallVec::<[usize; 4]>::from_slice(d1);
                        assert!(
                            cobroadcast_dims(&mut dims, d2),
                            "unbroadcastable shapes {:?} and {:?}",
                            d1,
                            d2
                        );
                        dims
                    }
                };
                let mut out = Array::<T, BroadcastedDim<D1, D2>>::zeroed(&broadcast_dims);
                for ((&a, &b), dst) in self
                    .broadcast_iter(broadcast_dims.clone())
                    .unwrap()
                    .zip(rhs.broadcast_iter(broadcast_dims.clone()).unwrap())
                    .zip(out.as_mut_slice().iter_mut())
                {
                    *dst = a $op b;
                }
                let _ = &mut broadcast_dims;
                out
            }
        }

        impl<T, D1, D2, S1, S2> $trait<Array<T, D2, S2>> for Array<T, D1, S1>
        where
            T: Elem + $trait<Output = T>,
            D1: Dim,
            D2: Dim,
            S1: Storage<T, D1>,
            S2: Storage<T, D2>,
            ShapeConstraint: BroadcastDim<D1, D2>,
        {
            type Output = Array<T, BroadcastedDim<D1, D2>>;

            #[inline]
            fn $method(self, rhs: Array<T, D2, S2>) -> Self::Output {
                Array::$method(&self, &rhs)
            }
        }

        impl<T, D1, D2, S1, S2> $trait<&Array<T, D2, S2>> for Array<T, D1, S1>
        where
            T: Elem + $trait<Output = T>,
            D1: Dim,
            D2: Dim,
            S1: Storage<T, D1>,
            S2: Storage<T, D2>,
            ShapeConstraint: BroadcastDim<D1, D2>,
        {
            type Output = Array<T, BroadcastedDim<D1, D2>>;

            #[inline]
            fn $method(self, rhs: &Array<T, D2, S2>) -> Self::Output {
                Array::$method(&self, rhs)
            }
        }

        impl<T, D1, D2, S1, S2> $trait<Array<T, D2, S2>> for &Array<T, D1, S1>
        where
            T: Elem + $trait<Output = T>,
            D1: Dim,
            D2: Dim,
            S1: Storage<T, D1>,
            S2: Storage<T, D2>,
            ShapeConstraint: BroadcastDim<D1, D2>,
        {
            type Output = Array<T, BroadcastedDim<D1, D2>>;

            #[inline]
            fn $method(self, rhs: Array<T, D2, S2>) -> Self::Output {
                Array::$method(self, &rhs)
            }
        }

        impl<T, D1, D2, S1, S2> $trait<&Array<T, D2, S2>> for &Array<T, D1, S1>
        where
            T: Elem + $trait<Output = T>,
            D1: Dim,
            D2: Dim,
            S1: Storage<T, D1>,
            S2: Storage<T, D2>,
            ShapeConstraint: BroadcastDim<D1, D2>,
        {
            type Output = Array<T, BroadcastedDim<D1, D2>>;

            #[inline]
            fn $method(self, rhs: &Array<T, D2, S2>) -> Self::Output {
                Array::$method(self, rhs)
            }
        }

        // Scalar on RHS: `arr op scalar`
        impl<T: Field, D: Dim, S: Storage<T, D>> $trait<T> for Array<T, D, S> {
            type Output = Array<T, D>;

            #[inline]
            fn $method(self, rhs: T) -> Self::Output {
                let mut out = Array::<T, D>::zeroed(self.shape());
                for (&a, dst) in self.as_slice().iter().zip(out.as_mut_slice().iter_mut()) {
                    *dst = a $op rhs;
                }
                out
            }
        }

        impl<T: Field, D: Dim, S: Storage<T, D>> $trait<T> for &Array<T, D, S> {
            type Output = Array<T, D>;

            #[inline]
            fn $method(self, rhs: T) -> Self::Output {
                let mut out = Array::<T, D>::zeroed(self.shape());
                for (&a, dst) in self.as_slice().iter().zip(out.as_mut_slice().iter_mut()) {
                    *dst = a $op rhs;
                }
                out
            }
        }

        // In-place assign (works on both owned Array and borrowed ArrayMut)
        impl<T, D, S1, S2> $assign_trait<Array<T, D, S2>> for Array<T, D, S1>
        where
            T: Elem + $trait<Output = T>,
            D: Dim,
            S1: StorageMut<T, D>,
            S2: Storage<T, D>,
        {
            #[inline]
            fn $assign_method(&mut self, rhs: Array<T, D, S2>) {
                self.$assign_method(&rhs);
            }
        }

        impl<T, D, S1, S2> $assign_trait<&Array<T, D, S2>> for Array<T, D, S1>
        where
            T: Elem + $trait<Output = T>,
            D: Dim,
            S1: StorageMut<T, D>,
            S2: Storage<T, D>,
        {
            #[inline]
            fn $assign_method(&mut self, rhs: &Array<T, D, S2>) {
                assert_eq!(self.shape(), rhs.shape());
                for (a, &b) in self.as_mut_slice().iter_mut().zip(rhs.as_slice().iter()) {
                    *a = *a $op b;
                }
            }
        }

        impl<T: Field, D: Dim, S: StorageMut<T, D>> $assign_trait<T> for Array<T, D, S> {
            #[inline]
            fn $assign_method(&mut self, rhs: T) {
                for a in self.as_mut_slice().iter_mut() {
                    *a = *a $op rhs;
                }
            }
        }
    };
}

impl_binary_op!(+, Add, add, AddAssign, add_assign);
impl_binary_op!(-, Sub, sub, SubAssign, sub_assign);
impl_binary_op!(*, Mul, mul, MulAssign, mul_assign);
impl_binary_op!(/, Div, div, DivAssign, div_assign);

macro_rules! impl_prim_lhs_ops {
    ($ty:ty) => {
        impl_prim_lhs_op!($ty, +, Add, add);
        impl_prim_lhs_op!($ty, -, Sub, sub);
        impl_prim_lhs_op!($ty, *, Mul, mul);
        impl_prim_lhs_op!($ty, /, Div, div);
    };
}

macro_rules! impl_prim_lhs_op {
    ($ty:ty, $op:tt, $trait:ident, $method:ident) => {
        impl<D: Dim, S: Storage<$ty, D>> $trait<Array<$ty, D, S>> for $ty {
            type Output = Array<$ty, D>;

            #[inline]
            fn $method(self, rhs: Array<$ty, D, S>) -> Self::Output {
                let mut out = Array::<$ty, D>::zeroed(rhs.shape());
                for (&b, dst) in rhs.as_slice().iter().zip(out.as_mut_slice().iter_mut()) {
                    *dst = self $op b;
                }
                out
            }
        }

        impl<D: Dim, S: Storage<$ty, D>> $trait<&Array<$ty, D, S>> for $ty {
            type Output = Array<$ty, D>;

            #[inline]
            fn $method(self, rhs: &Array<$ty, D, S>) -> Self::Output {
                let mut out = Array::<$ty, D>::zeroed(rhs.shape());
                for (&b, dst) in rhs.as_slice().iter().zip(out.as_mut_slice().iter_mut()) {
                    *dst = self $op b;
                }
                out
            }
        }
    };
}

impl_prim_lhs_ops!(f64);
impl_prim_lhs_ops!(f32);
impl_prim_lhs_ops!(i16);
impl_prim_lhs_ops!(i32);
impl_prim_lhs_ops!(i64);
impl_prim_lhs_ops!(u16);
impl_prim_lhs_ops!(u32);
impl_prim_lhs_ops!(u64);

// --- Unary operations ---

impl<T: Elem + Neg<Output = T>, D: Dim, S: Storage<T, D>> Neg for Array<T, D, S> {
    type Output = Array<T, D>;

    #[inline]
    fn neg(self) -> Self::Output {
        -&self
    }
}

impl<T: Elem + Neg<Output = T>, D: Dim, S: Storage<T, D>> Neg for &Array<T, D, S> {
    type Output = Array<T, D>;

    #[inline]
    fn neg(self) -> Self::Output {
        let mut out = Array::<T, D>::zeroed(self.shape());
        for (&a, dst) in self.as_slice().iter().zip(out.as_mut_slice().iter_mut()) {
            *dst = -a;
        }
        out
    }
}

macro_rules! impl_unary_real {
    ($fn_name:ident) => {
        impl<T: RealField, D: Dim, S: Storage<T, D>> Array<T, D, S> {
            #[inline]
            pub fn $fn_name(&self) -> Array<T, D> {
                let mut out = Array::<T, D>::zeroed(self.shape());
                for (&a, dst) in self.as_slice().iter().zip(out.as_mut_slice().iter_mut()) {
                    *dst = RealField::$fn_name(a);
                }
                out
            }
        }
    };
}

impl_unary_real!(sqrt);
impl_unary_real!(sin);
impl_unary_real!(cos);
impl_unary_real!(asin);
impl_unary_real!(acos);
impl_unary_real!(abs);

// --- Conversions ---

impl<T: Primitive> From<T> for Array<T, ScalarDim> {
    #[inline]
    fn from(buf: T) -> Self {
        Array::from_buf(buf)
    }
}

impl<T: Primitive, const D1: usize> From<[T; D1]> for Array<T, Const<D1>> {
    #[inline]
    fn from(buf: [T; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<T: Primitive, const D1: usize, const D2: usize> From<[[T; D2]; D1]>
    for Array<T, (Const<D1>, Const<D2>)>
{
    #[inline]
    fn from(buf: [[T; D2]; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<T: Primitive, const D1: usize, const D2: usize, const D3: usize> From<[[[T; D3]; D2]; D1]>
    for Array<T, (Const<D1>, Const<D2>, Const<D3>)>
{
    #[inline]
    fn from(buf: [[[T; D3]; D2]; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive> From<&'a T> for ArrayRef<'a, T, ScalarDim> {
    #[inline]
    fn from(buf: &'a T) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive, const D1: usize> From<&'a [T; D1]> for ArrayRef<'a, T, Const<D1>> {
    #[inline]
    fn from(buf: &'a [T; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive, const D1: usize, const D2: usize> From<&'a [[T; D2]; D1]>
    for ArrayRef<'a, T, (Const<D1>, Const<D2>)>
{
    #[inline]
    fn from(buf: &'a [[T; D2]; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive, const D1: usize, const D2: usize, const D3: usize>
    From<&'a [[[T; D3]; D2]; D1]> for ArrayRef<'a, T, (Const<D1>, Const<D2>, Const<D3>)>
{
    #[inline]
    fn from(buf: &'a [[[T; D3]; D2]; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive> From<&'a mut T> for ArrayMut<'a, T, ScalarDim> {
    #[inline]
    fn from(buf: &'a mut T) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive, const D1: usize> From<&'a mut [T; D1]> for ArrayMut<'a, T, Const<D1>> {
    #[inline]
    fn from(buf: &'a mut [T; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive, const D1: usize, const D2: usize> From<&'a mut [[T; D2]; D1]>
    for ArrayMut<'a, T, (Const<D1>, Const<D2>)>
{
    #[inline]
    fn from(buf: &'a mut [[T; D2]; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Primitive, const D1: usize, const D2: usize, const D3: usize>
    From<&'a mut [[[T; D3]; D2]; D1]> for ArrayMut<'a, T, (Const<D1>, Const<D2>, Const<D3>)>
{
    #[inline]
    fn from(buf: &'a mut [[[T; D3]; D2]; D1]) -> Self {
        Array::from_buf(buf)
    }
}

impl<'a, T: Elem> From<ArrayView<'a, T>> for ArrayRef<'a, T, Dyn> {
    #[inline]
    fn from(view: ArrayView<'a, T>) -> Self {
        Array::from_buf(view)
    }
}

impl<'a, T: Elem> From<ArrayViewMut<'a, T>> for ArrayMut<'a, T, Dyn> {
    #[inline]
    fn from(view: ArrayViewMut<'a, T>) -> Self {
        Array::from_buf(view)
    }
}

#[macro_export]
macro_rules! array {
    ($([$([$($x:expr),* $(,)*]),+ $(,)*]),+ $(,)*) => {{
        $crate::Array::<_, ($crate::Const<_>, $crate::Const<_>, $crate::Const<_>)>::from_buf([$([$([$($x,)*],)*],)*])
    }};
    ($([$($x:expr),* $(,)*]),+ $(,)*) => {{
        $crate::Array::<_, ($crate::Const<_>, $crate::Const<_>)>::from_buf([$([$($x,)*],)*])
    }};
    ($($x:expr),* $(,)*) => {{
        $crate::Array::<_, $crate::Const<_>>::from_buf([$($x,)*])
    }};
    ($elem:expr; $n:expr) => {{
        $crate::Array::<_, $crate::Const<_>>::from_buf([$elem; $n])
    }};
}

// --- Matrix multiplication helpers (used by DotDim) ---

pub(crate) fn matmul_2d<T: DotElem, DOut: Dim>(
    left_buf: &[T],
    dim_left: &[usize],
    right_buf: &[T],
    dim_right: &[usize],
) -> Array<T, DOut> {
    let (row_left, col_left) = match dim_left.len() {
        2 => (dim_left[0], dim_left[1]),
        1 => (1, dim_left[0]),
        _ => unreachable!("dot is only valid for args of rank 1 or 2"),
    };
    let row_right = dim_right.first().copied().unwrap_or(1);
    let col_right = dim_right.get(1).copied().unwrap_or(1);

    let (dims, rank) = matmul_dims(dim_left, dim_right).expect("incompatible matmul dims");
    let dims = &dims[..rank];
    let mut out = Array::<T, DOut>::zeroed(dims);
    let out_rows = dims.first().copied().unwrap_or(1);
    let out_cols = dims.get(1).copied().unwrap_or(1);
    // `matmul_dims` checked the rest.
    debug_assert_eq!(
        [row_left, col_left, col_right],
        [out_rows, row_right, out_cols]
    );
    T::matmul(
        out.as_mut_slice(),
        left_buf,
        right_buf,
        row_left,
        col_left,
        col_right,
    );
    out
}

pub(crate) fn matmul_dyn<T: DotElem>(
    left_buf: &[T],
    dim_left: &[usize],
    right_buf: &[T],
    dim_right: &[usize],
) -> Array<T, Dyn> {
    matmul_2d(left_buf, dim_left, right_buf, dim_right)
}

fn matmul_dims(a: &[usize], b: &[usize]) -> Option<([usize; 2], usize)> {
    let mut out = [0; 2];
    match (a.len(), b.len()) {
        (0, _) => {
            for (o, &b) in out.iter_mut().zip(b.iter()) {
                *o = b;
            }
            Some((out, b.len().min(2)))
        }
        (1, 1) => {
            if a[0] != b[0] {
                return None;
            }
            Some((out, 0))
        }
        (2, 1) => {
            if a[1] != b[0] {
                return None;
            }
            out[0] = a[0];
            Some((out, 1))
        }
        (2, 2) => {
            if a[1] != b[0] {
                return None;
            }
            out[0] = a[0];
            out[1] = b[1];
            Some((out, 2))
        }
        _ => None,
    }
}

// --- Broadcasting & Stride iterators ---

pub fn can_broadcast(left: &[usize], right: &[usize]) -> bool {
    for (left, right) in left.iter().rev().zip(right.iter().rev()) {
        if *left == *right || *right == 1 {
            continue;
        }
        if *left != 1 {
            return false;
        }
    }
    true
}

pub(crate) fn cobroadcast_dims(output: &mut [usize], other: &[usize]) -> bool {
    for (output, other) in output.iter_mut().rev().zip(other.iter().rev()) {
        if *output == *other || *other == 1 {
            continue;
        }
        if *output == 1 {
            *output = *other;
        } else {
            return false;
        }
    }
    true
}

pub trait StridesIter {
    fn stride_iter(&self) -> impl DoubleEndedIterator<Item = usize>;
}

impl<S: AsRef<[usize]>> StridesIter for S {
    fn stride_iter(&self) -> impl DoubleEndedIterator<Item = usize> {
        self.as_ref().iter().copied()
    }
}

struct RevStridesIter<S>(S);
impl<S: StridesIter> StridesIter for RevStridesIter<S> {
    fn stride_iter(&self) -> impl DoubleEndedIterator<Item = usize> {
        self.0.stride_iter().rev()
    }
}

pub struct StrideIterator<
    'a,
    T,
    S: StridesIter,
    I: AsMut<[usize]>,
    D: AsRef<[usize]>,
    O: AsRef<[usize]>,
> {
    buf: &'a [T],
    stride: S,
    indexes: I,
    dims: D,
    phantom: PhantomData<&'a T>,
    offsets: O,
    bump_index: bool,
    done: bool,
}

impl<'a, T, S, I, D, O> Iterator for StrideIterator<'a, T, S, I, D, O>
where
    S: StridesIter,
    I: AsMut<[usize]> + AsRef<[usize]> + 'a,
    D: AsRef<[usize]>,
    O: AsRef<[usize]>,
{
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let indexes = self.indexes.as_mut();
        let dims = self.dims.as_ref();
        if self.bump_index {
            let mut carry = true;
            for ((&dim, index), offset) in dims
                .iter()
                .zip(indexes.iter_mut())
                .zip(self.offsets.as_ref().iter())
                .rev()
            {
                if carry {
                    *index = index.saturating_add(1);
                }
                carry = *index >= dim.saturating_add(*offset);
                if carry {
                    *index = *offset;
                }
            }
            if carry {
                self.done = true;
                return None;
            }
        }
        self.bump_index = true;
        let i: usize = indexes
            .iter()
            .zip(self.stride.stride_iter())
            .map(|(&i, s)| i.saturating_mul(s))
            .fold(0usize, usize::saturating_add);
        self.buf.get(i)
    }
}

pub struct StrideIteratorMut<
    'a,
    T,
    S: StridesIter,
    I: AsMut<[usize]> + AsRef<[usize]> + 'a,
    D: AsRef<[usize]>,
    O: AsRef<[usize]>,
> {
    buf: &'a mut [T],
    stride: S,
    indexes: I,
    dims: D,
    phantom: PhantomData<&'a T>,
    offsets: O,
    bump_index: bool,
    done: bool,
}

impl<'a, T, S, I, D, O> Iterator for StrideIteratorMut<'a, T, S, I, D, O>
where
    S: StridesIter,
    I: AsMut<[usize]> + AsRef<[usize]> + 'a,
    D: AsRef<[usize]>,
    O: AsRef<[usize]>,
{
    type Item = &'a mut T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let indexes = self.indexes.as_mut();
        let dims = self.dims.as_ref();
        if self.bump_index {
            let mut carry = true;
            for ((&dim, index), offset) in dims
                .iter()
                .zip(indexes.iter_mut())
                .zip(self.offsets.as_ref().iter())
                .rev()
            {
                if carry {
                    *index = index.saturating_add(1);
                }
                carry = *index >= dim.saturating_add(*offset);
                if carry {
                    *index = *offset;
                }
            }
            if carry {
                self.done = true;
                return None;
            }
        }
        self.bump_index = true;
        let i: usize = indexes
            .iter()
            .zip(self.stride.stride_iter())
            .map(|(&i, s)| i.saturating_mul(s))
            .fold(0usize, usize::saturating_add);
        // SAFETY: `StrideIteratorMut` terminates when indices wrap past axis 0, so each
        // distinct index tuple is visited at most once and never yields aliasing `&mut T`.
        unsafe { self.buf.get_mut(i).map(|p| &mut *(p as *mut T)) }
    }
}

/// Writes the inverse of an `n x n` matrix to `out`, with both stored row by row. This
/// is what `Array::try_inverse` does for any `n` above 3.
///
/// What it works with is on the stack, up to 21x21 for `f64`. Beyond that faer needs more
/// than 4 KiB, which is on the heap.
///
/// # Errors
///
/// If `from` has something that is not finite, or has no inverse. `out` can have
/// anything in it then.
///
/// # Panics
///
/// If the length of a slice is not `n * n`.
pub fn lu_inverse<T: RealField>(out: &mut [T], from: &[T], n: usize) -> Result<(), Error> {
    let len = n.checked_mul(n).ok_or(Error::SizeOverflow)?;
    assert!(
        out.len() == len && from.len() == len,
        "the slices do not match their shapes"
    );
    if !from.iter().all(|x| x.is_finite()) {
        return Err(Error::NonFinite);
    }
    if n == 0 {
        return Ok(());
    }
    inplace_it::inplace_or_alloc_array(len, |lu: inplace_it::UninitializedSliceMemoryGuard<T>| {
        let mut lu = lu.slice(..len).init(|i| from[i]);
        inplace_it::inplace_or_alloc_array(
            2 * n,
            |perms: inplace_it::UninitializedSliceMemoryGuard<u32>| {
                let mut perms = perms.slice(..2 * n).init(|_| 0);
                let (perm, perm_inv) = perms.split_at_mut(n);
                lu_inverse_faer(&mut lu, out, perm, perm_inv, n)
            },
        )
    })?;
    match out.iter().all(|x| x.is_finite()) {
        true => Ok(()),
        false => Err(Error::SingularMatrix),
    }
}

pub(crate) fn lu_inverse_faer<T: RealField>(
    lu_buf: &mut [T],
    inv_buf: &mut [T],
    perm: &mut [u32],
    perm_inv: &mut [u32],
    n: usize,
) -> Result<(), Error> {
    let req = inverse_scratch::<u32, T>(n, Par::Seq).or(lu_in_place_scratch::<u32, T>(
        n,
        n,
        Par::Seq,
        Default::default(),
    ));
    req.layout().map_err(|_| Error::SizeOverflow)?;
    inplace_it::inplace_or_alloc_array(
        req.unaligned_bytes_required(),
        |work: inplace_it::UninitializedSliceMemoryGuard<MaybeUninit<u8>>| {
            let mut work = work.init(|_| MaybeUninit::uninit());
            let stack = faer::dyn_stack::MemStack::new(&mut work);
            let mut mat = MatMut::from_row_major_slice_mut(lu_buf, n, n);
            let (_info, row_perm) = faer::linalg::lu::partial_pivoting::factor::lu_in_place(
                mat.rb_mut(),
                perm,
                perm_inv,
                Par::Seq,
                stack,
                Default::default(),
            );
            let lu_ref = mat.as_ref();
            let mut max_pivot = T::ZERO;
            for i in 0..n {
                let pivot = lu_ref[(i, i)].abs();
                if !pivot.is_finite() {
                    return Err(Error::SingularMatrix);
                }
                if pivot > max_pivot {
                    max_pivot = pivot;
                }
            }
            if max_pivot == T::ZERO {
                return Err(Error::SingularMatrix);
            }
            let tol = T::from_usize(n) * max_pivot * T::EPSILON;
            for i in 0..n {
                let pivot = lu_ref[(i, i)].abs();
                if pivot == T::ZERO || pivot <= tol {
                    return Err(Error::SingularMatrix);
                }
            }
            faer::linalg::lu::partial_pivoting::inverse::inverse(
                MatMut::from_row_major_slice_mut(inv_buf, n, n),
                lu_ref,
                lu_ref,
                row_perm,
                Par::Seq,
                stack,
            );
            Ok(())
        },
    )
}

pub(crate) fn cholesky_faer<T: RealField>(buf: &mut [T], n: usize) -> Result<(), Error> {
    let req = cholesky_in_place_scratch::<T>(n, Par::Seq, Default::default());
    req.layout().map_err(|_| Error::SizeOverflow)?;
    let mat = MatMut::from_row_major_slice_mut(buf, n, n);
    inplace_it::inplace_or_alloc_array(
        req.unaligned_bytes_required(),
        |work: inplace_it::UninitializedSliceMemoryGuard<MaybeUninit<u8>>| {
            let mut work = work.init(|_| MaybeUninit::uninit());
            let stack = faer::dyn_stack::MemStack::new(&mut work);
            cholesky_in_place(
                mat,
                LltRegularization {
                    dynamic_regularization_delta: T::ZERO,
                    dynamic_regularization_epsilon: T::ZERO,
                },
                Par::Seq,
                stack,
                Default::default(),
            )
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use approx::assert_relative_eq;
    use core::f64::consts::FRAC_PI_4;

    use super::*;

    #[test]
    fn test_add_broadcast() {
        let a = array![1.];
        let b = array![1.0; 2];
        let c: Array<f32, Const<2>> = a + b;
        assert_eq!(c.buf, [2.0; 2]);

        let a: Array<f32, (Const<1>, Const<2>)> = array![[1.0, 2.0]];
        let b: Array<f32, (Const<2>, Const<2>)> = array![[1.0, 1.0], [2.0, 2.0]];
        let c: Array<f32, (Const<2>, Const<2>)> = a + b;
        assert_eq!(c.buf, [[2.0, 3.0], [3.0, 4.0]]);

        let a = array![[[1.0, 2.0]], [[1.0, 2.0]]];
        let b = array![[[1.0, 1.0], [2.0, 2.0]], [[1.0, 1.0], [2.0, 2.0]]];
        let c: Array<f32, (Const<2>, Const<2>, Const<2>)> = a + b;
        assert_eq!(c.buf, [[[2.0, 3.0], [3.0, 4.0]], [[2.0, 3.0], [3.0, 4.0]]]);
    }

    #[test]
    fn test_array_ref_and_mut_seamless_ops() {
        let raw_a = [1.0f64, 2.0, 3.0];
        let mut raw_b = [4.0f64, 5.0, 6.0];
        let a_ref = ArrayRef::from(&raw_a);
        let mut b_mut = ArrayMut::from(&mut raw_b);

        // Ref + Mut -> owned Array
        let sum = a_ref + b_mut.as_ref();
        assert_eq!(sum, array![5.0, 7.0, 9.0]);

        // Dot between ArrayRef and ArrayMut
        assert_eq!(a_ref.dot(&b_mut), 32.0);

        // In-place mutation through ArrayMut
        b_mut += a_ref;
        assert_eq!(raw_b, [5.0, 7.0, 9.0]);

        // Dynamic ArrayView -> ArrayRef arithmetic
        let dyn_buf = [10.0f64, 20.0, 30.0];
        let shape = [3];
        let view = ArrayView::from_buf_shape_unchecked(&dyn_buf, &shape);
        let dyn_ref = ArrayRef::from(view);
        let out = dyn_ref + array![1.0, 2.0, 3.0];
        assert_eq!(out.as_slice(), &[11.0, 22.0, 33.0]);
    }

    #[test]
    fn test_matmul_3x3() {
        let eye: Array<f32, (Const<3>, Const<3>)> =
            array![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let mat: Array<f32, (Const<3>, Const<3>)> =
            array![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]];
        assert_eq!(eye.dot(&mat).buf, mat.buf);
        let a: Array<f32, (Const<3>, Const<3>)> = array![
            [0.706_825_2, 0.0, -0.707_388_3],
            [0.707_388_3, 0.0, 0.706_825_2],
            [0.0, -1.0, 0.0],
        ];
        let b: Array<f32, (Const<3>, Const<3>)> =
            array![[0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [-1.0, 0.0, 0.0]];
        let expected_out: Array<f32, (Const<3>, Const<3>)> = array![
            [0.707_388_3, 0.706_825_2, 0.],
            [-0.706_825_2, 0.707_388_3, 0.],
            [0., 0., 1.],
        ];
        assert_eq!(a.dot(&b).buf, expected_out.buf);
    }

    #[test]
    fn test_matmul_broadcast() {
        let a: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 1.0], [4.0, 2.0]];
        let b: Array<f32, (Const<2>, Const<2>)> = array![[1.0, 1.0], [2.0, 2.0]];
        let c: Array<f32, (Const<2>, Const<2>)> = a.dot(&b);
        assert_eq!(c.buf, [[2.0, 2.0], [8.0, 8.0]]);

        let a: Array<f32, (Const<3>, Const<3>)> =
            array![[1.0, 1.0, 1.0], [2.0, 2.0, 2.0], [3.0, 3.0, 3.0]];
        let b: Array<f32, (Const<3>, Const<1>)> = array![[0.0], [1.0], [1.0]];
        let c: Array<f32, (Const<3>, Const<1>)> = a.dot(&b);
        assert_eq!(c.buf, [[2.0], [4.0], [6.0]])
    }

    #[test]
    fn test_concat() {
        let a: Array<f32, Const<2>> = array![0.0, 1.0];
        let b: Array<f32, Const<2>> = array![2.0, 3.0];
        let c: Array<f32, Const<4>> = a.concat(&b);
        assert_eq!(c.buf, [0., 1., 2., 3.]);

        let a: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 1.0], [4.0, 2.0]];
        let b: Array<f32, (Const<2>, Const<2>)> = array![[1.0, 1.0], [2.0, 2.0]];
        let c: Array<f32, (Const<4>, Const<2>)> = a.concat(&b);
        assert_eq!(c.buf, [[0., 1.], [4., 2.], [1., 1.], [2., 2.]]);

        let a = Scalar::from(1.0f32);
        let b = Scalar::from(2.0f32);
        let c = Scalar::from(3.0f32);
        let d: Array<f32, Const<3>> = Array::concat_many([a, b, c], 0).unwrap();
        assert_eq!(d.buf, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn test_concat_many() {
        let a: Array<f32, Const<3>> = array![1.0, 2.0, 3.0];
        let b: Array<f32, Const<3>> = array![4.0, 5.0, 6.0];
        let c: Array<f32, Const<3>> = array![7.0, 8.0, 9.0];
        let d: Array<f32, (Const<3>, Const<3>)> = Array::concat_many([a, b, c], 0).unwrap();
        assert_eq!(d.buf, [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]);
    }

    #[test]
    fn test_transpose() {
        let a = array![
            [0.0, -0.0, 1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, -0.0, 0.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        ];
        assert_eq!(
            a.transpose(),
            array![
                [0., 0., -1.],
                [-0., 0., 0.],
                [1., -0., 0.],
                [0., 0., 0.],
                [0., 0., 0.],
                [0., 0., 0.]
            ]
        );
    }

    #[test]
    fn test_concat_many_dim() {
        let a: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 1.0], [2.0, 3.0]];
        let b: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 1.0], [2.0, 3.0]];
        let c: Array<f32, (Const<2>, Const<4>)> = Array::concat_many([a, b], 1).unwrap();
        assert_eq!(c, array![[0.0, 1.0, 0.0, 1.0], [2.0, 3.0, 2.0, 3.0]]);

        let a: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 1.0], [2.0, 3.0]];
        let b: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 1.0], [2.0, 3.0]];
        let c: Array<f32, (Const<4>, Const<2>)> = Array::concat_many([a, b], 0).unwrap();
        assert_eq!(c, array![[0., 1.], [2., 3.], [0., 1.], [2., 3.]]);
    }

    #[test]
    fn test_eye() {
        assert_eq!(
            Array::<f64, (Const<2>, Const<2>)>::eye(),
            array![[1.0, 0.0], [0.0, 1.0]]
        );
        assert_eq!(
            Array::<f64, (Const<3>, Const<3>)>::eye(),
            array![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
        );
    }

    #[test]
    fn test_from_diag() {
        assert_eq!(
            Array::<f64, (Const<2>, Const<2>)>::from_diag(array![1.0, 4.0]),
            array![[1.0, 0.0], [0.0, 4.0]]
        );
        assert_eq!(
            Array::<f64, (Const<3>, Const<3>)>::from_diag(array![1.0, 4.0, 5.0]),
            array![[1.0, 0.0, 0.0], [0.0, 4.0, 0.0], [0.0, 0.0, 5.0]]
        );
    }

    #[test]
    fn test_abs() {
        let a: Array<f64, (Const<2>, Const<2>)> = array![[1.0, -2.0], [-3.0, 4.0]];
        assert_eq!(a.abs(), array![[1.0, 2.0], [3.0, 4.0]]);
    }

    #[test]
    fn test_atan2() {
        let x: Array<f64, Const<2>> = array![3.0, -3.0];
        let y = array![-3.0, 3.0];
        assert_relative_eq!(y.atan2(&x), array![-FRAC_PI_4, 3.0 * FRAC_PI_4]);
    }

    #[test]
    fn test_lu_inverse() {
        let mut a: Array<f64, (Const<2>, Const<2>)> = array![[1.0, 2.0], [3.0, 4.0]];
        a.try_lu_inverse_mut().unwrap();
        assert_relative_eq!(a, array![[-2.0, 1.0], [1.5, -0.5]]);

        let mut a: Array<f64, (Const<2>, Const<2>)> = array![[1.0, 0.0], [0.0, 1.0]];
        a.try_lu_inverse_mut().unwrap();
        assert_eq!(a, array![[1.0, 0.0], [0.0, 1.0]]);

        #[rustfmt::skip]
        let mut a: Array<f64, (Const<10>, Const<10>)> = array![
            [24570.1, 76805.1, 43574.6, 18894.2, -7640.97, 2261.34, 22776.7, 24861.4, 81641., 34255.6],
            [12354.1, 78957.6, 5642.45, -4702.81, 63301.7, 35105.5, 35568.9, 58708.1, 45157., 65454.5],
            [8302.27, 65510.6, 20473.5, 55808.1, 39832.5, 92954.5, 79581.3, 35383.3, 96110.3, 34361.5],
            [30932.6, 67202.2, 21617.7, 75088.7, 71295.8, 42937.1, 26957.5, 59796.5, 35418.6, 26217.4],
            [77307.7, 39452.7, 75145.5, 44098.6, 12566.9, 16471.8, 71774.6, -4106.6, 53838.2, 36685.3],
            [83757.9, 17360., 8921.7, 65612.8, 90126.7, 86641.8, 21293.4, 20590.5, 13033.9, 76379.3],
            [83768.9, 46348.9, 16581.3, 31374.9, 9137.27, 37604.4, 32564., 15644.9, -4805.73, 49756.],
            [12081.9, 85443.3, 88681.9, 64841.1, 51603.8, 53034.5, 7805.68, 39358.2, -140.273, 84237.4],
            [40253.6, 69906.9, 38533.1, 60614., 57636.5, 82128.6, 68686.8, 37255.3, 33246.1, 52798.4],
            [16576.6, 37261.4, 38658.7, 91431.4, 40354.5, 9395.03, 62509.4, 28617.7, 33828.6, 60181.7]
        ];
        a.try_lu_inverse_mut().unwrap();

        #[rustfmt::skip]
        let expected_inverse: Array<f64, (Const<10>, Const<10>)> = array![
            [-0.0000100226, 3.34899e-6, 8.88045e-6, 9.55701e-6, 0.0000103527, -4.59573e-7, 0.000013572, 2.24482e-6, -0.0000248319, -5.47633e-6],
            [0.0000858703, -0.000028404, -0.0000867496, -0.0000302066, -0.0000451287, 0.0000168553, -0.0000504144, -0.000040719, 0.000163731, 5.85461e-6],
            [-0.000043415, 0.0000132544, 0.0000398965, 0.0000175089, 0.0000308841, -0.0000127083, 0.0000196943, 0.0000276474, -0.0000772964, -9.97593e-6],
            [0.0000195235, -0.0000152707, -0.0000151017, -2.35467e-6, -0.0000144411, 5.44407e-6, -8.03035e-6, -8.26637e-6, 0.0000293996, 9.4548e-6],
            [0.0000395083, -9.01866e-6, -0.0000518759, -0.0000126334, -0.0000150054, 0.0000164758, -0.0000424713, -0.0000239907, 0.0000884494, 1.77583e-6],
            [-0.0000213967, 2.21527e-6, 0.0000281531, 4.94374e-6, 6.72697e-6, -3.5336e-6, 0.000015341, 0.0000136699, -0.0000350585, -9.13423e-6],
            [-9.60105e-6, 5.4443e-6, 7.88212e-7, -3.35387e-6, 5.25609e-6, -7.54644e-6, 2.13287e-6, -4.36139e-6, 6.954e-6, 5.16871e-6],
            [-0.000125344, 0.0000464253, 0.000126716, 0.0000579426, 0.0000603612, -0.0000382841, 0.0000876006, 0.0000614865, -0.000240183, -0.0000127178],
            [9.00549e-7, 2.22589e-6, 0.0000120239, 2.6913e-6, 5.10871e-6, 3.9984e-6, -1.12099e-6, 1.35222e-6, -0.0000214447, -1.312e-6],
            [-6.26086e-6, 8.06916e-6, 0.0000111363, -9.48246e-6, -8.31803e-7, 2.88266e-6, 9.86769e-6, 7.87647e-6, -0.0000243396, 8.19543e-6]
        ];
        assert_relative_eq!(a, expected_inverse, epsilon = 1e-4);
    }

    #[test]
    fn test_cholesky() {
        let mut a: Array<f64, (Const<2>, Const<2>)> = array![[1.0, 0.0], [0.0, 1.0]];
        a.try_cholesky_mut().unwrap();
        assert_eq!(a, array![[1.0, 0.0], [0.0, 1.0]]);
        let mut a: Array<f64, (Const<2>, Const<2>)> = array![[4.0, 0.0], [0.0, 16.0]];
        a.try_cholesky_mut().unwrap();
        assert_eq!(a, array![[2.0, 0.0], [0.0, 4.0]]);
        let a: Array<f64, (Const<3>, Const<3>)> = array![[1., 2., 3.], [0., 2., 3.], [0., 0., 1.]];
        let b = a.dot(&a.transpose());
        assert_relative_eq!(
            b.try_cholesky().unwrap().transpose(),
            array![
                [3.7416575, 3.474396, 0.8017837],
                [0., 0.9636248, 0.22237495],
                [0., 0., 0.5547002]
            ],
            epsilon = 1e-6
        );
    }

    #[test]
    fn test_f32_decompositions() {
        let a: Array<f32, (Const<2>, Const<2>)> = array![[0.0, 2.0], [1.0, 3.0]];
        assert_relative_eq!(
            a.try_lu_inverse().unwrap(),
            array![[-1.5, 1.0], [0.5, 0.0]],
            epsilon = 1e-6
        );
        assert_eq!(a, array![[0.0, 2.0], [1.0, 3.0]]);

        let positive: Array<f32, (Const<2>, Const<2>)> = array![[4.0, 2.0], [2.0, 5.0]];
        assert_relative_eq!(
            positive.try_cholesky().unwrap(),
            array![[2.0, 0.0], [1.0, 2.0]],
            epsilon = 1e-6
        );

        let indefinite: Array<f32, (Const<2>, Const<2>)> = array![[1.0, 2.0], [2.0, 1.0]];
        assert!(matches!(indefinite.try_cholesky(), Err(Error::Cholesky(_))));
    }

    #[test]
    fn test_dynamic_decompositions() {
        let fixed: Array<f64, (Const<3>, Const<3>)> =
            array![[4.0, 2.0, 0.0], [2.0, 5.0, 2.0], [0.0, 2.0, 5.0]];
        let a: Array<f64, (Dyn, Dyn)> = fixed.to_dyn().cast_dyn();
        let mut inverse = a.clone();
        inverse.try_lu_inverse_mut().unwrap();
        assert_eq!(inverse.shape(), &[3, 3]);
        let expected_inverse: Array<f64, (Const<3>, Const<3>)> = array![
            [21.0 / 64.0, -10.0 / 64.0, 4.0 / 64.0],
            [-10.0 / 64.0, 20.0 / 64.0, -8.0 / 64.0],
            [4.0 / 64.0, -8.0 / 64.0, 16.0 / 64.0]
        ];
        assert_relative_eq!(
            inverse,
            expected_inverse.to_dyn().cast_dyn(),
            epsilon = 1e-12
        );
        assert_eq!(a, fixed.to_dyn().cast_dyn());

        let mut lower = a.clone();
        lower.try_cholesky_mut().unwrap();
        assert_eq!(lower.shape(), &[3, 3]);
        let expected_lower: Array<f64, (Const<3>, Const<3>)> =
            array![[2.0, 0.0, 0.0], [1.0, 2.0, 0.0], [0.0, 1.0, 2.0]];
        assert_relative_eq!(lower, expected_lower.to_dyn().cast_dyn(), epsilon = 1e-12);

        // Also test in-place Cholesky via ArrayMut over a raw slice!
        let mut raw = [4.0, 2.0, 0.0, 2.0, 5.0, 2.0, 0.0, 2.0, 5.0];
        let shape = [3, 3];
        let view_mut = ArrayViewMut::from_buf_shape_unchecked(&mut raw, &shape);
        let mut mat_mut = ArrayMut::<f64, (Dyn, Dyn)>::try_from_view_mut(view_mut).unwrap();
        mat_mut.try_cholesky_mut().unwrap();
        assert_relative_eq!(
            mat_mut.as_slice(),
            expected_lower.as_slice(),
            epsilon = 1e-12
        );
    }

    #[test]
    fn test_broadcast_more_dims() {
        let a: Array<f64, (Const<3>, Const<2>)> = array![[1.0, 2.0], [1.0, 2.0], [1.0, 2.0]];
        let b = array![5.0, 0.0];
        let out = a - b;
        assert_eq!(out, array![[-4., 2.], [-4., 2.], [-4., 2.]])
    }

    #[test]
    fn test_row() {
        let a: Array<f64, (Const<3>, Const<2>)> = array![[1.0, 2.0], [5.0, 8.0], [9.0, 9.0]];
        assert_eq!(a.row(0), array![1., 2.]);
        assert_eq!(a.row(1), array![5., 8.]);
        assert_eq!(a.row(2), array![9., 9.]);
    }

    #[test]
    fn test_partial_dyn_mat() {
        let a: Array<f64, (Dyn, Dyn)> = array![[1.0, 2.0], [3.0, 4.0]].to_dyn().cast_dyn();
        let b: Array<f64, (Dyn, Dyn)> = array![[1.0, 2.0], [3.0, 4.0]].to_dyn().cast_dyn();
        let c = a.dot(&b);
        let expected: Array<f64, (Dyn, Dyn)> =
            array![[7.0, 10.0], [15.0, 22.0]].to_dyn().cast_dyn();
        assert_eq!(c, expected)
    }

    #[test]
    fn test_dyn_zeroed_allocates_product() {
        let z = Array::<f64, Dyn>::zeroed(&[3, 4]);
        assert_eq!(z.shape(), &[3, 4]);
        assert_eq!(z.len(), 12);
    }

    #[test]
    fn test_map() {
        let a: Array<f64, (Const<3>, Const<2>)> = array![[1.0, 2.0], [5.0, 8.0], [9.0, 9.0]];
        let out: Array<f64, (Const<3>, Const<2>)> = a.map(|x| array![2.0f64, 3.0] + x);
        assert_eq!(out, array![[3.0, 5.0], [7.0, 11.0], [11.0, 12.0]]);

        let a: Array<f64, (Const<3>, Const<2>)> = array![[1.0, 2.0], [5.0, 8.0], [9.0, 9.0]];
        let out: Array<f64, (Const<3>, Const<1>)> = a.map(|x| x.fixed_slice::<Const<1>>(&[0]));
        assert_eq!(out, array![[1.0], [5.0], [9.0]]);
    }

    #[test]
    fn test_rows_iter() {
        let a: Array<f64, (Const<3>, Const<2>)> = array![[1.0, 2.0], [5.0, 8.0], [9.0, 9.0]];
        let rows: Vec<_> = a.rows_iter().map(|r| r.to_owned()).collect();
        assert_eq!(
            rows,
            vec![array![1.0, 2.0], array![5.0, 8.0], array![9.0, 9.0]]
        );
    }

    #[test]
    fn test_iter_indexed_mut() {
        let mut a: Array<f64, (Const<3>, Const<2>)> = array![[1.0, 2.0], [5.0, 8.0], [9.0, 9.0]];
        let mut indices = Vec::new();
        for (idx, val) in a.indexed_iter_mut() {
            indices.push(idx);
            *val += 1.0;
        }
        assert_eq!(
            indices,
            vec![[0, 0], [0, 1], [1, 0], [1, 1], [2, 0], [2, 1]]
        );
        assert_eq!(a, array![[2.0, 3.0], [6.0, 9.0], [10.0, 10.0]]);
    }
}
