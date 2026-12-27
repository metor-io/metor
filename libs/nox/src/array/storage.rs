use smallvec::SmallVec;

use crate::{
    Const, Dim, Dyn, Elem, ScalarDim,
    array::{ArrayView, ArrayViewMut, dynamic::DynBuf},
    utils::calculate_strides,
};

/// Read-only contiguous buffer backing an [`Array`](crate::Array).
pub trait Storage<T: Elem, D: Dim> {
    fn as_slice(&self) -> &[T];
    fn shape(&self) -> &[usize];
    fn dim_shape(&self) -> D::Shape;
    fn strides(&self) -> D::Shape;
    fn as_ref(&self) -> D::Ref<'_, T>;
}

/// Mutable contiguous buffer backing an [`Array`](crate::Array).
pub trait StorageMut<T: Elem, D: Dim>: Storage<T, D> {
    fn as_mut_slice(&mut self) -> &mut [T];
    fn as_mut(&mut self) -> D::Mut<'_, T>;
    fn view_mut(&mut self) -> ArrayViewMut<'_, T>;
}

/// Owned buffer that can be allocated for a given shape.
pub trait OwnedStorage<T: Elem, D: Dim>: StorageMut<T, D> + Clone {
    fn zeroed(dims: &[usize]) -> Self;
}

// --- ScalarDim: T, &T, &mut T ---

impl<T: Elem> Storage<T, ScalarDim> for T {
    #[inline]
    fn as_slice(&self) -> &[T] {
        core::slice::from_ref(self)
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 0] {
        []
    }
    #[inline]
    fn strides(&self) -> [usize; 0] {
        []
    }
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: Elem> StorageMut<T, ScalarDim> for T {
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        core::slice::from_mut(self)
    }
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: core::slice::from_mut(self),
            shape: &[],
        }
    }
}

impl<T: Elem> OwnedStorage<T, ScalarDim> for T {
    #[inline]
    fn zeroed(_dims: &[usize]) -> Self {
        T::default()
    }
}

impl<T: Elem> Storage<T, ScalarDim> for &T {
    #[inline]
    fn as_slice(&self) -> &[T] {
        core::slice::from_ref(*self)
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 0] {
        []
    }
    #[inline]
    fn strides(&self) -> [usize; 0] {
        []
    }
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: Elem> Storage<T, ScalarDim> for &mut T {
    #[inline]
    fn as_slice(&self) -> &[T] {
        core::slice::from_ref(*self)
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 0] {
        []
    }
    #[inline]
    fn strides(&self) -> [usize; 0] {
        []
    }
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: Elem> StorageMut<T, ScalarDim> for &mut T {
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        core::slice::from_mut(*self)
    }
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: core::slice::from_mut(*self),
            shape: &[],
        }
    }
}

// --- Const<N>: [T; N], &[T; N], &mut [T; N] ---

impl<T: Elem, const N: usize> Storage<T, Const<N>> for [T; N] {
    #[inline]
    fn as_slice(&self) -> &[T] {
        self
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[N]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 1] {
        [N]
    }
    #[inline]
    fn strides(&self) -> [usize; 1] {
        [1]
    }
    #[inline]
    fn as_ref(&self) -> &[T; N] {
        self
    }
}

impl<T: Elem, const N: usize> StorageMut<T, Const<N>> for [T; N] {
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        self
    }
    #[inline]
    fn as_mut(&mut self) -> &mut [T; N] {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: self,
            shape: &[N],
        }
    }
}

impl<T: Elem, const N: usize> OwnedStorage<T, Const<N>> for [T; N] {
    #[inline]
    fn zeroed(_dims: &[usize]) -> Self {
        [T::default(); N]
    }
}

impl<T: Elem, const N: usize> Storage<T, Const<N>> for &[T; N] {
    #[inline]
    fn as_slice(&self) -> &[T] {
        *self
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[N]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 1] {
        [N]
    }
    #[inline]
    fn strides(&self) -> [usize; 1] {
        [1]
    }
    #[inline]
    fn as_ref(&self) -> &[T; N] {
        self
    }
}

