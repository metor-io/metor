//! The Rust functions that the library of metor-lang calls with `@extern`.
//!
//! A program that is machine code links them by their names. For one that is WASM,
//! `add_to_linker` provides the same, with the feature `wasmi`.
//!
//! None of them panics or keeps anything between calls.
//! `libs/metor-lang/docs/externs.md` has the calling convention.

#![cfg_attr(not(any(test, feature = "wasmi")), no_std)]
#![warn(missing_debug_implementations, unreachable_pub)]

use core::slice::{from_raw_parts, from_raw_parts_mut};

pub mod matrix;
#[cfg(feature = "wasmi")]
mod wasmi;

#[cfg(feature = "wasmi")]
pub use self::wasmi::add_to_linker;

/// Makes C functions of those in `libm`, which gives the same bits on every machine.
macro_rules! math {
    ($($ty:ty: $name:ident($($arg:ident),+) = $of:ident;)*) => {
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn $name($($arg: $ty),+) -> $ty {
                libm::$of($($arg),+)
            }
        )*

        /// Wraps each of them for WASM, whose convention for numbers is the same.
        #[cfg(feature = "wasmi")]
        fn math_funcs<T: 'static>(
            store: &mut impl ::wasmi::AsContextMut<Data = T>,
        ) -> Vec<(&'static str, ::wasmi::Func)> {
            vec![$((
                stringify!($name),
                ::wasmi::Func::wrap(&mut *store, |$($arg: $ty),+| $name($($arg),+)),
            )),*]
        }
    };
}

math! {
    f64: metor_sin_f64(x) = sin;
    f64: metor_cos_f64(x) = cos;
    f64: metor_tan_f64(x) = tan;
    f64: metor_asin_f64(x) = asin;
    f64: metor_acos_f64(x) = acos;
    f64: metor_atan_f64(x) = atan;
    f64: metor_exp_f64(x) = exp;
    f64: metor_log_f64(x) = log;
    f64: metor_log2_f64(x) = log2;
    f64: metor_log10_f64(x) = log10;
    f64: metor_floor_f64(x) = floor;
    f64: metor_ceil_f64(x) = ceil;
    f64: metor_trunc_f64(x) = trunc;
    f64: metor_atan2_f64(y, x) = atan2;
    f64: metor_pow_f64(x, y) = pow;
    f64: metor_hypot_f64(x, y) = hypot;
    f64: metor_copysign_f64(x, sign) = copysign;
    f32: metor_sin_f32(x) = sinf;
    f32: metor_cos_f32(x) = cosf;
    f32: metor_tan_f32(x) = tanf;
    f32: metor_asin_f32(x) = asinf;
    f32: metor_acos_f32(x) = acosf;
    f32: metor_atan_f32(x) = atanf;
    f32: metor_exp_f32(x) = expf;
    f32: metor_log_f32(x) = logf;
    f32: metor_log2_f32(x) = log2f;
    f32: metor_log10_f32(x) = log10f;
    f32: metor_floor_f32(x) = floorf;
    f32: metor_ceil_f32(x) = ceilf;
    f32: metor_trunc_f32(x) = truncf;
    f32: metor_atan2_f32(y, x) = atan2f;
    f32: metor_pow_f32(x, y) = powf;
    f32: metor_hypot_f32(x, y) = hypotf;
    f32: metor_copysign_f32(x, sign) = copysignf;
}

/// Makes C functions of [`matrix::matmul`], for numbers of each type.
macro_rules! products {
    ($($ty:ident: $matmul:ident;)*) => {
        $(
            /// Writes the product of a `rows x inner` and an `inner x cols` to `out`.
            ///
            /// # Safety
            ///
            /// Each pointer is aligned and has room for its matrix. `left` and `right`
            /// are set, and `out` overlaps with neither.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $matmul(
                out: *mut $ty,
                left: *const $ty,
                right: *const $ty,
                rows: u32,
                inner: u32,
                cols: u32,
            ) {
                let shape = [rows, inner, cols].map(|size| size as usize);
                let [rows, inner, cols] = shape;
                // SAFETY: the caller says so.
                let (out, left, right) = unsafe {
                    (
                        room(out, rows * cols),
                        from_raw_parts(left, rows * inner),
                        from_raw_parts(right, inner * cols),
                    )
                };
                matrix::matmul(out, left, right, shape);
            }
        )*

        #[cfg(feature = "wasmi")]
        fn product_funcs<T: 'static>(
            store: &mut impl ::wasmi::AsContextMut<Data = T>,
            memory: ::wasmi::Memory,
        ) -> Vec<(&'static str, ::wasmi::Func)> {
            vec![$((
                stringify!($matmul),
                wasmi::product(store, memory, matrix::matmul::<$ty>),
            )),*]
        }
    };
}

