//! Machine code as Rust sees it: real C signatures, in both directions.
//!
//! What programs do is compared with WASM by every test that has a `Program`.

use metor_lang_next::native::{Context, Trap};
use metor_lang_next::{Compiler, Jit, NativeError};

const STACK: usize = 64 * 1024;

const SOURCE: &str = r#"
from typing import Literal

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: f64

@extern("test_narrow")
def narrow(a: i8, b: u16, c: bool, d: f32) -> i8: ...

@extern("test_is_low")
def is_low(a: i8) -> bool: ...

@extern("test_half")
def half(p: ref[Point], xs: Slice[i32]) -> Point | None: ...

@export
def passes(a: i8, b: u16, c: bool, d: f32) -> i8:
    return narrow(a - 1, b + 1, not c, d * 2.0)

@export
def low(a: i8) -> bool:
    return is_low(a)

@export
def halves(p: ref[Point], xs: Slice[i32]) -> Point | None:
    return half(p, xs[1:])

@export
def grow(p: mut[Point], by: ref[f64] | None) -> None:
    p.x += 1
    if by is not None:
        p.y += by

@export
def element(i: u32) -> i32:
    xs = [1, 2, 3]
    return xs[i]

@export
def quotient(a: i64, b: i64) -> i64:
    return a // b

@export
def depth(n: u32) -> u32:
    room: Array[u32, Literal[64]] = [n] * 64
    return 0 if n == 0 else depth(n - 1) + room[n % 64] - n + 1
"#;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    x: i32,
    y: f64,
}

#[repr(C)]
#[derive(Debug, PartialEq)]
struct MaybePoint {
    value: Point,
    is_there: bool,
}

#[repr(C)]
struct Ints {
    address: u64,
    len: u32,
}

impl Ints {
    fn new(of: &[i32]) -> Self {
        Ints {
            address: of.as_ptr().expose_provenance() as u64,
            len: of.len() as u32,
        }
    }
}

extern "C" fn narrow(a: i8, b: u16, c: bool, d: f32) -> i8 {
    assert_eq!((a, b, c, d), (-128, 0, true, 3.0));
    a + 1
}

extern "C" fn is_low(a: i8) -> bool {
    a < 0
}

unsafe extern "C" fn half(out: *mut MaybePoint, p: &Point, xs: &Ints) {
    let from = std::ptr::with_exposed_provenance::<i32>(xs.address as usize);
    // SAFETY: the program passes a view of what is there.
    let xs = unsafe { std::slice::from_raw_parts(from, xs.len as usize) };
    let value = Point {
        x: xs.iter().sum(),
        y: p.y / 2.0,
    };
    let is_there = p.x > 0;
    // SAFETY: there is room for the result.
    unsafe { out.write(MaybePoint { value, is_there }) };
}

fn provide(name: &str) -> Option<usize> {
    let function = match name {
        "test_narrow" => narrow as *const (),
        "test_is_low" => is_low as *const (),
        "test_half" => half as *const (),
        _ => return None,
    };
    Some(function.expose_provenance())
}

/// The program as it is, and optimized.
fn both() -> [Jit; 2] {
    let mut compiler = Compiler::default();
    compiler.set_file("test", SOURCE);
    [false, true].map(|optimize| compiler.jit(optimize, &provide).expect("LLVM compiles it"))
}

/// Gives the export `name` its type, and calls it with a context.
macro_rules! call {
    ($jit:ident.$name:ident($($arg:expr => $ty:ty),*)) => {{
        type Function = unsafe extern "C" fn(&Context, $($ty),*) -> i32;
        let address = $jit.address(stringify!($name)).expect("it is exported");
        let address = std::ptr::with_exposed_provenance::<()>(address);
        // SAFETY: the types are those in the source.
        let status = unsafe {
            let function = std::mem::transmute::<*const (), Function>(address);
            function(&Context::new(STACK), $($arg),*)
        };
        Trap::check(status)
    }};
}

#[test]
fn scalars_cross_as_in_c() {
    for jit in both() {
        let mut narrow = 0_i8;
        let called = call!(jit.passes(&mut narrow => &mut i8, -127 => i8, u16::MAX => u16, false => bool, 1.5 => f32));
        assert_eq!((called, narrow), (Ok(()), -127));
        for a in [-128, -1, 0, 127] {
            let mut low = false;
            assert_eq!(call!(jit.low(&mut low => &mut bool, a => i8)), Ok(()));
            assert_eq!(low, a < 0);
        }
    }
}

#[test]
fn values_cross_as_in_c() {
    for jit in both() {
        let (mut p, xs) = (Point { x: 3, y: 5.0 }, [10, 20, 30]);
        let mut out = MaybePoint {
            value: Point { x: 0, y: 0.0 },
            is_there: false,
        };
        let called =
            call!(jit.halves(&mut out => &mut MaybePoint, &p => &Point, &Ints::new(&xs) => &Ints));
        assert_eq!(called, Ok(()));
        let value = Point { x: 50, y: 2.5 };
        let is_there = true;
        assert_eq!(out, MaybePoint { value, is_there });

        let by = 1.5;
        let called = call!(jit.grow(&mut p => &mut Point, Some(&by) => Option<&f64>));
        assert_eq!((called, p), (Ok(()), Point { x: 4, y: 6.5 }));
        let called = call!(jit.grow(&mut p => &mut Point, None => Option<&f64>));
        assert_eq!((called, p), (Ok(()), Point { x: 5, y: 6.5 }));
    }
}

#[test]
fn a_trap_says_why() {
    for jit in both() {
        let mut element = 0;
        for i in 0..3 {
            let called = call!(jit.element(&mut element => &mut i32, i => u32));
            assert_eq!((called, element), (Ok(()), i as i32 + 1));
        }
        let called = call!(jit.element(&mut element => &mut i32, 3 => u32));
        assert_eq!(called, Err(Trap::OutOfRange));

        let mut quotient = 0;
        for (a, b, want) in [(7, -2, -4), (i64::MIN, -1, i64::MIN)] {
            let called = call!(jit.quotient(&mut quotient => &mut i64, a => i64, b => i64));
            assert_eq!((called, quotient), (Ok(()), want));
        }
        let called = call!(jit.quotient(&mut quotient => &mut i64, 1 => i64, 0 => i64));
        assert_eq!(called, Err(Trap::DividedByZero));

        let mut depth = 0;
        let called = call!(jit.depth(&mut depth => &mut u32, 20 => u32));
        assert_eq!((called, depth), (Ok(()), 20));
        // Each call has an array of 256 bytes.
        let called = call!(jit.depth(&mut depth => &mut u32, 1_000_000 => u32));
        assert_eq!(called, Err(Trap::StackOverflow));
    }
}

#[test]
fn what_is_missing_is_named() {
    let mut compiler = Compiler::default();
    compiler.set_file("test", SOURCE);
    let error = compiler.jit(true, &|_| None).expect_err("it has externs");
    assert!(matches!(error, NativeError::Missing(name) if name.starts_with("test_")));

    compiler.set_file("test", "@export\ndef f() -> i32:\n    return x\n");
    let error = compiler.jit(true, &|_| None).expect_err("there is no `x`");
    assert!(matches!(error, NativeError::Source(errors) if errors.len() == 1));
}
