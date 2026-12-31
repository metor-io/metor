//! Adds numbers and text to text, as Python's `format` does.

use core::fmt::{Error, Result, Write};
use core::str::from_utf8;

/// What is after the `:` in `{x:>8.3f}`, as the compiler packs it.
///
/// | Bits | |
/// |---|---|
/// | 0-2 | 1 to 4 for `<`, `>`, `^`, or `=`, and 0 if none is there |
/// | 3-4 | 1 for a `+`, 2 for a space |
/// | 5 | `#` |
/// | 8-15 | The letter at the end, or 0 |
/// | 16-31 | The precision and 1, or 0 |
/// | 32-52 | The character that fills the width |
/// | 53-63 | The width |
#[derive(Clone, Copy, Debug)]
pub(crate) struct Style(pub u64);

/// The most digits after the point.
const MOST_PRECISE: usize = 100;

impl Style {
    fn has_prefix(self) -> bool {
        self.0 >> 5 & 1 == 1
    }

    fn letter(self) -> u8 {
        (self.0 >> 8) as u8
    }

    fn precision(self) -> Option<usize> {
        usize::from((self.0 >> 16) as u16).checked_sub(1)
    }

    fn fill(self) -> char {
        char::from_u32((self.0 >> 32) as u32 & 0x1F_FFFF).unwrap_or(' ')
    }

    fn width(self) -> usize {
        (self.0 >> 53) as usize
    }

    /// Writes `sign` and then `body`, with what fills the width. Text goes to the left
    /// of that, and a number to the right.
    fn pad(self, out: &mut Text<'_>, sign: &str, body: &str, is_number: bool) -> Result {
        let empty = match self.width() {
            0 => 0,
            width => width.saturating_sub(sign.len() + body.chars().count()),
        };
        let (before, inside) = match self.0 & 7 {
            0 if is_number => (empty, 0),
            2 => (empty, 0),
            3 => (empty / 2, 0),
            4 => (0, empty),
            _ => (0, 0),
        };
        self.repeat(out, before)?;
        out.write_str(sign)?;
        self.repeat(out, inside)?;
        out.write_str(body)?;
        self.repeat(out, empty - before - inside)
    }

    fn repeat(self, out: &mut Text<'_>, times: usize) -> Result {
        (0..times).try_for_each(|_| out.write_char(self.fill()))
    }

    /// Writes a number's sign, what its base starts with, and its digits.
    fn number(self, out: &mut Text<'_>, negative: bool, prefix: &str, digits: &str) -> Result {
        let sign = match self.0 >> 3 & 3 {
            _ if negative => "-",
            1 => "+",
            2 => " ",
            _ => "",
        };
        let mut both = Digits::<4>::new();
        both.write_str(sign)?;
        if self.has_prefix() {
            both.write_str(prefix)?;
        }
        self.pad(out, both.get(), digits, true)
    }
}

/// Text that is added to a buffer. What does not fit is cut at a character, and is an
/// error, after which nothing more is added.
#[derive(Debug)]
pub(crate) struct Text<'a> {
    room: &'a mut [u8],
    len: usize,
}

impl<'a> Text<'a> {
    pub(crate) fn new(room: &'a mut [u8]) -> Self {
        Text { room, len: 0 }
    }

    /// How many bytes are added.
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

impl Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> Result {
        let room = &mut self.room[self.len..];
        let count = s.floor_char_boundary(room.len());
        room[..count].copy_from_slice(&s.as_bytes()[..count]);
        self.len += count;
        match count == s.len() {
            true => Ok(()),
            false => Err(Error),
        }
    }
}

/// Up to `N` bytes of text.
struct Digits<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Digits<N> {
    fn new() -> Self {
        Digits {
            bytes: [0; N],
            len: 0,
        }
    }

