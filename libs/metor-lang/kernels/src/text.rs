//! Reads and writes text for compiled code, on every backend.
//!
//! Text that is being built is in a buffer of `size` bytes, whose last is left
//! for a NUL. Each writer takes how long the text is so far, and returns how
//! long it is then, even once that is more than fits. [`write_end`] cuts it at
//! a character.

use core::fmt::Write;
use core::ptr;
use core::slice::{from_raw_parts, from_raw_parts_mut};
use core::str::{FromStr, from_utf8};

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

/// Returns a shared byte slice, avoiding `from_raw_parts` on zero-length
/// (possibly null) pointers.
///
/// # Safety
///
/// If `len > 0`, `ptr` must be valid for reading `len` initialized bytes.
unsafe fn raw_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: `len > 0` and caller guarantees `ptr` is valid for `len` bytes.
        unsafe { from_raw_parts(ptr, len) }
    }
}

/// The start of `bytes` that is text: up to the first NUL, or the first byte
/// that is not UTF-8.
fn text(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|byte| *byte == 0);
    let bytes = &bytes[..end.unwrap_or(bytes.len())];
    match from_utf8(bytes) {
        Ok(_) => bytes,
        Err(error) => &bytes[..error.valid_up_to()],
    }
}

/// Returns the byte length of valid UTF-8 text before the first NUL in `at[..size]`.
///
/// # Safety
///
/// If `size > 0`, `at` must be valid for reading `size` bytes.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn text_len(at: *const u8, size: usize) -> usize {
    guard(0, || {
        // SAFETY: Caller guarantees `at` is valid for `size` bytes when `size > 0`.
        text(unsafe { raw_bytes(at, size) }).len()
    })
}

/// Where text goes.
struct Out {
    at: *mut u8,
    room: usize,
    len: usize,
}

impl Out {
    /// # Safety
    ///
    /// `at` must be valid for writing `size` bytes while this is used.
    unsafe fn new(at: *mut u8, size: usize, len: usize) -> Self {
        Out {
            at,
            room: size.saturating_sub(1),
            len,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let fits = self.room.saturating_sub(self.len).min(bytes.len());
        if fits > 0 {
            // SAFETY: `len + fits` is at most `room`, which is inside what
            // `new` was promised.
            unsafe { ptr::copy(bytes.as_ptr(), self.at.add(self.len), fits) };
        }
        self.len = self.len.saturating_add(bytes.len());
    }

    fn fill(&mut self, fill: char, times: usize) {
        let mut buffer = [0; 4];
        let fill = fill.encode_utf8(&mut buffer).as_bytes();
        for _ in 0..times {
            self.push(fill);
        }
    }
}

/// What follows the `:` in `{x:>8.3f}`, as the compiler packs it.
#[derive(Clone, Copy)]
struct Style {
    fill: char,
    width: usize,
    bits: u32,
}

const LEFT: u32 = 1;
const RIGHT: u32 = 2;
const CENTER: u32 = 3;
const AFTER_SIGN: u32 = 4;

impl Style {
    fn new(fill: u32, width: usize, bits: u32) -> Self {
        Style {
            fill: char::from_u32(fill).unwrap_or(' '),
            width,
            bits,
        }
    }

    fn align(self) -> u32 {
        self.bits & 7
    }

    /// What goes before a number that is not negative.
    fn sign(self) -> &'static str {
        match self.bits >> 3 & 3 {
            1 => "+",
            2 => " ",
            _ => "",
        }
    }

    fn has_prefix(self) -> bool {
        self.bits >> 5 & 1 == 1
    }

    fn kind(self) -> u8 {
        (self.bits >> 8) as u8
    }

    fn precision(self) -> Option<usize> {
        ((self.bits >> 16) as usize).checked_sub(1)
    }

