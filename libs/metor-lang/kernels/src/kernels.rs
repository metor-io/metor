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
use faer::{MatMut, MatRef, Par};
use nox::{DotElem, Matrix, RealField};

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
        // SAFETY: Zero-initializing `dst` establishes validity for a number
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

/// Exports nox's matrix product. Integers wrap, so a signed one is the same as
/// an unsigned one.
macro_rules! products {
    ($($number:ty, $matmul:ident;)*) => {$(
        /// Computes `out = left * right` for `(rows x inner) * (inner x cols)`.
        ///
        /// # Safety
        ///
        /// `out`, `left`, and `right` must be valid for `rows * cols`,
        /// `rows * inner`, and `inner * cols` elements respectively. `out`
        /// must not overlap `left` or `right`.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $matmul(
            out: *mut $number,
            left: *const $number,
            right: *const $number,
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
                                <$number>::matmul(out, left, right, rows, inner, cols);
                            });
                        });
                    });
                }
            });
        }
    )*

    #[cfg(not(target_family = "wasm"))]
    fn find_product(name: &str) -> Option<*const ()> {
        Some(match name {
            $(stringify!($matmul) => $matmul as *const (),)*
            _ => return None,
        })
    }
    };
}

products! {
    f32, matmul_f32;
    f64, matmul_f64;
    u8, matmul_u8;
    u16, matmul_u16;
    u32, matmul_u32;
    u64, matmul_u64;
}

