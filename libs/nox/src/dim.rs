//! Dimension types and compile-time shape constraints.
use alloc::{vec, vec::Vec};
use smallvec::SmallVec;

use crate::{
    Array, Elem, OwnedStorage, RealField, Storage, StorageMut,
    array::{ArrayView, ArrayViewMut, dynamic::DynBuf, matmul_2d, matmul_dyn},
};

pub struct ShapeConstraint;

pub struct Const<const N: usize>;

pub struct Dyn;

/// Represents a scalar (0-dimensional) shape.
pub type ScalarDim = ();

/// Marks non-scalar dimensions (anything other than `()`).
pub trait NonScalarDim {}
impl NonScalarDim for Dyn {}
impl<const N: usize> NonScalarDim for Const<N> {}

/// Marks dimensions represented without a type tuple.
pub trait NonTupleDim {}
impl NonTupleDim for ScalarDim {}
impl NonTupleDim for Dyn {}
impl<const N: usize> NonTupleDim for Const<N> {}

/// Marker trait for dimensions that are not dynamic.
pub trait NotDyn {}
impl<const N: usize> NotDyn for Const<N> {}
impl NotDyn for ScalarDim {}

/// Marker trait for types not equivalent to `Const<1>`, used in broadcasting.
pub trait NotConst1 {}
impl NotConst1 for Const<0> {}
seq_macro::seq!(N in 2..128 {
    impl NotConst1 for Const<N> {}
});

/// Represents compile-time constant dimensions.
pub trait ConstDim {
    const DIM: &'static [usize];

    type DimArr: AsRef<[usize]> + AsMut<[usize]> + Clone;
    fn const_dim() -> Self::DimArr;
}

impl ConstDim for ScalarDim {
    const DIM: &'static [usize] = &[];
    type DimArr = [usize; 0];
    fn const_dim() -> Self::DimArr {
        []
    }
}

impl<const N: usize> ConstDim for Const<N> {
    const DIM: &'static [usize] = &[N];
    type DimArr = [usize; 1];
    fn const_dim() -> Self::DimArr {
        [N]
    }
}

macro_rules! impl_tuple_dims {
    ($num:literal; $($ty:ident),+) => {
        impl<$($ty: NonScalarDim,)+> NonScalarDim for ($($ty,)+) {}

        impl<$(const $ty: usize,)+> ConstDim for ($(Const<$ty>,)+) {
            const DIM: &'static [usize] = &[$($ty,)+];
            type DimArr = [usize; $num];
            fn const_dim() -> Self::DimArr {
                [$($ty,)+]
            }
        }
    };
}

impl_tuple_dims!(1; T1);
impl_tuple_dims!(2; T1, T2);
impl_tuple_dims!(3; T1, T2, T3);
impl_tuple_dims!(4; T1, T2, T3, T4);
impl_tuple_dims!(5; T1, T2, T3, T4, T5);
impl_tuple_dims!(6; T1, T2, T3, T4, T5, T6);

/// Shape container (fixed `[usize; N]` on stack or `SmallVec` for dynamic dims).
pub trait ArrayShape: AsRef<[usize]> + AsMut<[usize]> + Clone + Sized {
    fn try_from_len_elem(len: usize, axis: usize, elem: impl AsRef<[usize]>) -> Option<Self>;

    fn from_len_elem(len: usize, axis: usize, elem: impl AsRef<[usize]>) -> Self {
        Self::try_from_len_elem(len, axis, elem).expect("invalid shape or axis for from_len_elem")
    }
}

impl<const N: usize> ArrayShape for [usize; N] {
    fn try_from_len_elem(len: usize, axis: usize, elem: impl AsRef<[usize]>) -> Option<Self> {
        let elem = elem.as_ref();
        if axis >= N {
            return None;
        }
        if elem.len() == N {
            let mut out = [0; N];
            out.copy_from_slice(elem);
            out[axis] = out[axis].checked_mul(len)?;
            Some(out)
        } else if elem.len() + 1 == N {
            let mut out = [0; N];
            let mut i = 0;
            for (j, out) in out.iter_mut().enumerate() {
                if j == axis {
                    *out = len;
                } else {
                    *out = elem[i];
                    i += 1;
                }
            }
            Some(out)
        } else {
            None
        }
    }
}