    /// Writes `sign` and `body` with what fills the width. `chars` is how many
    /// characters they have.
    fn pad(self, out: &mut Out, sign: &[u8], body: &[u8], chars: usize, usual: u32) {
        let empty = self.width.saturating_sub(chars);
        let (before, inside, after) = match self.align() {
            0 if usual == LEFT => (0, 0, empty),
            LEFT => (0, 0, empty),
            CENTER => (empty / 2, 0, empty - empty / 2),
            AFTER_SIGN => (0, empty, 0),
            // To the right.
            _ => (empty, 0, 0),
        };
        out.fill(self.fill, before);
        out.push(sign);
        out.fill(self.fill, inside);
        out.push(body);
        out.fill(self.fill, after);
    }
}

/// Writes `s`, or its first characters if there is a precision.
///
/// # Safety
///
/// `out` must be valid for writing `size` bytes, and `s` for reading `s_len`,
/// which must be text. They must not overlap.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn write_text(
    out: *mut u8,
    len: usize,
    s: *const u8,
    s_len: usize,
    fill: u32,
    width: usize,
    style: u32,
    size: usize,
) -> usize {
    guard(len, || {
        // SAFETY: Caller guarantees buffer validity and non-overlap.
        let (mut out, mut s) = unsafe { (Out::new(out, size, len), raw_bytes(s, s_len)) };
        let style = Style::new(fill, width, style);
        let starts = |byte: &u8| byte & 0xC0 != 0x80;
        if let Some(most) = style.precision() {
            let mut all = s.iter().enumerate().filter(|(_, byte)| starts(byte));
            if let Some((end, _)) = all.nth(most) {
                s = &s[..end];
            }
        }
        let chars = if style.width == 0 {
            0
        } else {
            s.iter().filter(|byte| starts(byte)).count()
        };
        style.pad(&mut out, b"", s, chars, LEFT);
        out.len
    })
}

/// Capacity for the longest formatted float: 309 integer digits, a decimal
/// point, and up to [`MAX_FLOAT_PRECISION`] fractional digits.
const DIGITS_CAP: usize = 420;
const MAX_FLOAT_PRECISION: usize = 100;

struct Digits {
    bytes: [u8; DIGITS_CAP],
    len: usize,
}

impl Digits {
    fn new() -> Self {
        Digits {
            bytes: [0; DIGITS_CAP],
            len: 0,
        }
    }