products! {
    i8: nox_matmul_i8;
    i16: nox_matmul_i16;
    i32: nox_matmul_i32;
    i64: nox_matmul_i64;
    u8: nox_matmul_u8;
    u16: nox_matmul_u16;
    u32: nox_matmul_u32;
    u64: nox_matmul_u64;
    f32: nox_matmul_f32;
    f64: nox_matmul_f64;
}

/// Makes C functions of those that find a square matrix for another, if there is one.
macro_rules! squares {
    ($($ty:ident: $name:ident = $of:ident;)*) => {
        $(
            /// Writes the result for an `n x n` matrix to `out`, and after it a `bool`
            /// that says whether there is one.
            ///
            /// # Safety
            ///
            /// Each pointer is aligned and has room for its matrix, and `out` for the
            /// `bool` too. `from` is set, and `out` does not overlap with it.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $name(out: *mut $ty, from: *const $ty, n: u32) {
                let n = n as usize;
                // SAFETY: the caller says so.
                let (found, from) = unsafe { (room(out, n * n), from_raw_parts(from, n * n)) };
                let is_there = matrix::$of(found, from, n);
                // SAFETY: this is right after the matrix, where there is room for it.
                unsafe { out.add(n * n).cast::<bool>().write(is_there) };
            }
        )*

        #[cfg(feature = "wasmi")]
        fn square_funcs<T: 'static>(
            store: &mut impl ::wasmi::AsContextMut<Data = T>,
            memory: ::wasmi::Memory,
        ) -> Vec<(&'static str, ::wasmi::Func)> {
            vec![$((
                stringify!($name),
                wasmi::square(store, memory, matrix::$of::<$ty>),
            )),*]
        }
    };
}

squares! {
    f32: nox_inverse_f32 = inverse;
    f64: nox_inverse_f64 = inverse;
    f32: nox_cholesky_f32 = cholesky;
    f64: nox_cholesky_f64 = cholesky;
}

/// The `len` numbers at `at`, which are 0 from now on.
///
/// # Safety
///
/// `at` is aligned, has room for them, and nothing else uses it.
unsafe fn room<'a, T: nox::Field>(at: *mut T, len: usize) -> &'a mut [T] {
    // SAFETY: the caller says so, and zeros are a number.
    unsafe {
        at.write_bytes(0, len);
        from_raw_parts_mut(at, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As compiled code calls them.
    #[test]
    fn c_functions_work() {
        #[repr(C)]
        struct Found {
            value: [f64; 4],
            is_there: bool,
        }
        let mut found = Found {
            value: [9.0; 4],
            is_there: false,
        };
        let out: *mut Found = &mut found;
        let m = [4.0, 0.0, 0.0, 16.0];
        let mut product = [9.0; 2];
        // SAFETY: each has room for what it is said to have.
        unsafe {
            nox_inverse_f64(out.cast(), m.as_ptr(), 2);
            assert_eq!(
                (found.value, found.is_there),
                ([0.25, 0.0, 0.0, 0.0625], true)
            );
            nox_cholesky_f64(out.cast(), m.as_ptr(), 2);
            assert_eq!((found.value, found.is_there), ([2.0, 0.0, 0.0, 4.0], true));
            nox_inverse_f64(out.cast(), [0.0; 4].as_ptr(), 2);
            assert!(!found.is_there);
            nox_matmul_f64(
                product.as_mut_ptr(),
                m.as_ptr(),
                [1.0, 2.0].as_ptr(),
                2,
                2,
                1,
            );
        }
        assert_eq!(product, [4.0, 32.0]);
        assert_eq!(metor_atan2_f64(1.0, 0.0), std::f64::consts::FRAC_PI_2);
    }
}