impl ArrayShape for SmallVec<[usize; 4]> {
    fn try_from_len_elem(len: usize, axis: usize, elem: impl AsRef<[usize]>) -> Option<Self> {
        let elem = elem.as_ref();
        if axis > elem.len() {
            return None;
        }
        let mut out: Self = elem.iter().copied().collect();
        out.insert(axis, len);
        Some(out)
    }
}

/// Core dimension trait associating owned, borrowed, and mutable storage types with a shape.
pub trait Dim: Sized {
    type Owned<T: Elem>: OwnedStorage<T, Self>;
    type Ref<'a, T: Elem>: Storage<T, Self> + Copy;
    type Mut<'a, T: Elem>: StorageMut<T, Self>;
    type Shape: ArrayShape;

    fn is_scalar() -> bool {
        false
    }

    fn try_ref_from_parts<'a, T: Elem>(
        buf: &'a [T],
        shape: &'a [usize],
    ) -> Option<Self::Ref<'a, T>>;

    fn try_mut_from_parts<'a, T: Elem>(
        buf: &'a mut [T],
        shape: &'a [usize],
    ) -> Option<Self::Mut<'a, T>>;
}

impl Dim for ScalarDim {
    type Owned<T: Elem> = T;
    type Ref<'a, T: Elem> = &'a T;
    type Mut<'a, T: Elem> = &'a mut T;
    type Shape = [usize; 0];

    fn is_scalar() -> bool {
        true
    }

    fn try_ref_from_parts<'a, T: Elem>(
        buf: &'a [T],
        shape: &'a [usize],
    ) -> Option<Self::Ref<'a, T>> {
        if shape.is_empty() && buf.len() == 1 {
            Some(&buf[0])
        } else {
            None
        }
    }

    fn try_mut_from_parts<'a, T: Elem>(
        buf: &'a mut [T],
        shape: &'a [usize],
    ) -> Option<Self::Mut<'a, T>> {
        if shape.is_empty() && buf.len() == 1 {
            Some(&mut buf[0])
        } else {
            None
        }
    }
}

impl<const N: usize> Dim for Const<N> {
    type Owned<T: Elem> = [T; N];
    type Ref<'a, T: Elem> = &'a [T; N];
    type Mut<'a, T: Elem> = &'a mut [T; N];
    type Shape = [usize; 1];

    fn try_ref_from_parts<'a, T: Elem>(
        buf: &'a [T],
        shape: &'a [usize],
    ) -> Option<Self::Ref<'a, T>> {
        if shape == [N] {
            buf.try_into().ok()
        } else {
            None
        }
    }

    fn try_mut_from_parts<'a, T: Elem>(
        buf: &'a mut [T],
        shape: &'a [usize],
    ) -> Option<Self::Mut<'a, T>> {
        if shape == [N] {
            buf.try_into().ok()
        } else {
            None
        }
    }
}

impl<const R: usize, const C: usize> Dim for (Const<R>, Const<C>) {
    type Owned<T: Elem> = [[T; C]; R];
    type Ref<'a, T: Elem> = &'a [[T; C]; R];
    type Mut<'a, T: Elem> = &'a mut [[T; C]; R];
    type Shape = [usize; 2];

    fn try_ref_from_parts<'a, T: Elem>(
        buf: &'a [T],
        shape: &'a [usize],
    ) -> Option<Self::Ref<'a, T>> {
        if shape != [R, C] || buf.len() != R.checked_mul(C)? {
            return None;
        }
        // SAFETY: `[[T; C]; R]` has identical layout and alignment to `[T; R * C]`.
        Some(unsafe { &*(buf.as_ptr() as *const [[T; C]; R]) })
    }

    fn try_mut_from_parts<'a, T: Elem>(
        buf: &'a mut [T],
        shape: &'a [usize],
    ) -> Option<Self::Mut<'a, T>> {
        if shape != [R, C] || buf.len() != R.checked_mul(C)? {
            return None;
        }
        // SAFETY: `[[T; C]; R]` has identical layout and alignment to `[T; R * C]`.
        Some(unsafe { &mut *(buf.as_mut_ptr() as *mut [[T; C]; R]) })
    }
}

