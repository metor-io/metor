//! Provides the functions to a WASM module.
//!
//! An address that is outside the module's memory is a trap. That memory can start
//! anywhere, so a matrix in it could be unaligned, and is copied then.

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;
use std::str::FromStr;

use inplace_it::{UninitializedSliceMemoryGuard, inplace_or_alloc_array};
use wasmi::errors::LinkerError;
use wasmi::{AsContextMut, Caller, Error, Func, Linker, Memory, TrapCode, WasmTy};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::text::{Style, Text, format_text};
use crate::{format_funcs, math_funcs, parse_funcs, product_funcs, square_funcs};

/// Adds all of the functions to a linker, for a module that has this memory.
///
/// # Errors
///
/// If the linker has one of their names already.
pub fn add_to_linker<T: 'static>(
    linker: &mut Linker<T>,
    mut store: impl AsContextMut<Data = T>,
    memory: Memory,
) -> Result<(), LinkerError> {
    let mut all = math_funcs(&mut store);
    all.extend(product_funcs(&mut store, memory));
    all.extend(square_funcs(&mut store, memory));
    all.extend(format_funcs(&mut store, memory));
    all.extend(parse_funcs(&mut store, memory));
    all.push(("metor_format_text", text(&mut store, memory)));
    for (name, func) in all {
        linker.define("env", name, func)?;
    }
    Ok(())
}

/// How much a line that a program logs matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    /// Reads a member of the `Level` in `log.py`.
    fn new(number: u32) -> Result<Self, Error> {
        Ok(match number {
            10 => Level::Debug,
            20 => Level::Info,
            30 => Level::Warn,
            40 => Level::Error,
            _ => return Err(Error::new(format!("no log level is {number}"))),
        })
    }
}

/// A line that a program logs, and where in its source that is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line<'a> {
    pub level: Level,
    pub text: &'a str,
    /// The name of the module.
    pub file: &'a str,
    pub line: u32,
}

/// Adds what `import log` needs to a linker: `enabled` says whether the host wants lines
/// of a level, and `write` gets each line at once.
///
/// # Errors
///
/// If the linker has one of their names already.
pub fn add_log_to_linker<T: 'static>(
    linker: &mut Linker<T>,
    mut store: impl AsContextMut<Data = T>,
    memory: Memory,
    enabled: impl Fn(&T, Level) -> bool + Send + Sync + 'static,
    write: impl Fn(&mut T, Line<'_>) + Send + Sync + 'static,
) -> Result<(), LinkerError> {
    let write = move |mut caller: Caller<'_, T>, level, text, file, line| {
        let (bytes, data) = memory.data_and_store_mut(&mut caller);
        let line = Line {
            level: Level::new(level)?,
            text: view(bytes, text)?,
            file: view(bytes, file)?,
            line,
        };
        write(data, line);
        Ok::<_, Error>(())
    };
    let enabled = move |caller: Caller<'_, T>, level| {
        let is_enabled = enabled(caller.data(), Level::new(level)?);
        Ok::<_, Error>(u32::from(is_enabled))
    };
    let write = Func::wrap(&mut store, write);
    let enabled = Func::wrap(&mut store, enabled);
    linker.define("env", "metor_log", write)?;
    linker.define("env", "metor_log_enabled", enabled)?;
    Ok(())
}

/// The text that a `Slice` at `at` views.
fn view(bytes: &[u8], at: u32) -> Result<&str, Error> {
    let text = &bytes[viewed(bytes, at)?];
    Ok(str::from_utf8(text).unwrap_or_default())
}

/// Where the bytes are that a `Slice` at `at` views.
fn viewed(bytes: &[u8], at: u32) -> Result<Range<usize>, Error> {
    let view = part::<[u32; 3]>(bytes, at, [1, 1], 0)?;
    // The upper half of the address is 0.
    let [address, _, size] = read(&bytes[view]);
    match size {
        0 => Ok(0..0),
        _ => part::<u8>(bytes, address, [size, 1], 0),
    }
}

