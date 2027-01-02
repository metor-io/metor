//! The work on matrices that nox does. All of them are stored row by row.

use nox::array::{ArrayMut, ArrayRef, ArrayViewMut, lu_inverse};
use nox::{Const, DotElem, Dyn, RealField};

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
/// # Panics
///
/// If the length of a slice is not `n * n`.
pub fn inverse<T: RealField>(out: &mut [T], from: &[T], n: usize) -> bool {
    // The same for a size that nox has a formula for.
    macro_rules! formula {
        ($n:literal) => {{
            let from = ArrayRef::<T, (Const<$n>, Const<$n>)>::try_from_slice(from);
            let found = from.expect("it has this size").try_inverse();
            found.map(|found| out.copy_from_slice(found.as_slice()))
        }};
    }
    let found = match n {
        1 => formula!(1),
        2 => formula!(2),
        3 => formula!(3),
        _ => lu_inverse(out, from, n),
    };
    found.is_ok()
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
