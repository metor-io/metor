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

/// How long the text at `at` is.
///
/// # Safety
///
/// `at` must be valid for reading `size` bytes.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn text_len(at: *const u8, size: usize) -> usize {
    // SAFETY: the caller's contract.
    text(unsafe { from_raw_parts(at, size) }).len()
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
    // SAFETY: the caller's contract.
    let (mut out, mut s) = unsafe { (Out::new(out, size, len), from_raw_parts(s, s_len)) };
    let style = Style::new(fill, width, style);
    let starts = |byte: &u8| byte & 0xC0 != 0x80;
    if let Some(most) = style.precision() {
        let mut all = s.iter().enumerate().filter(|(_, byte)| starts(byte));
        if let Some((end, _)) = all.nth(most) {
            s = &s[..end];
        }
    }
    let chars = match style.width {
        0 => 0,
        _ => s.iter().filter(|byte| starts(byte)).count(),
    };
    style.pad(&mut out, b"", s, chars, LEFT);
    out.len
}

/// Has room for the longest number: 309 digits, a point, and 100 more.
struct Digits {
    bytes: [u8; 420],
    len: usize,
}

impl Digits {
    fn new() -> Self {
        Digits {
            bytes: [0; 420],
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

/// Writes a number's sign and digits, which are all ASCII.
fn write_digits(out: &mut Out, style: Style, negative: bool, prefix: &str, digits: &Digits) {
    let mut sign = Digits::new();
    let _ = sign.write_str(if negative { "-" } else { style.sign() });
    if style.has_prefix() {
        let _ = sign.write_str(prefix);
    }
    let chars = sign.len + digits.len;
    style.pad(out, sign.get(), digits.get(), chars, RIGHT);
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
            // SAFETY: the caller's contract.
            let mut out = unsafe { Out::new(out, size, len) };
            let style = Style::new(fill, width, style);
            let mut digits = Digits::new();
            let size = if x.is_sign_negative() { -x } else { x };
            let precision = style.precision().unwrap_or(6);
            // There is room, so none of these fail.
            let _ = match style.kind() {
                _ if x.is_nan() => digits.write_str("nan"),
                _ if x.is_infinite() => digits.write_str("inf"),
                b'f' => write!(digits, "{size:.precision$}"),
                b'e' => {
                    let mut all = Digits::new();
                    let _ = write!(all, "{size:.precision$e}");
                    let all = from_utf8(all.get()).unwrap_or_default();
                    let (mantissa, exponent) = all.split_once('e').unwrap_or((all, "0"));
                    let _ = digits.write_str(mantissa);
                    write_exponent(&mut digits, exponent);
                    Ok(())
                }
                _ => {
                    let mut shortest = Digits::new();
                    let _ = write!(shortest, "{size:e}");
                    write_shortest(&mut digits, &shortest);
                    Ok(())
                }
            };
            let negative = x.is_sign_negative() && !x.is_nan();
            write_digits(&mut out, style, negative, "", &digits);
            out.len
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
    // SAFETY: the caller's contract.
    let mut out = unsafe { Out::new(out, size, len) };
    let style = Style::new(fill, width, style);
    write_int(&mut out, style, x < 0, x.unsigned_abs());
    out.len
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
    // SAFETY: the caller's contract.
    let mut out = unsafe { Out::new(out, size, len) };
    write_int(&mut out, Style::new(fill, width, style), false, x);
    out.len
}

/// Finishes text of `len` bytes: cuts what does not fit at a character, and
/// all that follows a NUL, and fills the rest with NULs.
///
/// # Safety
///
/// `out` must be valid for reading and writing `size` bytes, of which the
/// first `len` are written, or all but the last if `len` is more than fits.
#[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
pub unsafe extern "C" fn write_end(out: *mut u8, len: usize, size: usize) {
    let len = len.min(size.saturating_sub(1));
    // SAFETY: the caller's contract. What is not written yet is zeroed before
    // it is borrowed.
    let bytes = unsafe {
        ptr::write_bytes(out.add(len), 0, size - len);
        from_raw_parts_mut(out, size)
    };
    let end = text(&bytes[..len]).len();
    bytes[end..].fill(0);
}

macro_rules! parse {
    ($($name:ident: $number:ty,)*) => {$(
        /// Reads a number that is all of `s`, as Rust's `parse` does. Returns
        /// whether it is one, and leaves 0 if not.
        ///
        /// # Safety
        ///
        /// `out` must be valid for writing a number, though it need not be
        /// aligned, and `s` for reading `len` bytes.
        #[cfg_attr(target_family = "wasm", unsafe(no_mangle))]
        pub unsafe extern "C" fn $name(out: *mut $number, s: *const u8, len: usize) -> i32 {
            // SAFETY: the caller's contract.
            let s = unsafe { from_raw_parts(s, len) };
            let value = from_utf8(s).ok().and_then(|s| <$number>::from_str(s).ok());
            // SAFETY: as above.
            unsafe { out.write_unaligned(value.unwrap_or_default()) };
            value.is_some().into()
        }
    )*

    /// Where one of these is, by name.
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
            $(stringify!($name) => $name as *const (),)*
            _ => return None,
        })
    }

    /// Parses `s` as the type that `name` ends with. Gives its bytes.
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