    fn get(&self) -> &str {
        from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl<const N: usize> Write for Digits<N> {
    fn write_str(&mut self, s: &str) -> Result {
        let to = self.bytes.get_mut(self.len..self.len + s.len());
        to.ok_or(Error)?.copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}

/// A number that [`Style`] can write.
pub(crate) trait Format: Copy {
    /// Adds it to `out`. It is an error if there is no room for all of it.
    fn format(self, out: &mut Text<'_>, style: Style) -> Result;
}

fn write_int(out: &mut Text<'_>, style: Style, negative: bool, size: u128) -> Result {
    let mut digits = Digits::<64>::new();
    let prefix = match style.letter() {
        b'x' => write!(digits, "{size:x}").map(|()| "0x"),
        b'X' => write!(digits, "{size:X}").map(|()| "0X"),
        b'o' => write!(digits, "{size:o}").map(|()| "0o"),
        b'b' => write!(digits, "{size:b}").map(|()| "0b"),
        _ => write!(digits, "{size}").map(|()| ""),
    }?;
    style.number(out, negative, prefix, digits.get())
}

macro_rules! ints {
    ($($ty:ty)*) => {
        $(
            impl Format for $ty {
                fn format(self, out: &mut Text<'_>, style: Style) -> Result {
                    let value = i128::from(self);
                    write_int(out, style, value < 0, value.unsigned_abs())
                }
            }
        )*
    };
}

ints!(i8 i16 i32 i64 u8 u16 u32 u64);

/// Has room for the longest float: 309 digits, a point, and [`MOST_PRECISE`] more.
type FloatDigits = Digits<{ 309 + 1 + MOST_PRECISE }>;

/// Writes `e+05`, with at least two digits as Python does.
fn write_exponent(digits: &mut FloatDigits, exponent: i32) -> Result {
    let sign = if exponent < 0 { '-' } else { '+' };
    write!(digits, "e{sign}{:02}", exponent.unsigned_abs())
}

/// Splits `1.25e-5` into `1.25` and -5.
fn split(text: &str) -> (&str, i32) {
    let (mantissa, exponent) = text.split_once('e').unwrap_or((text, ""));
    (mantissa, exponent.parse().unwrap_or(0))
}

/// Writes the fewest digits that read back as the same float, given as `1.25e-5`. This
/// is how Python's `repr` lays them out.
fn write_shortest(digits: &mut FloatDigits, shortest: &str) -> Result {
    let (mantissa, exponent) = split(shortest);
    let (first, rest) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let size = exponent.unsigned_abs() as usize;
    match exponent {
        -4..0 => write!(digits, "0.{:0>zeros$}{first}{rest}", "", zeros = size - 1),
        0..16 => match rest.split_at_checked(size) {
            Some((whole, "")) => write!(digits, "{first}{whole}.0"),
            Some((whole, part)) => write!(digits, "{first}{whole}.{part}"),
            None => write!(digits, "{first}{rest:0<size$}.0"),
        },
        _ => {
            digits.write_str(mantissa)?;
            write_exponent(digits, exponent)
        }
    }
}

macro_rules! floats {
    ($($ty:ty)*) => {
        $(
            impl Format for $ty {
                fn format(self, out: &mut Text<'_>, style: Style) -> Result {
                    let size = self.abs();
                    let precision = style.precision().unwrap_or(6).min(MOST_PRECISE);
                    let mut digits = FloatDigits::new();
                    let mut parts = FloatDigits::new();
                    match style.letter() {
                        _ if self.is_nan() => digits.write_str("nan")?,
                        _ if self.is_infinite() => digits.write_str("inf")?,
                        b'f' => write!(digits, "{size:.precision$}")?,
                        b'e' => {
                            write!(parts, "{size:.precision$e}")?;
                            let (mantissa, exponent) = split(parts.get());
                            digits.write_str(mantissa)?;
                            write_exponent(&mut digits, exponent)?;
                        }
                        _ => {
                            write!(parts, "{size:e}")?;
                            write_shortest(&mut digits, parts.get())?;
                        }
                    }
                    let negative = self.is_sign_negative() && !self.is_nan();
                    style.number(out, negative, "", digits.get())
                }
            }
        )*
    };
}

floats!(f32 f64);

/// Adds text, or as many of its first characters as the precision says.
pub(crate) fn format_text(out: &mut Text<'_>, text: &str, style: Style) -> Result {
    let end = style
        .precision()
        .and_then(|most| text.char_indices().nth(most));
    let text = end.map_or(text, |(end, _)| &text[..end]);
    style.pad(out, "", text, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs a style: its fill, alignment, sign, `#`, width, precision, and letter.
    fn style(
        (fill, align): (char, u64),
        (sign, prefix): (u64, bool),
        width: u64,
        precision: Option<u64>,
        letter: char,
    ) -> Style {
        let numbers = precision.map_or(0, |most| most + 1) << 16 | width << 53;
        let flags = align | sign << 3 | u64::from(prefix) << 5;
        Style(flags | (letter as u64) << 8 | numbers | (fill as u64) << 32)
    }

    fn show(number: impl Format, style: Style) -> String {
        let mut room = [0; 1200];
        let mut out = Text::new(&mut room);
        number.format(&mut out, style).expect("there is room");
        let len = out.len();
        String::from_utf8(room[..len].into()).expect("it is text")
    }

    #[test]
    fn numbers_look_as_in_python() {
        const PLAIN: Style = Style(0);
        let fixed = |precision| style((' ', 0), (0, false), 0, Some(precision), 'f');
        let science = |precision| style((' ', 0), (0, false), 0, Some(precision), 'e');
        for (found, expected) in [
            (show(i64::MIN, PLAIN), "-9223372036854775808"),
            (show(u64::MAX, PLAIN), "18446744073709551615"),
            (
                show(-5_i8, style(('0', 4), (0, false), 4, None, 'd')),
                "-005",
            ),
            (
                show(5_u8, style(('*', 3), (1, false), 5, None, 'd')),
                "*+5**",
            ),
            (
                show(255_u8, style(('0', 4), (0, true), 6, None, 'x')),
                "0x00ff",
            ),
            (
                show(255_u8, style((' ', 0), (2, true), 8, None, 'X')),
                "    0XFF",
            ),
            (
                show(-5_i32, style((' ', 1), (0, true), 8, None, 'b')),
                "-0b101  ",
            ),
            (
                show(8_i16, style((' ', 2), (0, true), 5, None, 'o')),
                " 0o10",
            ),
            (show(1.0, PLAIN), "1.0"),
            (show(-0.0, PLAIN), "-0.0"),
            (show(0.1, PLAIN), "0.1"),
            (show(0.1_f32, PLAIN), "0.1"),
            (show(1234.5, PLAIN), "1234.5"),
            (show(1e15, PLAIN), "1000000000000000.0"),
            (show(1e16, PLAIN), "1e+16"),
            (show(1.25e100, PLAIN), "1.25e+100"),
            (show(0.0001, PLAIN), "0.0001"),
            (show(0.000012, PLAIN), "1.2e-05"),
            (show(5e-324, PLAIN), "5e-324"),
            (show(f64::NAN, fixed(2)), "nan"),
            (show(f64::NEG_INFINITY, fixed(2)), "-inf"),
            (show(2.5, fixed(0)), "2"),
            (show(1.005, fixed(2)), "1.00"),
            (show(-1234.5678, science(2)), "-1.23e+03"),
            (show(0.0, science(1)), "0.0e+00"),
            (
                show(1.5, style((' ', 0), (0, false), 0, None, 'f')),
                "1.500000",
            ),
        ] {
            assert_eq!(found, expected);
        }
        // The longest there is.
        assert_eq!(show(f64::MIN, fixed(100)).len(), 1 + 309 + 1 + 100);
        assert_eq!(
            show(1_u8, style(('€', 1), (0, false), 300, None, 'd'))
                .chars()
                .count(),
            300
        );
    }

    #[test]
    fn text_is_cut_at_a_character() {
        for (text, style, room, expected) in [
            ("abc", Style(0), 3, Ok("abc")),
            ("abc", Style(0), 2, Err("ab")),
            ("a€b", Style(0), 3, Err("a")),
            (
                "a€b",
                style((' ', 0), (0, false), 0, Some(2), 's'),
                9,
                Ok("a€"),
            ),
            ("é", style(('-', 0), (0, false), 3, None, 's'), 9, Ok("é--")),
            ("é", style(('-', 2), (0, false), 3, None, 's'), 9, Ok("--é")),
            (
                "é",
                style(('-', 3), (0, false), 4, None, 's'),
                4,
                Err("-é-"),
            ),
            ("", Style(0), 0, Ok("")),
        ] {
            let mut room = vec![0; room];
            let mut out = Text::new(&mut room);
            let result = format_text(&mut out, text, style);
            let len = out.len();
            let found = from_utf8(&room[..len]).expect("it is text");
            assert_eq!(result.map(|()| found).map_err(|_| found), expected);
        }
    }
}