impl<const D1: usize, const D2: usize, const D3: usize> Dim for (Const<D1>, Const<D2>, Const<D3>) {
    type Owned<T: Elem> = [[[T; D3]; D2]; D1];
    type Ref<'a, T: Elem> = &'a [[[T; D3]; D2]; D1];
    type Mut<'a, T: Elem> = &'a mut [[[T; D3]; D2]; D1];
    type Shape = [usize; 3];

    fn try_ref_from_parts<'a, T: Elem>(
        buf: &'a [T],
        shape: &'a [usize],
    ) -> Option<Self::Ref<'a, T>> {
        if shape != [D1, D2, D3] || buf.len() != D1.checked_mul(D2)?.checked_mul(D3)? {
            return None;
        }
        // SAFETY: `[[[T; D3]; D2]; D1]` has identical layout and alignment to `[T; D1 * D2 * D3]`.
        Some(unsafe { &*(buf.as_ptr() as *const [[[T; D3]; D2]; D1]) })
    }

    fn try_mut_from_parts<'a, T: Elem>(
        buf: &'a mut [T],
        shape: &'a [usize],
    ) -> Option<Self::Mut<'a, T>> {
        if shape != [D1, D2, D3] || buf.len() != D1.checked_mul(D2)?.checked_mul(D3)? {
            return None;
        }
        // SAFETY: `[[[T; D3]; D2]; D1]` has identical layout and alignment to `[T; D1 * D2 * D3]`.
        Some(unsafe { &mut *(buf.as_mut_ptr() as *mut [[[T; D3]; D2]; D1]) })
    }
}

fn check_dyn_parts(buf_len: usize, shape: &[usize]) -> bool {
    let expected = shape.iter().try_fold(1usize, |acc, &d| acc.checked_mul(d));
    expected == Some(buf_len)
}

impl Dim for Dyn {
    type Owned<T: Elem> = DynBuf<T>;
    type Ref<'a, T: Elem> = ArrayView<'a, T>;
    type Mut<'a, T: Elem> = ArrayViewMut<'a, T>;
    type Shape = SmallVec<[usize; 4]>;

    fn try_ref_from_parts<'a, T: Elem>(
        buf: &'a [T],
        shape: &'a [usize],
    ) -> Option<Self::Ref<'a, T>> {
        check_dyn_parts(buf.len(), shape).then_some(ArrayView { buf, shape })
    }

    fn try_mut_from_parts<'a, T: Elem>(
        buf: &'a mut [T],
        shape: &'a [usize],
    ) -> Option<Self::Mut<'a, T>> {
        check_dyn_parts(buf.len(), shape).then_some(ArrayViewMut { buf, shape })
    }
}

macro_rules! impl_dyn_tuple_dim {
    ($($generics:ident),* ; $dim:ty ; |$shape:ident| $check:expr) => {
        impl<$(const $generics: usize),*> Dim for $dim {
            type Owned<T: Elem> = DynBuf<T>;
            type Ref<'a, T: Elem> = ArrayView<'a, T>;
            type Mut<'a, T: Elem> = ArrayViewMut<'a, T>;
            type Shape = SmallVec<[usize; 4]>;

            fn try_ref_from_parts<'a, T: Elem>(
                buf: &'a [T],
                $shape: &'a [usize],
            ) -> Option<Self::Ref<'a, T>> {
                ($check && check_dyn_parts(buf.len(), $shape))
                    .then_some(ArrayView { buf, shape: $shape })
            }

            fn try_mut_from_parts<'a, T: Elem>(
                buf: &'a mut [T],
                $shape: &'a [usize],
            ) -> Option<Self::Mut<'a, T>> {
                ($check && check_dyn_parts(buf.len(), $shape))
                    .then_some(ArrayViewMut { buf, shape: $shape })
            }
        }
    };
}

