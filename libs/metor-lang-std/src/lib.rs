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

use self::text::{Format, Style, Text};

pub mod matrix;
mod text;
#[cfg(feature = "wasmi")]
mod wasmi;

#[cfg(feature = "wasmi")]
pub use self::wasmi::{Level, Line, add_log_to_linker, add_to_linker};

/// The address of the C function of this name, for a program that is compiled in the
/// process that runs it. Any other is linked.
#[must_use]
pub fn address(name: &str) -> Option<usize> {
    let found = math_address(name)
        .or_else(|| product_address(name))
        .or_else(|| square_address(name))
        .or_else(|| format_address(name))
        .or_else(|| parse_address(name));
    let text = (name == "metor_format_text").then_some(metor_format_text as *const ());
    found.or(text).map(|address| address.expose_provenance())
}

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

        fn math_address(name: &str) -> Option<*const ()> {
            match name {
                $(stringify!($name) => Some($name as *const ()),)*
                _ => None,
            }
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

        fn product_address(name: &str) -> Option<*const ()> {
            match name {
                $(stringify!($matmul) => Some($matmul as *const ()),)*
                _ => None,
            }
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

        fn square_address(name: &str) -> Option<*const ()> {
            match name {
                $(stringify!($name) => Some($name as *const ()),)*
                _ => None,
            }
        }
    };
}

squares! {
    f32: nox_inverse_f32 = inverse;
    f64: nox_inverse_f64 = inverse;
    f32: nox_cholesky_f32 = cholesky;
    f64: nox_cholesky_f64 = cholesky;
}

/// Makes C functions that add a number of each type to text.
macro_rules! formats {
    ($($ty:ident as $wasm:ident: $name:ident;)*) => {
        $(
            /// Adds a number to the `len` bytes of text at `out`, which has room for
            /// `room`, and changes `len`. Returns whether all of it fit.
            ///
            /// # Safety
            ///
            /// `out` has room for that, and `len` is at most `room`.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $name(
                out: *mut u8,
                len: &mut u32,
                value: $ty,
                style: u64,
                room: u32,
            ) -> bool {
                // SAFETY: the caller says so.
                let mut text = unsafe { rest(out, *len, room) };
                let fits = value.format(&mut text, Style(style)).is_ok();
                *len += text.len() as u32;
                fits
            }
        )*

        #[cfg(feature = "wasmi")]
        fn format_funcs<T: 'static>(
            store: &mut impl ::wasmi::AsContextMut<Data = T>,
            memory: ::wasmi::Memory,
        ) -> Vec<(&'static str, ::wasmi::Func)> {
            vec![$((
                stringify!($name),
                wasmi::format(store, memory, |value: $wasm, out, style| {
                    (value as $ty).format(out, style)
                }),
            )),*]
        }

        fn format_address(name: &str) -> Option<*const ()> {
            match name {
                $(stringify!($name) => Some($name as *const ()),)*
                _ => None,
            }
        }
    };
}

formats! {
    i8 as i32: metor_format_i8;
    i16 as i32: metor_format_i16;
    i32 as i32: metor_format_i32;
    i64 as i64: metor_format_i64;
    u8 as u32: metor_format_u8;
    u16 as u32: metor_format_u16;
    u32 as u32: metor_format_u32;
    u64 as u64: metor_format_u64;
    f32 as f32: metor_format_f32;
    f64 as f64: metor_format_f64;
}

