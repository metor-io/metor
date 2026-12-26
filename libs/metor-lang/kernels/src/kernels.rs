//! Dense matrix kernels shared between WASM and native execution.
//!
//! Each kernel calls the same `faer` routines as `nox` for dimensions known at
//! run time. All pointers refer to row-major buffers; outputs must not overlap
//! inputs.

use core::mem::MaybeUninit;
use core::ptr;
use core::slice::{from_raw_parts, from_raw_parts_mut};

use faer::dyn_stack::{MemBuffer, MemStack, StackReq};
use faer::linalg::cholesky::llt::factor::{
    LltRegularization, cholesky_in_place, cholesky_in_place_scratch,
};
use faer::linalg::lu::partial_pivoting::{factor, inverse};
use faer::linalg::matmul::matmul;
use faer::{Accum, MatMut, MatRef, Par};
use nox::{Matrix, RealField};

/// Runs `f` and catches panics on native targets so a kernel failure never
/// unwinds across an `extern "C"` boundary and aborts the host process.
#[cfg(not(target_family = "wasm"))]
fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(fallback)
}

#[cfg(target_family = "wasm")]
fn guard<R>(_fallback: R, f: impl FnOnce() -> R) -> R {
    f()
}

/// Copies `len` elements from a possibly unaligned `src` into an aligned
/// `MemStack` slice, or borrows `src` directly when it is already aligned.
///
/// # Safety
///
/// `src` must be valid for reading `len` initialized `T` values.
unsafe fn with_input<T: Copy, R>(src: *const T, len: usize, f: impl FnOnce(&[T]) -> R) -> R {
    if len == 0 {
        return f(&[]);
    }
    if src.is_aligned() {
        // SAFETY: `src` is aligned and valid for `len` initialized `T` values.
        return f(unsafe { from_raw_parts(src, len) });
    }
    scratch(StackReq::new::<T>(len), |stack| {
        // SAFETY: `i < len` and `src` is valid for reading `len` unaligned `T` values.
        let (buf, _) = stack.make_with(len, |i| unsafe { src.add(i).read_unaligned() });
        f(&buf)
    })
}

/// Provides an initialized, aligned mutable slice of `len` elements for `dst`,
/// writing the result back to `dst` if `dst` was unaligned.
///
/// # Safety
///
/// `dst` must be valid for writing `len` `T` values and must not alias any
/// other active reference during `f`.
unsafe fn with_output<T: Copy + Default, R>(
    dst: *mut T,
    len: usize,
    f: impl FnOnce(&mut [T]) -> R,
) -> R {
    if len == 0 {
        return f(&mut []);
    }
    if dst.is_aligned() {
        // SAFETY: Zero-initializing `dst` establishes validity for `f32`/`f64`
        // before creating `&mut [T]`, preventing UB on uninitialized stack slots.
        unsafe {
            ptr::write_bytes(dst, 0, len);
            return f(from_raw_parts_mut(dst, len));
        }
    }
    scratch(StackReq::new::<T>(len), |stack| {
        let (mut buf, _) = stack.make_with(len, |_| T::default());
        let res = f(&mut buf);
        // SAFETY: `dst` is valid for writing `len * size_of::<T>()` bytes and
        // does not overlap the stack-allocated `buf`.
        unsafe {
            ptr::copy_nonoverlapping(
                buf.as_ptr().cast::<u8>(),
                dst.cast::<u8>(),
                len * size_of::<T>(),
            );
        }
        res
    })
}

