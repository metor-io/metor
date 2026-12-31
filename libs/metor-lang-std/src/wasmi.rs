//! Provides the functions to a WASM module.
//!
//! An address that is outside the module's memory is a trap. That memory can start
//! anywhere, so a matrix in it could be unaligned, and is copied then.

use std::borrow::Cow;
use std::ops::Range;

use inplace_it::{UninitializedSliceMemoryGuard, inplace_or_alloc_array};
use wasmi::errors::LinkerError;
use wasmi::{AsContextMut, Caller, Error, Func, Linker, Memory, TrapCode};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::{math_funcs, product_funcs, square_funcs};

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
    for (name, func) in all {
        linker.define("env", name, func)?;
    }
    Ok(())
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
        // After the matrix is a `bool`.
        let out = part::<N>(bytes, out, [n, n], 1)?;
        let len = from.len() / size_of::<N>();
        inplace_or_alloc_array(len, |result: UninitializedSliceMemoryGuard<'_, N>| {
            let mut result = result.slice(..len).init(|_| N::new_zeroed());
            let is_there = find(&mut result, &numbers(&bytes[from]), n as usize);
            let (out, last) = bytes[out].split_at_mut(result.as_bytes().len());
            out.copy_from_slice(result.as_bytes());
            last[0] = is_there.into();
        });
        Ok::<_, Error>(())
    };
    Func::wrap(store, run)
}

/// Where the bytes of a matrix at `at` are, and `more` after it.
fn part<N>(bytes: &[u8], at: u32, shape: [u32; 2], more: usize) -> Result<Range<usize>, Error> {
    let [rows, cols] = shape.map(|size| size as usize);
    let len = rows.checked_mul(cols);
    let len = len.and_then(|len| len.checked_mul(size_of::<N>())?.checked_add(more));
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
            ("nox_inverse_f64", vec![END - 9, 0, 1], Ok(())),
            ("nox_inverse_f64", vec![END - 8, 0, 1], outside),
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
    fn numbers_can_be_unaligned() {
        let mut bytes = [0; 40];
        for at in 0..8 {
            bytes[at..at + 16].copy_from_slice([1.5, -2.0].as_bytes());
            assert_eq!(*numbers::<f64>(&bytes[at..at + 16]), [1.5, -2.0]);
        }
    }
}