/// A number whose bytes are the same here as in a module.
pub(crate) trait Number: FromBytes + IntoBytes + Immutable + Copy + 'static {}

impl<N: FromBytes + IntoBytes + Immutable + Copy + 'static> Number for N {}

type Matmul<N> = fn(&mut [N], &[N], &[N], [usize; 3]);

/// Wraps [`matmul`](crate::matrix::matmul).
pub(crate) fn product<T: 'static, N: Number>(
    store: &mut impl AsContextMut<Data = T>,
    memory: Memory,
    matmul: Matmul<N>,
) -> Func {
    let run = move |mut caller: Caller<'_, T>,
                    out: u32,
                    left: u32,
                    right: u32,
                    rows: u32,
                    inner: u32,
                    cols: u32| {
        let bytes = memory.data_mut(&mut caller);
        let out = part::<N>(bytes, out, [rows, cols], 0)?;
        let left = part::<N>(bytes, left, [rows, inner], 0)?;
        let right = part::<N>(bytes, right, [inner, cols], 0)?;
        let len = out.len() / size_of::<N>();
        let shape = [rows, inner, cols].map(|size| size as usize);
        inplace_or_alloc_array(len, |result: UninitializedSliceMemoryGuard<'_, N>| {
            let mut result = result.slice(..len).init(|_| N::new_zeroed());
            matmul(
                &mut result,
                &numbers(&bytes[left]),
                &numbers(&bytes[right]),
                shape,
            );
            bytes[out].copy_from_slice(result.as_bytes());
        });
        Ok::<_, Error>(())
    };
    Func::wrap(store, run)
}

/// Wraps what finds a square matrix for another, if there is one.
pub(crate) fn square<T: 'static, N: Number>(
    store: &mut impl AsContextMut<Data = T>,
    memory: Memory,
    find: fn(&mut [N], &[N], usize) -> bool,
) -> Func {
    let run = move |mut caller: Caller<'_, T>, out: u32, from: u32, n: u32| {
        let bytes = memory.data_mut(&mut caller);
        let from = part::<N>(bytes, from, [n, n], 0)?;
        // Before the matrix is a `bool`, which takes as much room as a number.
        let out = part::<N>(bytes, out, [n, n], 1)?;
        let len = from.len() / size_of::<N>();
        inplace_or_alloc_array(len, |result: UninitializedSliceMemoryGuard<'_, N>| {
            let mut result = result.slice(..len).init(|_| N::new_zeroed());
            let is_there = find(&mut result, &numbers(&bytes[from]), n as usize);
            let (first, out) = bytes[out].split_at_mut(size_of::<N>());
            out.copy_from_slice(result.as_bytes());
            first[0] = is_there.into();
        });
        Ok::<_, Error>(())
    };
    Func::wrap(store, run)
}

/// Wraps what adds a number to text. A module has a small integer as an `i32`.
pub(crate) fn format<T: 'static, N: WasmTy + 'static>(
    store: &mut impl AsContextMut<Data = T>,
    memory: Memory,
    format: fn(N, &mut Text<'_>, Style) -> fmt::Result,
) -> Func {
    let run = move |mut caller: Caller<'_, T>, out: u32, len: u32, value: N, style: u64, room| {
        let bytes = memory.data_mut(&mut caller);
        add(bytes, [out, len, room], 0..0, |out, _| {
            format(value, out, Style(style))
        })
    };
    Func::wrap(store, run)
}