/// Makes C functions that read a number of each type.
macro_rules! parses {
    ($($ty:ident: $name:ident;)*) => {
        $(
            /// Reads all of `text` as a number, as Rust's `parse` does. Writes it to `out`,
            /// and after it a `bool` that says whether it is one.
            ///
            /// # Safety
            ///
            /// `out` is aligned and has room for both. `text` views bytes that are set.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $name(out: *mut $ty, text: &Slice) {
                // SAFETY: the caller says so.
                let text = unsafe { text.text() };
                let found = text.parse::<$ty>().ok();
                // SAFETY: the caller says that there is room for both.
                unsafe {
                    out.write(found.unwrap_or_default());
                    out.add(1).cast::<bool>().write(found.is_some());
                }
            }
        )*

        #[cfg(feature = "wasmi")]
        fn parse_funcs<T: 'static>(
            store: &mut impl ::wasmi::AsContextMut<Data = T>,
            memory: ::wasmi::Memory,
        ) -> Vec<(&'static str, ::wasmi::Func)> {
            vec![$((
                stringify!($name),
                wasmi::parse::<_, $ty>(store, memory),
            )),*]
        }

        fn parse_address(name: &str) -> Option<*const ()> {
            match name {
                $(stringify!($name) => Some($name as *const ()),)*
                _ => None,
            }
        }
    };
}

parses! {
    i8: metor_parse_i8;
    i16: metor_parse_i16;
    i32: metor_parse_i32;
    i64: metor_parse_i64;
    u8: metor_parse_u8;
    u16: metor_parse_u16;
    u32: metor_parse_u32;
    u64: metor_parse_u64;
    f32: metor_parse_f32;
    f64: metor_parse_f64;
}

/// A `Slice` as an extern gets it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Slice {
    /// Where the elements are.
    pub address: u64,
    /// How many there are.
    pub len: u32,
}

impl Slice {
    /// The text that it views.
    ///
    /// # Safety
    ///
    /// Its bytes are set, and nothing changes them for as long as the text is used.
    unsafe fn text<'a>(&self) -> &'a str {
        let from = core::ptr::with_exposed_provenance(self.address as usize);
        // SAFETY: the caller says so.
        let bytes = unsafe { from_raw_parts(from, self.len as usize) };
        str::from_utf8(bytes).unwrap_or_default()
    }
}

/// Adds text to the `len` bytes of text at `out`, as [`metor_format_f64`] adds a number.
///
/// # Safety
///
/// As for that. `text` views bytes that are set, and `out` does not overlap with them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn metor_format_text(
    out: *mut u8,
    len: &mut u32,
    text: &Slice,
    style: u64,
    room: u32,
) -> bool {
    // SAFETY: the caller says so.
    let (mut to, text) = unsafe { (rest(out, *len, room), text.text()) };
    let fits = text::format_text(&mut to, text, Style(style)).is_ok();
    *len += to.len() as u32;
    fits
}

/// What is after the first `len` of the `size` bytes at `out`, as empty text.
///
/// # Safety
///
/// `out` has room for them, `len` is at most `size`, and nothing else uses the rest.
unsafe fn rest<'a>(out: *mut u8, len: u32, size: u32) -> Text<'a> {
    // SAFETY: the caller says so.
    Text::new(unsafe { room(out.add(len as usize), (size - len) as usize) })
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
        let (mut text, mut len) = (*b"x = _____", 4);
        let more = b"! and more";
        let more = Slice {
            address: more.as_ptr().expose_provenance() as u64,
            len: more.len() as u32,
        };
        // SAFETY: there is room for 9 bytes, and 10 are at `more`.
        unsafe {
            assert!(metor_format_f64(text.as_mut_ptr(), &mut len, 1.5, 0, 9));
            assert!(!metor_format_text(text.as_mut_ptr(), &mut len, &more, 0, 9));
        }
        assert_eq!((&text, len), (b"x = 1.5! ", 9));
        let mut read = Found {
            value: [9.0; 4],
            is_there: false,
        };
        let digits = b"-2.5e1";
        let digits = Slice {
            address: digits.as_ptr().expose_provenance() as u64,
            len: digits.len() as u32,
        };
        // SAFETY: a `bool` fits after the first number.
        unsafe {
            metor_parse_f64(read.value.as_mut_ptr(), &digits);
            assert!(read.value.as_ptr().add(1).cast::<bool>().read());
        }
        assert_eq!(read.value[0], -25.0);
        assert_eq!(metor_atan2_f64(1.0, 0.0), std::f64::consts::FRAC_PI_2);
    }
}