impl<T: Elem, const N: usize> Storage<T, Const<N>> for &mut [T; N] {
    #[inline]
    fn as_slice(&self) -> &[T] {
        &**self
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[N]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 1] {
        [N]
    }
    #[inline]
    fn strides(&self) -> [usize; 1] {
        [1]
    }
    #[inline]
    fn as_ref(&self) -> &[T; N] {
        self
    }
}

impl<T: Elem, const N: usize> StorageMut<T, Const<N>> for &mut [T; N] {
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        &mut **self
    }
    #[inline]
    fn as_mut(&mut self) -> &mut [T; N] {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: &mut **self,
            shape: &[N],
        }
    }
}

// --- (Const<R>, Const<C>): [[T; C]; R], &[[T; C]; R], &mut [[T; C]; R] ---

impl<T: Elem, const R: usize, const C: usize> Storage<T, (Const<R>, Const<C>)> for [[T; C]; R] {
    #[inline]
    fn as_slice(&self) -> &[T] {
        self.as_flattened()
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[R, C]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 2] {
        [R, C]
    }
    #[inline]
    fn strides(&self) -> [usize; 2] {
        [C, 1]
    }
    #[inline]
    fn as_ref(&self) -> &[[T; C]; R] {
        self
    }
}

impl<T: Elem, const R: usize, const C: usize> StorageMut<T, (Const<R>, Const<C>)> for [[T; C]; R] {
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        self.as_flattened_mut()
    }
    #[inline]
    fn as_mut(&mut self) -> &mut [[T; C]; R] {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: self.as_flattened_mut(),
            shape: &[R, C],
        }
    }
}

impl<T: Elem, const R: usize, const C: usize> OwnedStorage<T, (Const<R>, Const<C>)>
    for [[T; C]; R]
{
    #[inline]
    fn zeroed(_dims: &[usize]) -> Self {
        [[T::default(); C]; R]
    }
}

impl<T: Elem, const R: usize, const C: usize> Storage<T, (Const<R>, Const<C>)> for &[[T; C]; R] {
    #[inline]
    fn as_slice(&self) -> &[T] {
        self.as_flattened()
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[R, C]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 2] {
        [R, C]
    }
    #[inline]
    fn strides(&self) -> [usize; 2] {
        [C, 1]
    }
    #[inline]
    fn as_ref(&self) -> &[[T; C]; R] {
        self
    }
}

impl<T: Elem, const R: usize, const C: usize> Storage<T, (Const<R>, Const<C>)>
    for &mut [[T; C]; R]
{
    #[inline]
    fn as_slice(&self) -> &[T] {
        self.as_flattened()
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[R, C]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 2] {
        [R, C]
    }
    #[inline]
    fn strides(&self) -> [usize; 2] {
        [C, 1]
    }
    #[inline]
    fn as_ref(&self) -> &[[T; C]; R] {
        self
    }
}

impl<T: Elem, const R: usize, const C: usize> StorageMut<T, (Const<R>, Const<C>)>
    for &mut [[T; C]; R]
{
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        self.as_flattened_mut()
    }
    #[inline]
    fn as_mut(&mut self) -> &mut [[T; C]; R] {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: self.as_flattened_mut(),
            shape: &[R, C],
        }
    }
}

// --- (Const<D1>, Const<D2>, Const<D3>): [[[T; D3]; D2]; D1] ---

impl<T: Elem, const D1: usize, const D2: usize, const D3: usize>
    Storage<T, (Const<D1>, Const<D2>, Const<D3>)> for [[[T; D3]; D2]; D1]
{
    #[inline]
    fn as_slice(&self) -> &[T] {
        self.as_flattened().as_flattened()
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[D1, D2, D3]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 3] {
        [D1, D2, D3]
    }
    #[inline]
    fn strides(&self) -> [usize; 3] {
        [D2 * D3, D3, 1]
    }
    #[inline]
    fn as_ref(&self) -> &[[[T; D3]; D2]; D1] {
        self
    }
}