/// Wraps what reads a number, if text is one.
pub(crate) fn parse<T: 'static, N: Number + FromStr>(
    store: &mut impl AsContextMut<Data = T>,
    memory: Memory,
) -> Func {
    let run = move |mut caller: Caller<'_, T>, out: u32, text: u32| {
        let bytes = memory.data_mut(&mut caller);
        let found = view(bytes, text)?.parse::<N>().ok();
        // Before the number is a `bool`, which takes as much room.
        let out = part::<N>(bytes, out, [1, 1], 1)?;
        let (first, number) = bytes[out].split_at_mut(size_of::<N>());
        number.copy_from_slice(found.unwrap_or_else(N::new_zeroed).as_bytes());
        first[0] = found.is_some().into();
        Ok::<_, Error>(())
    };
    Func::wrap(store, run)
}

/// Wraps what adds text to text.
fn text<T: 'static>(store: &mut impl AsContextMut<Data = T>, memory: Memory) -> Func {
    let run = move |mut caller: Caller<'_, T>, out: u32, len: u32, text: u32, style: u64, room| {
        let bytes = memory.data_mut(&mut caller);
        let text = viewed(bytes, text)?;
        add(bytes, [out, len, room], text, |out, text| {
            format_text(out, text, Style(style))
        })
    };
    Func::wrap(store, run)
}

/// Adds to the text at `out`, whose length is at `len`. That cannot overlap with `text`.
fn add(
    bytes: &mut [u8],
    [out, len, room]: [u32; 3],
    text: Range<usize>,
    format: impl FnOnce(&mut Text<'_>, &str) -> fmt::Result,
) -> Result<u32, Error> {
    let out = part::<u8>(bytes, out, [room, 1], 0)?;
    let len = part::<u32>(bytes, len, [1, 1], 0)?;
    let before: u32 = read(&bytes[len.clone()]);
    let both = bytes.get_disjoint_mut([out, text]).ok();
    let rest = both.and_then(|[out, text]| Some((out.get_mut(before as usize..)?, text)));
    let (rest, text) = rest.ok_or(TrapCode::MemoryOutOfBounds)?;
    let mut rest = Text::new(rest);
    let fits = format(&mut rest, str::from_utf8(text).unwrap_or_default()).is_ok();
    let after = before + rest.len() as u32;
    bytes[len].copy_from_slice(after.as_bytes());
    Ok(fits.into())
}

/// The number that these bytes are, wherever they are.
fn read<N: Number>(bytes: &[u8]) -> N {
    N::read_from_bytes(bytes).expect("it has this size")
}

/// Where the bytes of a matrix at `at` are, and of `more` numbers.
fn part<N>(bytes: &[u8], at: u32, shape: [u32; 2], more: usize) -> Result<Range<usize>, Error> {
    let [rows, cols] = shape.map(|size| size as usize);
    let len = rows.checked_mul(cols).and_then(|len| len.checked_add(more));
    let len = len.and_then(|len| len.checked_mul(size_of::<N>()));
    let start = at as usize;
    let end = len.and_then(|len| start.checked_add(len));
    let end = end.filter(|end| *end <= bytes.len());
    end.map(|end| start..end)
        .ok_or_else(|| TrapCode::MemoryOutOfBounds.into())
}

/// The numbers that these bytes are.
fn numbers<N: Number>(bytes: &[u8]) -> Cow<'_, [N]> {
    <[N]>::ref_from_bytes(bytes).map_or_else(
        |_| {
            let mut copy = vec![N::new_zeroed(); bytes.len() / size_of::<N>()];
            copy.as_mut_bytes().copy_from_slice(bytes);
            Cow::Owned(copy)
        },
        Cow::Borrowed,
    )
}

#[cfg(test)]
mod tests {
    use wasmi::{Engine, MemoryType, Store, Val};

    use super::*;

    /// Calls `name` with these addresses and sizes, in a memory of 64 KiB.
    fn call(name: &str, args: &[u32]) -> Result<(), Option<TrapCode>> {
        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let memory = Memory::new(&mut store, MemoryType::new(1, None)).expect("there is room");
        let mut linker = Linker::new(&engine);
        add_to_linker(&mut linker, &mut store, memory).expect("the names differ");
        let func = linker.get(&store, "env", name).and_then(|x| x.into_func());
        let args: Vec<_> = args.iter().map(|x| Val::I32(x.cast_signed())).collect();
        let called = func.expect("it is there").call(&mut store, &args, &mut []);
        called.map_err(|error| error.as_trap_code())
    }