    fn get(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Write for Digits {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let to = self.bytes.get_mut(self.len..self.len + s.len());
        to.ok_or(core::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}

/// Writes a number's sign, optional base prefix, and ASCII digits.
fn write_digits(out: &mut Out, style: Style, negative: bool, prefix: &str, digits: &Digits) {
    let sign_str = if negative { "-" } else { style.sign() };
    let prefix_str = if style.has_prefix() { prefix } else { "" };
    let mut header = [0_u8; 4];
    let mut header_len = 0;
    for part in [sign_str.as_bytes(), prefix_str.as_bytes()] {
        header[header_len..header_len + part.len()].copy_from_slice(part);
        header_len += part.len();
    }
    let chars = header_len + digits.len;
    style.pad(out, &header[..header_len], digits.get(), chars, RIGHT);
}

fn write_int(out: &mut Out, style: Style, negative: bool, value: u64) {
    let mut digits = Digits::new();
    // There is room, so none of these fail.
    let (prefix, _) = match style.kind() {
        b'x' => ("0x", write!(digits, "{value:x}")),
        b'X' => ("0X", write!(digits, "{value:X}")),
        b'o' => ("0o", write!(digits, "{value:o}")),
        b'b' => ("0b", write!(digits, "{value:b}")),
        _ => ("", write!(digits, "{value}")),
    };
    write_digits(out, style, negative, prefix, &digits);
}

/// Writes `e+05`, with at least two digits as Python does.
fn write_exponent(digits: &mut Digits, exponent: &str) {
    let (sign, exponent) = match exponent.strip_prefix('-') {
        Some(exponent) => ('-', exponent),
        None => ('+', exponent),
    };
    let _ = write!(digits, "e{sign}{exponent:0>2}");
}

/// Writes a float's size, given the fewest digits that read back as the same
/// float, as in `1.25e-5`. This is how Python's `repr` lays them out.
fn write_shortest(digits: &mut Digits, shortest: &Digits) {
    let shortest = from_utf8(shortest.get()).unwrap_or_default();
    let (mantissa, exponent) = shortest.split_once('e').unwrap_or((shortest, "0"));
    let exponent_value = i32::from_str(exponent).unwrap_or(0);
    let (first, rest) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let _ = match exponent_value {
        -4..0 => {
            let zeros = exponent_value.unsigned_abs() as usize - 1;
            write!(digits, "0.{:0>zeros$}{first}{rest}", "")
        }
        0..16 => {
            let whole = exponent_value as usize;
            match rest.split_at_checked(whole) {
                Some((whole, "")) => write!(digits, "{first}{whole}.0"),
                Some((whole, part)) => write!(digits, "{first}{whole}.{part}"),
                None => write!(digits, "{first}{rest:0<whole$}.0"),
            }
        }
        _ => {
            let _ = digits.write_str(mantissa);
            write_exponent(digits, exponent);
            Ok(())
        }
    };
}

macro_rules! write_float {
    ($name:ident, $float:ty) => {
        /// Writes a float, as Python does.
        ///
        /// # Safety
        ///
        /// `out` must be valid for writing `size` bytes.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $name(
            out: *mut u8,
            len: usize,
            x: $float,
            fill: u32,
            width: usize,
            style: u32,
            size: usize,
        ) -> usize {
            guard(len, || {
                // SAFETY: the caller's contract.
                let mut out = unsafe { Out::new(out, size, len) };
                let style = Style::new(fill, width, style);
                let mut digits = Digits::new();
                let abs_x = if x.is_sign_negative() { -x } else { x };
                let precision = style.precision().unwrap_or(6).min(MAX_FLOAT_PRECISION);
                // `DIGITS_CAP` fits the longest finite float with `MAX_FLOAT_PRECISION`.
                let _ = match style.kind() {
                    _ if x.is_nan() => digits.write_str("nan"),
                    _ if x.is_infinite() => digits.write_str("inf"),
                    b'f' => write!(digits, "{abs_x:.precision$}"),
                    b'e' => {
                        let mut all = Digits::new();
                        let _ = write!(all, "{abs_x:.precision$e}");
                        let all = from_utf8(all.get()).unwrap_or_default();
                        let (mantissa, exponent) = all.split_once('e').unwrap_or((all, "0"));
                        let _ = digits.write_str(mantissa);
                        write_exponent(&mut digits, exponent);
                        Ok(())
                    }
                    _ => {
                        let mut shortest = Digits::new();
                        let _ = write!(shortest, "{abs_x:e}");
                        write_shortest(&mut digits, &shortest);
                        Ok(())
                    }
                };
                let negative = x.is_sign_negative() && !x.is_nan();
                write_digits(&mut out, style, negative, "", &digits);
                out.len
            })
        }
    };
}

write_float!(write_number_f32, f32);
write_float!(write_number_f64, f64);

/// Writes an integer, as Python does.
///
/// # Safety
///
/// `out` must be valid for writing `size` bytes.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn write_number_i64(
    out: *mut u8,
    len: usize,
    x: i64,
    fill: u32,
    width: usize,
    style: u32,
    size: usize,
) -> usize {
    guard(len, || {
        // SAFETY: the caller's contract.
        let mut out = unsafe { Out::new(out, size, len) };
        let style = Style::new(fill, width, style);
        write_int(&mut out, style, x < 0, x.unsigned_abs());
        out.len
    })
}

/// Writes an integer, as Python does.
///
/// # Safety
///
/// `out` must be valid for writing `size` bytes.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn write_number_u64(
    out: *mut u8,
    len: usize,
    x: u64,
    fill: u32,
    width: usize,
    style: u32,
    size: usize,
) -> usize {
    guard(len, || {
        // SAFETY: the caller's contract.
        let mut out = unsafe { Out::new(out, size, len) };
        write_int(&mut out, Style::new(fill, width, style), false, x);
        out.len
    })
}

