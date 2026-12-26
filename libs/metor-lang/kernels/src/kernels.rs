//! The kernels, for any machine.
//!
//! Each does what nox does, with the same calls to faer, at a size known when
//! it runs. Addresses are to row-major elements, and nothing overlaps an output.

use core::mem::MaybeUninit;
use core::slice::{from_raw_parts, from_raw_parts_mut};

use faer::dyn_stack::{MemBuffer, MemStack, StackReq};
use faer::linalg::cholesky::llt::factor::{
    LltRegularization, cholesky_in_place, cholesky_in_place_scratch,
};
use faer::linalg::lu::partial_pivoting::{factor, inverse};
use faer::linalg::matmul::matmul;
use faer::{Accum, MatMut, MatRef, Par};
use nox::{Matrix, RealField};

macro_rules! kernels {
    ($float:ty, $matmul:ident, $transpose:ident, $inverse:ident, $cholesky:ident) => {
        /// `out = left · right`.
        ///
        /// # Safety
        ///
        /// The addresses hold matrices of these dimensions.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $matmul(
            out: *mut $float,
            left: *const $float,
            right: *const $float,
            rows: usize,
            inner: usize,
            cols: usize,
        ) {
            // SAFETY: the caller promises as much.
            let (out, left, right) = unsafe {
                (
                    from_raw_parts_mut(out, rows * cols),
                    from_raw_parts(left, rows * inner),
                    from_raw_parts(right, inner * cols),
                )
            };
            let out = MatMut::from_row_major_slice_mut(out, rows, cols);
            let left = MatRef::from_row_major_slice(left, rows, inner);
            let right = MatRef::from_row_major_slice(right, inner, cols);
            matmul(out, Accum::Replace, left, right, 1.0, Par::Seq);
        }

        /// `out = fromᵀ`, where `from` is `rows × cols`.
        ///
        /// # Safety
        ///
        /// The addresses hold matrices of these dimensions.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $transpose(
            out: *mut $float,
            from: *const $float,
            rows: usize,
            cols: usize,
        ) {
            for row in 0..rows {
                for col in 0..cols {
                    // SAFETY: the caller promises as much.
                    unsafe { *out.add(col * rows + row) = *from.add(row * cols + col) };
                }
            }
        }

        /// `out = from⁻¹`, for an `n × n` matrix. Returns whether it has one
        /// by nox's rule, and fills `out` with zeros if not.
        ///
        /// # Safety
        ///
        /// `out` and `from` hold `n * n` elements.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $inverse(out: *mut $float, from: *const $float, n: usize) -> bool {
            // SAFETY: the caller promises as much.
            let (out, from) =
                unsafe { (from_raw_parts_mut(out, n * n), from_raw_parts(from, n * n)) };
            // `Array::try_inverse` has closed forms for these.
            let done = match n {
                2 => closed::<$float, 2>(out, from),
                3 => closed::<$float, 3>(out, from),
                _ => lu_inverse(out, from, n),
            };
            if !done {
                out.fill(0.0);
            }
            done
        }

        /// Writes the lower Cholesky factor of an `n × n` matrix to `out`,
        /// returning whether it has one, and fills `out` with zeros if not.
        ///
        /// # Safety
        ///
        /// `out` and `from` hold `n * n` elements.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $cholesky(
            out: *mut $float,
            from: *const $float,
            n: usize,
        ) -> bool {
            // SAFETY: the caller promises as much.
            let (out, from) =
                unsafe { (from_raw_parts_mut(out, n * n), from_raw_parts(from, n * n)) };
            if !from.iter().all(|x| x.is_finite()) {
                out.fill(0.0);
                return false;
            }
            out.copy_from_slice(from);
            let req = cholesky_in_place_scratch::<$float>(n, Par::Seq, Default::default());
            let done = scratch(req, |stack| {
                cholesky_in_place(
                    MatMut::from_row_major_slice_mut(out, n, n),
                    LltRegularization::default(),
                    Par::Seq,
                    stack,
                    Default::default(),
                )
            });
            if done.is_err() {
                out.fill(0.0);
                return false;
            }
            for row in 0..n {
                out[row * n + row + 1..(row + 1) * n].fill(0.0);
            }
            true
        }
    };
}

kernels!(f64, matmul_f64, transpose_f64, inverse_f64, cholesky_f64);
kernels!(f32, matmul_f32, transpose_f32, inverse_f32, cholesky_f32);

fn closed<T: RealField, const N: usize>(out: &mut [T], from: &[T]) -> bool {
    let matrix = core::array::from_fn(|i| core::array::from_fn(|j| from[i * N + j]));
    let Ok(inverse) = Matrix::<T, N, N>::from_buf(matrix).try_inverse() else {
        return false;
    };
    out.copy_from_slice(inverse.into_buf().as_flattened());
    true
}

fn lu_inverse<T: RealField>(out: &mut [T], from: &[T], n: usize) -> bool {
    if !from.iter().all(|x| x.is_finite()) {
        return false;
    }
    let work = factor::lu_in_place_scratch::<u32, T>(n, n, Par::Seq, Default::default())
        .or(inverse::inverse_scratch::<u32, T>(n, Par::Seq));
    let req = StackReq::new::<T>(n * n)
        .and(StackReq::new::<u32>(2 * n))
        .and(work);
    scratch(req, |stack| {
        let (mut lu, stack) = stack.collect(from.iter().copied());
        let (mut pivots, stack) = stack.make_with(2 * n, |_| 0_u32);
        let (pivots, inverses) = pivots.split_at_mut(n);
        let mut lu = MatMut::from_row_major_slice_mut(&mut lu, n, n);
        let (_, pivots) = factor::lu_in_place(
            lu.as_mut(),
            pivots,
            inverses,
            Par::Seq,
            stack,
            Default::default(),
        );
        if !regular(lu.as_ref()) {
            return false;
        }
        let inv = MatMut::from_row_major_slice_mut(&mut *out, n, n);
        inverse::inverse(inv, lu.as_ref(), lu.as_ref(), pivots, Par::Seq, stack);
        out.iter().all(|x| x.is_finite())
    })
}

/// Whether no pivot is negligible beside the largest, as nox decides.
fn regular<T: RealField>(lu: MatRef<'_, T>) -> bool {
    let n = lu.nrows();
    let mut largest = T::ZERO;
    for i in 0..n {
        let pivot = lu[(i, i)].abs();
        if !pivot.is_finite() {
            return false;
        }
        if pivot > largest {
            largest = pivot;
        }
    }
    let least = T::from_usize(n) * largest * T::EPSILON;
    (0..n).all(|i| lu[(i, i)].abs() > least)
}

/// Lends `f` memory, from the stack if it needs little.
fn scratch<R>(req: StackReq, f: impl FnOnce(&mut MemStack) -> R) -> R {
    let mut small = [MaybeUninit::uninit(); 4096];
    if req.unaligned_bytes_required() <= small.len() {
        f(MemStack::new(&mut small))
    } else {
        f(MemStack::new(&mut MemBuffer::new(req)))
    }
}