impl<T: Elem, const D1: usize, const D2: usize, const D3: usize>
    StorageMut<T, (Const<D1>, Const<D2>, Const<D3>)> for [[[T; D3]; D2]; D1]
{
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        self.as_flattened_mut().as_flattened_mut()
    }
    #[inline]
    fn as_mut(&mut self) -> &mut [[[T; D3]; D2]; D1] {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: self.as_flattened_mut().as_flattened_mut(),
            shape: &[D1, D2, D3],
        }
    }
}

impl<T: Elem, const D1: usize, const D2: usize, const D3: usize>
    OwnedStorage<T, (Const<D1>, Const<D2>, Const<D3>)> for [[[T; D3]; D2]; D1]
{
    #[inline]
    fn zeroed(_dims: &[usize]) -> Self {
        [[[T::default(); D3]; D2]; D1]
    }
}

impl<T: Elem, const D1: usize, const D2: usize, const D3: usize>
    Storage<T, (Const<D1>, Const<D2>, Const<D3>)> for &[[[T; D3]; D2]; D1]
{
    #[inline]
    fn as_slice(&self) -> &[T] {
        self.as_flattened().as_flattened()
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[D1, D2, D3]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 3] {
        [D1, D2, D3]
    }
    #[inline]
    fn strides(&self) -> [usize; 3] {
        [D2 * D3, D3, 1]
    }
    #[inline]
    fn as_ref(&self) -> &[[[T; D3]; D2]; D1] {
        self
    }
}

impl<T: Elem, const D1: usize, const D2: usize, const D3: usize>
    Storage<T, (Const<D1>, Const<D2>, Const<D3>)> for &mut [[[T; D3]; D2]; D1]
{
    #[inline]
    fn as_slice(&self) -> &[T] {
        self.as_flattened().as_flattened()
    }
    #[inline]
    fn shape(&self) -> &[usize] {
        &[D1, D2, D3]
    }
    #[inline]
    fn dim_shape(&self) -> [usize; 3] {
        [D1, D2, D3]
    }
    #[inline]
    fn strides(&self) -> [usize; 3] {
        [D2 * D3, D3, 1]
    }
    #[inline]
    fn as_ref(&self) -> &[[[T; D3]; D2]; D1] {
        self
    }
}

impl<T: Elem, const D1: usize, const D2: usize, const D3: usize>
    StorageMut<T, (Const<D1>, Const<D2>, Const<D3>)> for &mut [[[T; D3]; D2]; D1]
{
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        self.as_flattened_mut().as_flattened_mut()
    }
    #[inline]
    fn as_mut(&mut self) -> &mut [[[T; D3]; D2]; D1] {
        self
    }
    #[inline]
    fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
        ArrayViewMut {
            buf: self.as_flattened_mut().as_flattened_mut(),
            shape: &[D1, D2, D3],
        }
    }
}

// --- Dynamic / Mixed Dimensions: DynBuf<T>, ArrayView<'a, T>, ArrayViewMut<'a, T> ---