/// Finishes text of `len` bytes: truncates at a UTF-8 boundary and NUL-fills
/// the remaining capacity.
///
/// # Safety
///
/// If `size > 0`, `out` must be valid for reading and writing `size` bytes, of
/// which the first `len.min(size - 1)` bytes are initialized.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn write_end(out: *mut u8, len: usize, size: usize) {
    if size == 0 {
        return;
    }
    guard((), || {
        let len = len.min(size - 1);
        // SAFETY: `size > 0` and caller guarantees `out` is valid for `size`
        // bytes; bytes from `len..size` are zeroed before creating `&mut [u8]`.
        let bytes = unsafe {
            ptr::write_bytes(out.add(len), 0, size - len);
            from_raw_parts_mut(out, size)
        };
        let end = text(&bytes[..len]).len();
        bytes[end..].fill(0);
    });
}

/// Resolves a built-in text or numeric parsing kernel by symbol name.
#[cfg(not(target_family = "wasm"))]
pub fn find(name: &str) -> Option<*const ()> {
    Some(match name {
        "text_len" => text_len as *const (),
        "write_text" => write_text as *const (),
        "write_number_f32" => write_number_f32 as *const (),
        "write_number_f64" => write_number_f64 as *const (),
        "write_number_i64" => write_number_i64 as *const (),
        "write_number_u64" => write_number_u64 as *const (),
        "write_end" => write_end as *const (),
        _ => return find_parse(name),
    })
}

macro_rules! parse {
    ($($name:ident: $number:ty,)*) => {$(
        /// Parses `s` as a number, matching Rust's [`FromStr`]. Returns `1` on
        /// success, or `0` and writes `0` to `out` on failure.
        ///
        /// # Safety
        ///
        /// `out` must be valid for unaligned writes of `size_of::<$number>()`
        /// bytes, and if `len > 0`, `s` must be valid for reading `len` bytes.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $name(out: *mut $number, s: *const u8, len: usize) -> i32 {
            guard(0, || {
                // SAFETY: Caller guarantees `s` is valid for `len` bytes when `len > 0`.
                let s = unsafe { raw_bytes(s, len) };
                let value = from_utf8(s).ok().and_then(|s| <$number>::from_str(s).ok());
                // SAFETY: Caller guarantees `out` is valid for an unaligned write.
                unsafe { out.write_unaligned(value.unwrap_or_default()) };
                value.is_some().into()
            })
        }
    )*

    #[cfg(not(target_family = "wasm"))]
    fn find_parse(name: &str) -> Option<*const ()> {
        Some(match name {
            $(stringify!($name) => $name as *const (),)*
            _ => return None,
        })
    }

    /// Parses `s` as the type that `name` ends with, returning its native-endian
    /// bytes and whether parsing succeeded.
    #[cfg(all(not(target_family = "wasm"), feature = "verify"))]
    pub fn call_parse(name: &str, s: &[u8]) -> Option<(Vec<u8>, bool)> {
        $(if name == stringify!($name) {
            let mut value = <$number>::default();
            // SAFETY: both are borrowed for the call.
            let found = unsafe { $name(&raw mut value, s.as_ptr(), s.len()) };
            return Some((value.to_ne_bytes().into(), found != 0));
        })*
        None
    }
    };
}

parse! {
    parse_i8: i8,
    parse_i16: i16,
    parse_i32: i32,
    parse_i64: i64,
    parse_u8: u8,
    parse_u16: u16,
    parse_u32: u32,
    parse_u64: u64,
    parse_f32: f32,
    parse_f64: f64,
}
