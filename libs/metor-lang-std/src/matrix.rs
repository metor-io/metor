//! The work on matrices that nox does. All of them are stored row by row.

use nox::array::{ArrayMut, ArrayRef, ArrayViewMut};
use nox::{Array, Const, DotElem, Dyn, RealField};

/// Writes `left @ right` to `out`, for a `rows x inner` and an `inner x cols`.
///
/// # Panics
///
/// If the length of a slice does not match its shape.
pub fn matmul<T: DotElem>(out: &mut [T], left: &[T], right: &[T], [rows, inner, cols]: [usize; 3]) {
    T::matmul(out, left, right, rows, inner, cols);
}

/// Writes the inverse of an `n x n` matrix to `out`, unless there is none, and says
/// whether it did.
///
/// This allocates if `n` is more than 12.
///
/// # Panics
///
/// If the length of a slice is not `n * n`.
pub fn inverse<T: RealField>(out: &mut [T], from: &[T], n: usize) -> bool {
    macro_rules! of_size {
        ($($n:literal)*) => {
            match n {
                $($n => {
                    type Square = (Const<$n>, Const<$n>);
                    let from = ArrayRef::<T, Square>::try_from_slice(from);
                    let found = from.expect("it has this size").try_inverse();
                    found.map(|found| out.copy_from_slice(found.as_slice()))
                })*
                _ => {
                    let from = from.iter().copied();
                    let from = Array::<T, (Dyn, Dyn)>::from_scalars_with_shape(from, &[n, n]);
                    from.try_inverse().map(|found| out.copy_from_slice(found.as_slice()))
                }
            }
        };
    }
    of_size!(1 2 3 4 5 6 7 8 9 10 11 12).is_ok()
}

/// Writes the lower Cholesky factor of an `n x n` matrix to `out`, unless there is
/// none, and says whether it did.
///
/// # Panics
///
/// If the length of a slice is not `n * n`.
pub fn cholesky<T: RealField>(out: &mut [T], from: &[T], n: usize) -> bool {
    out.copy_from_slice(from);
    let shape = [n, n];
    let view = ArrayViewMut::from_buf_shape_unchecked(out, &shape);
    let out = ArrayMut::<T, (Dyn, Dyn)>::try_from_view_mut(view);
    out.expect("it has this size").try_cholesky_mut().is_ok()
}