macro_rules! impl_dyn_storage {
    ($($generics:ident),* ; $dim:ty) => {
        impl<T: Elem $(, const $generics: usize)*> Storage<T, $dim> for DynBuf<T> {
            #[inline]
            fn as_slice(&self) -> &[T] {
                &self.storage
            }
            #[inline]
            fn shape(&self) -> &[usize] {
                &self.shape
            }
            #[inline]
            fn dim_shape(&self) -> SmallVec<[usize; 4]> {
                self.shape.clone()
            }
            #[inline]
            fn strides(&self) -> SmallVec<[usize; 4]> {
                self.strides.clone()
            }
            #[inline]
            fn as_ref(&self) -> ArrayView<'_, T> {
                ArrayView {
                    buf: &self.storage,
                    shape: &self.shape,
                }
            }
        }

        impl<T: Elem $(, const $generics: usize)*> StorageMut<T, $dim> for DynBuf<T> {
            #[inline]
            fn as_mut_slice(&mut self) -> &mut [T] {
                &mut self.storage
            }
            #[inline]
            fn as_mut(&mut self) -> ArrayViewMut<'_, T> {
                ArrayViewMut {
                    buf: &mut self.storage,
                    shape: &self.shape,
                }
            }
            #[inline]
            fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
                ArrayViewMut {
                    buf: &mut self.storage,
                    shape: &self.shape,
                }
            }
        }

        impl<T: Elem $(, const $generics: usize)*> OwnedStorage<T, $dim> for DynBuf<T> {
            #[inline]
            fn zeroed(dims: &[usize]) -> Self {
                DynBuf::zeroed(dims)
            }
        }

        impl<T: Elem $(, const $generics: usize)*> Storage<T, $dim> for ArrayView<'_, T> {
            #[inline]
            fn as_slice(&self) -> &[T] {
                self.buf
            }
            #[inline]
            fn shape(&self) -> &[usize] {
                self.shape
            }
            #[inline]
            fn dim_shape(&self) -> SmallVec<[usize; 4]> {
                SmallVec::from_slice(self.shape)
            }
            #[inline]
            fn strides(&self) -> SmallVec<[usize; 4]> {
                calculate_strides(self.shape)
            }
            #[inline]
            fn as_ref(&self) -> ArrayView<'_, T> {
                *self
            }
        }

        impl<T: Elem $(, const $generics: usize)*> Storage<T, $dim> for ArrayViewMut<'_, T> {
            #[inline]
            fn as_slice(&self) -> &[T] {
                self.buf
            }
            #[inline]
            fn shape(&self) -> &[usize] {
                self.shape
            }
            #[inline]
            fn dim_shape(&self) -> SmallVec<[usize; 4]> {
                SmallVec::from_slice(self.shape)
            }
            #[inline]
            fn strides(&self) -> SmallVec<[usize; 4]> {
                calculate_strides(self.shape)
            }
            #[inline]
            fn as_ref(&self) -> ArrayView<'_, T> {
                self.as_view()
            }
        }

        impl<T: Elem $(, const $generics: usize)*> StorageMut<T, $dim> for ArrayViewMut<'_, T> {
            #[inline]
            fn as_mut_slice(&mut self) -> &mut [T] {
                self.buf
            }
            #[inline]
            fn as_mut(&mut self) -> ArrayViewMut<'_, T> {
                ArrayViewMut {
                    buf: self.buf,
                    shape: self.shape,
                }
            }
            #[inline]
            fn view_mut(&mut self) -> ArrayViewMut<'_, T> {
                ArrayViewMut {
                    buf: self.buf,
                    shape: self.shape,
                }
            }
        }
    };
}

impl_dyn_storage!(; Dyn);
impl_dyn_storage!(; (Dyn, Dyn));
impl_dyn_storage!(; (Dyn, Dyn, Dyn));
impl_dyn_storage!(N1; (Dyn, Const<N1>));
impl_dyn_storage!(N1; (Const<N1>, Dyn));
impl_dyn_storage!(N1; (Const<N1>, Dyn, Dyn));
impl_dyn_storage!(N1; (Dyn, Const<N1>, Dyn));
impl_dyn_storage!(N1; (Dyn, Dyn, Const<N1>));
impl_dyn_storage!(N1, N2; (Const<N1>, Const<N2>, Dyn));
impl_dyn_storage!(N1, N2; (Const<N1>, Dyn, Const<N2>));
impl_dyn_storage!(N1, N2; (Dyn, Const<N1>, Const<N2>));