impl_dyn_tuple_dim!(; (Dyn, Dyn); |s| s.len() == 2);
impl_dyn_tuple_dim!(; (Dyn, Dyn, Dyn); |s| s.len() == 3);
impl_dyn_tuple_dim!(N1; (Dyn, Const<N1>); |s| s.len() == 2 && s[1] == N1);
impl_dyn_tuple_dim!(N1; (Const<N1>, Dyn); |s| s.len() == 2 && s[0] == N1);
impl_dyn_tuple_dim!(N1; (Const<N1>, Dyn, Dyn); |s| s.len() == 3 && s[0] == N1);
impl_dyn_tuple_dim!(N1; (Dyn, Const<N1>, Dyn); |s| s.len() == 3 && s[1] == N1);
impl_dyn_tuple_dim!(N1; (Dyn, Dyn, Const<N1>); |s| s.len() == 3 && s[2] == N1);
impl_dyn_tuple_dim!(N1, N2; (Const<N1>, Const<N2>, Dyn); |s| s.len() == 3 && s[0] == N1 && s[1] == N2);
impl_dyn_tuple_dim!(N1, N2; (Const<N1>, Dyn, Const<N2>); |s| s.len() == 3 && s[0] == N1 && s[2] == N2);
impl_dyn_tuple_dim!(N1, N2; (Dyn, Const<N1>, Const<N2>); |s| s.len() == 3 && s[1] == N1 && s[2] == N2);

// --- Broadcasting ---

pub trait BaseBroadcastDim<D1, D2> {
    type Output: Dim;
}

pub trait BroadcastDim<D1, D2> {
    type Output: Dim;
}

pub type BroadcastedDim<D1, D2> = <ShapeConstraint as BroadcastDim<D1, D2>>::Output;
pub type BaseBroadcastedDim<D1, D2> = <ShapeConstraint as BaseBroadcastDim<D1, D2>>::Output;

impl<const D: usize> BroadcastDim<Const<D>, Const<D>> for ShapeConstraint {
    type Output = Const<D>;
}
impl<const D: usize> BaseBroadcastDim<Const<D>, Const<D>> for ShapeConstraint {
    type Output = Const<D>;
}

impl BroadcastDim<ScalarDim, ScalarDim> for ShapeConstraint {
    type Output = ScalarDim;
}
impl BaseBroadcastDim<ScalarDim, ScalarDim> for ShapeConstraint {
    type Output = ScalarDim;
}

impl BroadcastDim<Dyn, Dyn> for ShapeConstraint {
    type Output = Dyn;
}
impl BaseBroadcastDim<Dyn, Dyn> for ShapeConstraint {
    type Output = Dyn;
}

impl<D: Dim + NotConst1> BroadcastDim<D, Const<1>> for ShapeConstraint {
    type Output = D;
}
impl<D: Dim + NotConst1> BroadcastDim<Const<1>, D> for ShapeConstraint {
    type Output = D;
}
impl<D: Dim + NotConst1> BaseBroadcastDim<D, Const<1>> for ShapeConstraint {
    type Output = D;
}
impl<D: Dim + NotConst1> BaseBroadcastDim<Const<1>, D> for ShapeConstraint {
    type Output = D;
}

impl<D1: Dim + NonTupleDim, D2: Dim + NonTupleDim> BroadcastDim<D1, (D2, D1)> for ShapeConstraint
where
    (D2, D1): Dim,
{
    type Output = (D2, D1);
}
impl<D1: Dim + NonTupleDim, D2: Dim + NonTupleDim> BroadcastDim<(D1, D2), D2> for ShapeConstraint
where
    (D1, D2): Dim,
{
    type Output = (D1, D2);
}

impl<D: Dim + NotDyn + NonScalarDim> BroadcastDim<D, Dyn> for ShapeConstraint {
    type Output = Dyn;
}
impl<D: Dim + NotDyn + NonScalarDim> BroadcastDim<Dyn, D> for ShapeConstraint {
    type Output = Dyn;
}
impl<D: Dim + NotDyn + NonScalarDim> BaseBroadcastDim<D, Dyn> for ShapeConstraint {
    type Output = Dyn;
}
impl<D: Dim + NotDyn + NonScalarDim> BaseBroadcastDim<Dyn, D> for ShapeConstraint {
    type Output = Dyn;
}

impl<D: Dim + NonScalarDim> BroadcastDim<D, ScalarDim> for ShapeConstraint {
    type Output = D;
}
impl<D: Dim + NonScalarDim> BroadcastDim<ScalarDim, D> for ShapeConstraint {
    type Output = D;
}