macro_rules! kernels {
    ($float:ty, $matmul:ident, $transpose:ident, $inverse:ident, $cholesky:ident) => {
        /// Computes `out = left * right` for `(rows x inner) * (inner x cols)`.
        ///
        /// # Safety
        ///
        /// `out`, `left`, and `right` must be valid for `rows * cols`,
        /// `rows * inner`, and `inner * cols` elements respectively. `out`
        /// must not overlap `left` or `right`.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $matmul(
            out: *mut $float,
            left: *const $float,
            right: *const $float,
            rows: usize,
            inner: usize,
            cols: usize,
        ) {
            let (Some(out_len), Some(left_len), Some(right_len)) = (
                rows.checked_mul(cols),
                rows.checked_mul(inner),
                inner.checked_mul(cols),
            ) else {
                return;
            };
            guard((), || {
                // SAFETY: Caller guarantees buffer bounds and non-aliasing.
                unsafe {
                    with_input(left, left_len, |left| {
                        with_input(right, right_len, |right| {
                            with_output(out, out_len, |out| {
                                let out = MatMut::from_row_major_slice_mut(out, rows, cols);
                                let left = MatRef::from_row_major_slice(left, rows, inner);
                                let right = MatRef::from_row_major_slice(right, inner, cols);
                                matmul(out, Accum::Replace, left, right, 1.0, Par::Seq);
                            });
                        });
                    });
                }
            });
        }

        /// Computes `out = from^T` where `from` is `rows x cols`.
        ///
        /// # Safety
        ///
        /// `out` and `from` must be valid for `rows * cols` elements and must
        /// not overlap.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $transpose(
            out: *mut $float,
            from: *const $float,
            rows: usize,
            cols: usize,
        ) {
            if rows.checked_mul(cols).is_none() {
                return;
            }
            for row in 0..rows {
                for col in 0..cols {
                    // SAFETY: `row < rows` and `col < cols`, so both indices
                    // are in bounds of `rows * cols`; unaligned access supports
                    // 1-byte-aligned host buffers.
                    unsafe {
                        let val = from.add(row * cols + col).read_unaligned();
                        out.add(col * rows + row).write_unaligned(val);
                    }
                }
            }
        }

        /// Computes `out = from^-1` for an `n x n` matrix. Returns whether it has
        /// one by nox's rule, and fills `out` with zeros if not.
        ///
        /// # Safety
        ///
        /// `out` and `from` must be valid for `n * n` elements and must not
        /// overlap.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $inverse(out: *mut $float, from: *const $float, n: usize) -> bool {
            let Some(len) = n.checked_mul(n) else {
                return false;
            };
            guard(false, || {
                // SAFETY: Caller guarantees buffer bounds and non-aliasing.
                unsafe {
                    with_input(from, len, |from| {
                        with_output(out, len, |out| {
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
                        })
                    })
                }
            })
        }

        /// Writes the lower Cholesky factor of an `n x n` matrix to `out`.
        /// Returns whether it has one, and fills `out` with zeros if not.
        ///
        /// # Safety
        ///
        /// `out` and `from` must be valid for `n * n` elements and must not
        /// overlap.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $cholesky(
            out: *mut $float,
            from: *const $float,
            n: usize,
        ) -> bool {
            let Some(len) = n.checked_mul(n) else {
                return false;
            };
            guard(false, || {
                // SAFETY: Caller guarantees buffer bounds and non-aliasing.
                unsafe {
                    with_input(from, len, |from| {
                        with_output(out, len, |out| {
                            if !from.iter().all(|x| x.is_finite()) {
                                out.fill(0.0);
                                return false;
                            }
                            out.copy_from_slice(from);
                            let req = cholesky_in_place_scratch::<$float>(
                                n,
                                Par::Seq,
                                Default::default(),
                            );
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
                        })
                    })
                }
            })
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

/// Provides scratch space from the stack for small requests, falling back to
/// the global allocator for larger matrices.
fn scratch<R>(req: StackReq, f: impl FnOnce(&mut MemStack) -> R) -> R {
    let mut small = [MaybeUninit::uninit(); 4096];
    if req.unaligned_bytes_required() <= small.len() {
        f(MemStack::new(&mut small))
    } else {
        f(MemStack::new(&mut MemBuffer::new(req)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values at an address that no float may have.
    struct Askew {
        bytes: Vec<u8>,
        at: usize,
    }

    impl Askew {
        fn new(values: &[f64]) -> Self {
            let mut bytes = vec![0; values.len() * 8 + 8];
            let at = (0..8)
                .find(|at| (bytes.as_ptr().addr() + at) % 4 == 1)
                .expect("one of them");
            for (i, value) in values.iter().enumerate() {
                bytes[at + 8 * i..][..8].copy_from_slice(&value.to_ne_bytes());
            }
            Askew { bytes, at }
        }

        fn pointer(&mut self) -> *mut f64 {
            self.bytes[self.at..].as_mut_ptr().cast()
        }

        fn values(&self, len: usize) -> Vec<f64> {
            let (words, _) = self.bytes[self.at..][..8 * len].as_chunks();
            words.iter().map(|word| f64::from_ne_bytes(*word)).collect()
        }
    }

    fn diagonal(n: usize, value: f64) -> Vec<f64> {
        let mut all = vec![0.0; n * n];
        all.iter_mut().step_by(n + 1).for_each(|x| *x = value);
        all
    }

    /// The compiler aligns nothing it passes to a library.
    #[test]
    fn unaligned_matrices_work() {
        // The last is too large for the stack.
        for n in [1, 2, 3, 4, 24] {
            let mut from = Askew::new(&diagonal(n, 4.0));
            let mut other = Askew::new(&diagonal(n, 0.5));
            let mut out = Askew::new(&vec![f64::NAN; n * n]);
            // SAFETY: each holds `n * n` values, and none overlap.
            unsafe {
                matmul_f64(out.pointer(), from.pointer(), other.pointer(), n, n, n);
                assert_eq!(out.values(n * n), diagonal(n, 2.0));
                transpose_f64(out.pointer(), from.pointer(), n, n);
                assert_eq!(out.values(n * n), diagonal(n, 4.0));
                assert!(inverse_f64(out.pointer(), from.pointer(), n));
                assert_eq!(out.values(n * n), diagonal(n, 0.25));
                assert!(cholesky_f64(out.pointer(), from.pointer(), n));
                assert_eq!(out.values(n * n), diagonal(n, 2.0));
            }
        }
    }

    #[test]
    fn matrices_without_an_answer_are_refused() {
        for n in [1, 2, 3, 4, 7] {
            let zeros = vec![0.0_f32; n * n];
            let mut out = vec![0.0_f32; n * n];
            // SAFETY: each holds `n * n` values, and they do not overlap.
            unsafe {
                assert!(!inverse_f32(out.as_mut_ptr(), zeros.as_ptr(), n), "{n}");
                assert!(!cholesky_f32(out.as_mut_ptr(), zeros.as_ptr(), n), "{n}");
            }
        }
    }

    #[test]
    fn empty_matrices_touch_nothing() {
        let (out, from) = (ptr::null_mut::<f64>(), ptr::null::<f64>());
        // SAFETY: no element is read or written.
        unsafe {
            matmul_f64(out, from, from, 0, 3, 0);
            transpose_f64(out, from, 0, 3);
        }
    }
}