    #[test]
    fn an_address_outside_memory_is_a_trap() {
        const END: u32 = 1 << 16;
        let outside = Err(Some(TrapCode::MemoryOutOfBounds));
        let huge = 1 << 31;
        for (name, args, expected) in [
            ("nox_inverse_f64", vec![END - 16, 0, 1], Ok(())),
            ("nox_inverse_f64", vec![END - 15, 0, 1], outside),
            ("nox_inverse_f64", vec![0, END - 8, 1], Ok(())),
            ("nox_inverse_f64", vec![0, END - 7, 1], outside),
            ("nox_inverse_f64", vec![u32::MAX, 0, 1], outside),
            ("nox_inverse_f64", vec![0, 0, huge], outside),
            ("nox_cholesky_f32", vec![0, 0, u32::MAX], outside),
            ("nox_matmul_i32", vec![0, 0, 0, 2, 3, 4], Ok(())),
            ("nox_matmul_i32", vec![END - 32, 0, 0, 2, 3, 4], Ok(())),
            ("nox_matmul_i32", vec![END - 31, 0, 0, 2, 3, 4], outside),
            ("nox_matmul_i32", vec![0, END - 23, 0, 2, 3, 4], outside),
            ("nox_matmul_i32", vec![0, 0, END - 47, 2, 3, 4], outside),
            // Nothing is read, but the result would not fit.
            ("nox_matmul_i32", vec![0, 0, 0, huge, 0, huge], outside),
        ] {
            assert_eq!(call(name, &args), expected, "{name}{args:?}");
        }
    }

    #[test]
    fn text_has_to_be_in_memory() {
        const END: u32 = 1 << 16;
        let outside = Err(Some(TrapCode::MemoryOutOfBounds));
        // Each has a view at 0 and a length at 16.
        for (address, size, out, before, room, expected) in [
            (32, 2, 40, 1, 3, Ok(1)),
            (32, 3, 40, 1, 3, Ok(0)),
            (32, 0, 40, 3, 3, Ok(1)),
            (32, 0, 40, 4, 3, outside),
            (32, 2, END - 3, 1, 3, Ok(1)),
            (32, 2, END - 2, 1, 3, outside),
            (END - 1, 2, 40, 1, 3, outside),
            // It would change the text that it reads.
            (32, 9, 40, 0, 3, outside),
        ] {
            let engine = Engine::default();
            let mut store = Store::new(&engine, ());
            let memory = Memory::new(&mut store, MemoryType::new(1, None)).expect("there is room");
            let bytes = memory.data_mut(&mut store);
            bytes[..12].copy_from_slice([address, 0, size].as_bytes());
            bytes[16..20].copy_from_slice(&u32::to_le_bytes(before));
            let args = [out, 16, 0].map(|x: u32| Val::I32(x.cast_signed()));
            let more = [Val::I64(0), Val::I32(room)];
            let mut result = [Val::I32(0)];
            let func = text(&mut store, memory);
            let called = func.call(&mut store, &[&args[..], &more].concat(), &mut result);
            let found = called.map(|()| result[0].i32().expect("it is a `bool`"));
            assert_eq!(found.map_err(|error| error.as_trap_code()), expected);
        }
    }

    #[test]
    fn numbers_can_be_unaligned() {
        let mut bytes = [0; 40];
        for at in 0..8 {
            bytes[at..at + 16].copy_from_slice([1.5, -2.0].as_bytes());
            assert_eq!(*numbers::<f64>(&bytes[at..at + 16]), [1.5, -2.0]);
        }
    }
}