impl<A1: Dim, A2: Dim, B1: Dim, B2: Dim> BroadcastDim<(A1, A2), (B1, B2)> for ShapeConstraint
where
    ShapeConstraint: BaseBroadcastDim<A1, B1>,
    ShapeConstraint: BaseBroadcastDim<A2, B2>,
    (BaseBroadcastedDim<A1, B1>, BaseBroadcastedDim<A2, B2>): Dim,
{
    type Output = (BaseBroadcastedDim<A1, B1>, BaseBroadcastedDim<A2, B2>);
}

impl<A1: Dim, A2: Dim, A3: Dim, B1: Dim, B2: Dim, B3: Dim> BroadcastDim<(A1, A2, A3), (B1, B2, B3)>
    for ShapeConstraint
where
    ShapeConstraint: BaseBroadcastDim<A1, B1>,
    ShapeConstraint: BaseBroadcastDim<A2, B2>,
    ShapeConstraint: BaseBroadcastDim<A3, B3>,
    (
        BaseBroadcastedDim<A1, B1>,
        BaseBroadcastedDim<A2, B2>,
        BaseBroadcastedDim<A3, B3>,
    ): Dim,
{
    type Output = (
        BaseBroadcastedDim<A1, B1>,
        BaseBroadcastedDim<A2, B2>,
        BaseBroadcastedDim<A3, B3>,
    );
}

// --- Dot product ---

pub trait DotDim<D1: Dim, D2: Dim> {
    type Output<T: Elem>;

    fn dot<T: RealField, S1: Storage<T, D1>, S2: Storage<T, D2>>(
        left: &Array<T, D1, S1>,
        right: &Array<T, D2, S2>,
    ) -> Self::Output<T>;
}

pub type DottedOutput<T, D1, D2> = <ShapeConstraint as DotDim<D1, D2>>::Output<T>;

impl<const N: usize> DotDim<Const<N>, Const<N>> for ShapeConstraint {
    type Output<T: Elem> = T;

    #[inline]
    fn dot<T: RealField, S1: Storage<T, Const<N>>, S2: Storage<T, Const<N>>>(
        left: &Array<T, Const<N>, S1>,
        right: &Array<T, Const<N>, S2>,
    ) -> T {
        let mut acc = T::ZERO;
        for (&a, &b) in left.as_slice().iter().zip(right.as_slice().iter()) {
            acc += a * b;
        }
        acc
    }
}

impl<D1, D2, D3> DotDim<(D1, D2), (D2, D3)> for ShapeConstraint
where
    D1: Dim + NonScalarDim,
    D2: Dim + NonScalarDim,
    D3: Dim + NonScalarDim,
    (D1, D2): Dim,
    (D2, D3): Dim,
    (D1, D3): Dim,
{
    type Output<T: Elem> = Array<T, (D1, D3)>;

    fn dot<T: RealField, S1: Storage<T, (D1, D2)>, S2: Storage<T, (D2, D3)>>(
        left: &Array<T, (D1, D2), S1>,
        right: &Array<T, (D2, D3), S2>,
    ) -> Array<T, (D1, D3)> {
        matmul_2d(
            left.as_slice(),
            left.shape(),
            right.as_slice(),
            right.shape(),
        )
    }
}

impl<D1, D2> DotDim<(D1, D2), D2> for ShapeConstraint
where
    D1: Dim + NonScalarDim,
    D2: Dim + NonScalarDim + NonTupleDim,
    (D1, D2): Dim,
{
    type Output<T: Elem> = Array<T, D1>;

    fn dot<T: RealField, S1: Storage<T, (D1, D2)>, S2: Storage<T, D2>>(
        left: &Array<T, (D1, D2), S1>,
        right: &Array<T, D2, S2>,
    ) -> Array<T, D1> {
        matmul_2d(
            left.as_slice(),
            left.shape(),
            right.as_slice(),
            right.shape(),
        )
    }
}

impl DotDim<Dyn, Dyn> for ShapeConstraint {
    type Output<T: Elem> = Array<T, Dyn>;

    fn dot<T: RealField, S1: Storage<T, Dyn>, S2: Storage<T, Dyn>>(
        left: &Array<T, Dyn, S1>,
        right: &Array<T, Dyn, S2>,
    ) -> Array<T, Dyn> {
        matmul_dyn(
            left.as_slice(),
            left.shape(),
            right.as_slice(),
            right.shape(),
        )
    }
}