macro_rules! kernels {
    ($float:ty, $transpose:ident, $inverse:ident, $cholesky:ident) => {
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

kernels!(f64, transpose_f64, inverse_f64, cholesky_f64);
kernels!(f32, transpose_f32, inverse_f32, cholesky_f32);

/// Resolves any matrix or math kernel by symbol name.
#[cfg(not(target_family = "wasm"))]
pub fn find(name: &str) -> Option<*const ()> {
    Some(match name {
        "transpose_f32" => transpose_f32 as *const (),
        "transpose_f64" => transpose_f64 as *const (),
        "inverse_f32" => inverse_f32 as *const (),
        "inverse_f64" => inverse_f64 as *const (),
        "cholesky_f32" => cholesky_f32 as *const (),
        "cholesky_f64" => cholesky_f64 as *const (),
        _ => return find_product(name).or_else(|| find_math(name)),
    })
}

/// Scalar math implementations exported via [`math!`].
mod math_impl {
    pub(super) use libm::*;

    macro_rules! floored {
        ($float:ty, $fmod:ident, $copysign:ident, $floor:ident, $rest:ident, $divide:ident) => {
            /// `x % y` as Python has it, with the sign of `y`. NaN if `y` is 0.
            pub fn $rest(x: $float, y: $float) -> $float {
                let rest = $fmod(x, y);
                if rest == 0.0 {
                    $copysign(0.0, y)
                } else if (rest < 0.0) != (y < 0.0) {
                    rest + y
                } else {
                    rest
                }
            }

            /// `x // y` as CPython works it out, or `x / y` if `y` is 0.
            pub fn $divide(x: $float, y: $float) -> $float {
                if y == 0.0 {
                    return x / y;
                }
                let rest = $fmod(x, y);
                let mut quotient = (x - rest) / y;
                if rest != 0.0 && (rest < 0.0) != (y < 0.0) {
                    quotient -= 1.0;
                }
                if quotient == 0.0 {
                    return $copysign(0.0, x / y);
                }
                let floor = $floor(quotient);
                if quotient - floor > 0.5 {
                    floor + 1.0
                } else {
                    floor
                }
            }
        };
    }

    floored!(f64, fmod, copysign, floor, rest, divide);
    floored!(f32, fmodf, copysignf, floorf, restf, dividef);
}

/// Exports functions of `libm`, and those beside it, so that WASM and native code give the same
/// bits. Whatever they return for a NaN is a NaN, though not always the same.
macro_rules! math {
    ($($float:ty, $from:ident, $name:ident($($arg:ident),+);)*) => {$(
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub extern "C" fn $name($($arg: $float),+) -> $float {
            math_impl::$from($($arg),+)
        }
    )*

    /// Resolves a math kernel by symbol name.
    #[cfg(not(target_family = "wasm"))]
    fn find_math(name: &str) -> Option<*const ()> {
        $(if name == stringify!($name) {
            return Some($name as *const ());
        })*
        None
    }

    /// Calls one of these by name. Everything is bits.
    #[cfg(all(not(target_family = "wasm"), feature = "verify"))]
    pub fn call_math(name: &str, args: &[u64]) -> Option<u64> {
        let mut args = args.iter();
        $(if name == stringify!($name) {
            $(let $arg = <$float>::from_bits(*args.next()? as _);)+
            return Some($name($($arg),+).to_bits().into());
        })*
        None
    }
    };
}

math! {
    f64, sin, sin_f64(x);
    f64, cos, cos_f64(x);
    f64, tan, tan_f64(x);
    f64, asin, asin_f64(x);
    f64, acos, acos_f64(x);
    f64, atan, atan_f64(x);
    f64, atan2, atan2_f64(y, x);
    f64, exp, exp_f64(x);
    f64, log, log_f64(x);
    f64, log2, log2_f64(x);
    f64, log10, log10_f64(x);
    f64, pow, pow_f64(x, y);
    f64, hypot, hypot_f64(x, y);
    f64, floor, floor_f64(x);
    f64, ceil, ceil_f64(x);
    f64, trunc, trunc_f64(x);
    f64, roundeven, round_f64(x);
    f64, fabs, abs_f64(x);
    f64, copysign, copysign_f64(x, sign);
    f64, rest, mod_f64(x, y);
    f64, divide, floordiv_f64(x, y);
    f32, sinf, sin_f32(x);
    f32, cosf, cos_f32(x);
    f32, tanf, tan_f32(x);
    f32, asinf, asin_f32(x);
    f32, acosf, acos_f32(x);
    f32, atanf, atan_f32(x);
    f32, atan2f, atan2_f32(y, x);
    f32, expf, exp_f32(x);
    f32, logf, log_f32(x);
    f32, log2f, log2_f32(x);
    f32, log10f, log10_f32(x);
    f32, powf, pow_f32(x, y);
    f32, hypotf, hypot_f32(x, y);
    f32, floorf, floor_f32(x);
    f32, ceilf, ceil_f32(x);
    f32, truncf, trunc_f32(x);
    f32, roundevenf, round_f32(x);
    f32, fabsf, abs_f32(x);
    f32, copysignf, copysign_f32(x, sign);
    f32, restf, mod_f32(x, y);
    f32, dividef, floordiv_f32(x, y);
}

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
        if !is_nonsingular(lu.as_ref()) {
            return false;
        }
        let inv = MatMut::from_row_major_slice_mut(&mut *out, n, n);
        inverse::inverse(inv, lu.as_ref(), lu.as_ref(), pivots, Par::Seq, stack);
        out.iter().all(|x| x.is_finite())
    })
}

/// Returns whether no LU pivot is negligible relative to the largest pivot,
/// matching `nox`'s invertibility criterion.
fn is_nonsingular<T: RealField>(lu: MatRef<'_, T>) -> bool {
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

const STACK_SCRATCH_BYTES: usize = 4096;

/// Provides scratch space from the stack for small requests, falling back to
/// the global allocator for larger matrices.
fn scratch<R>(req: StackReq, f: impl FnOnce(&mut MemStack) -> R) -> R {
    let mut small = [MaybeUninit::uninit(); STACK_SCRATCH_BYTES];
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
    fn singular_matrices_return_false() {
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
    fn integers_wrap() {
        let mut out = [0_u8; 2];
        let (left, right) = ([100, 100, 255, 1], [2, 1]);
        // SAFETY: the matrices are 2 x 2 and 2 x 1, and do not overlap.
        unsafe { matmul_u8(out.as_mut_ptr(), left.as_ptr(), right.as_ptr(), 2, 2, 1) };
        assert_eq!(out, [44, 255]);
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