// --- Square matrices ---

pub trait SquareDim: Dim {
    type SideDim: Dim;
    type IPIV: AsMut<[u32]>;

    fn ipiv(shape: &[usize]) -> Self::IPIV;
    fn order(shape: &[usize]) -> usize;
}

impl SquareDim for Dyn {
    type SideDim = Dyn;
    type IPIV = Vec<u32>;

    fn ipiv(shape: &[usize]) -> Self::IPIV {
        vec![0; shape[0]]
    }

    fn order(shape: &[usize]) -> usize {
        shape[0]
    }
}

impl<const N: usize> SquareDim for (Const<N>, Const<N>) {
    type SideDim = Const<N>;
    type IPIV = [u32; N];

    fn ipiv(_shape: &[usize]) -> Self::IPIV {
        [0; N]
    }

    fn order(_shape: &[usize]) -> usize {
        N
    }
}

impl SquareDim for (Dyn, Dyn) {
    type SideDim = Dyn;
    type IPIV = Vec<u32>;

    fn ipiv(shape: &[usize]) -> Self::IPIV {
        vec![0; shape[0]]
    }

    fn order(shape: &[usize]) -> usize {
        shape[0]
    }
}

// --- Transpose ---

pub trait TransposeDim<D: Dim> {
    type Output: Dim;
}

pub type TransposedDim<D> = <ShapeConstraint as TransposeDim<D>>::Output;

impl<D1: Dim, D2: Dim> TransposeDim<(D1, D2)> for ShapeConstraint
where
    (D2, D1): Dim,
    (D1, D2): Dim,
{
    type Output = (D2, D1);
}

// --- Indexing ---

pub trait DimGet: Dim {
    type Index;

    fn linear_index(index: Self::Index, shape: &[usize]) -> usize;
}

impl<D: Dim + NonTupleDim + NonScalarDim> DimGet for D {
    type Index = usize;

    #[inline]
    fn linear_index(index: usize, _shape: &[usize]) -> usize {
        index
    }
}

impl<D1: Dim + NonTupleDim + NonScalarDim, D2: Dim + NonTupleDim + NonScalarDim> DimGet for (D1, D2)
where
    (D1, D2): Dim,
{
    type Index = [usize; 2];

    #[inline]
    fn linear_index([a, b]: [usize; 2], shape: &[usize]) -> usize {
        assert!(
            a < shape[0] && b < shape[1],
            "index [{a}, {b}] out of bounds for shape {:?}",
            shape
        );
        a * shape[1] + b
    }
}

impl<
    D1: Dim + NonTupleDim + NonScalarDim,
    D2: Dim + NonTupleDim + NonScalarDim,
    D3: Dim + NonTupleDim + NonScalarDim,
> DimGet for (D1, D2, D3)
where
    (D1, D2, D3): Dim,
{
    type Index = [usize; 3];

    #[inline]
    fn linear_index([a, b, c]: [usize; 3], shape: &[usize]) -> usize {
        assert!(
            a < shape[0] && b < shape[1] && c < shape[2],
            "index [{a}, {b}, {c}] out of bounds for shape {:?}",
            shape
        );
        (a * shape[1] + b) * shape[2] + c
    }
}

// --- Rows ---

pub type RowDim<D> = <ShapeConstraint as DimRow<D>>::RowDim;

pub trait DimRow<D: Dim> {
    type RowDim: Dim;
}

impl<D1: Dim, D2: Dim> DimRow<(D1, D2)> for ShapeConstraint
where
    (D1, D2): Dim,
{
    type RowDim = D2;
}

impl<D1: Dim + NonTupleDim + NonScalarDim> DimRow<D1> for ShapeConstraint {
    type RowDim = ScalarDim;
}

// --- Mapping over outer dimension ---

pub trait MappableDim {
    type MappedDim<D: Dim>;
    type ElemDim: Dim;
}

impl<D1: Dim, D2: Dim> MappableDim for (D1, D2)
where
    (D1, D2): Dim,
{
    type MappedDim<D: Dim> = (D1, D);
    type ElemDim = D2;
}
