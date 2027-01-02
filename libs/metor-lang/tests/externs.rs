//! Calling compiled code through `@extern`.

mod common;

use common::Host;
use metor_lang::Compiler;
use wasm_encoder::{Module, RawSection};
use wasmi::Val;
use wasmparser::{Parser, Payload};

/// `tests/library`, as rustc builds it.
const LIBRARY: &[u8] = include_bytes!("library.wasm");

fn with_library(source: &str) -> Compiler {
    let mut compiler = Compiler::default();
    compiler.set_library("mine", LIBRARY).expect("a library");
    compiler.set_file("test", common::exported(source));
    compiler
}

fn load(source: &str) -> Host {
    let compiler = with_library(source);
    let module = compiler.compile("test").expect("no errors");
    #[cfg_attr(not(feature = "native"), expect(unused_mut))]
    let mut host = Host::new(module.wasm, module.manifest.clone());
    #[cfg(feature = "native")]
    host.add_natives(&compiler, "test", &native::find);
    host
}

/// What `tests/library` does, as a host links it. A panic here would end the
/// process, so calls that panic run only in WASM.
#[cfg(feature = "native")]
mod native {
    use std::cell::Cell;
    use std::slice::from_raw_parts;

    extern "C" fn ninth(x: f64) -> f64 {
        x / 9.0
    }

    unsafe extern "C" fn first(out: *mut f64, xs: *const f64, len: usize) -> bool {
        assert_eq!(len, 3);
        // SAFETY: the compiler passes a place for the result, and `len` values.
        unsafe {
            out.write_unaligned(xs.read_unaligned());
            xs.read_unaligned() > 0.0
        }
    }

    extern "C" fn count(_: *const u8, len: usize, more: i64) -> i64 {
        len as i64 + more
    }

    thread_local!(static TICKS: Cell<i32> = const { Cell::new(0) });

    /// 1, then 2, for each of the versions that call it twice.
    extern "C" fn tick() -> i32 {
        TICKS.set(TICKS.get() % 2 + 1);
        TICKS.get()
    }

    extern "C" fn area(shape: usize, x: f64) -> f64 {
        [1.0, 3.0][shape] * x * x
    }

    extern "C" fn scale(up: bool, x: f64) -> f64 {
        if up { x * 2.0 } else { x / 2.0 }
    }

    unsafe extern "C" fn median(xs: *const f64, len: usize) -> f64 {
        // SAFETY: the compiler passes `len` values, in a list that is aligned.
        let mut all = unsafe { from_raw_parts(xs, len) }.to_vec();
        all.sort_unstable_by(f64::total_cmp);
        all[len / 2]
    }

    unsafe extern "C" fn sum(xs: *const f64, len: usize) -> f64 {
        // SAFETY: as above.
        unsafe { from_raw_parts(xs, len) }.iter().sum()
    }

    pub fn find(name: &str) -> Option<usize> {
        Some(match name {
            "ninth" => ninth as *const () as usize,
            "first_f64" => first as *const () as usize,
            "count" => count as *const () as usize,
            "tick" => tick as *const () as usize,
            "area" => area as *const () as usize,
            "scale" => scale as *const () as usize,
            "median" => median as *const () as usize,
            "sum" => sum as *const () as usize,
            _ => return None,
        })
    }
}

const SOURCE: &str = "
@extern(\"mine.ninth\")
def ninth(x: f64) -> f64: ...

@extern(\"mine.first\")
def first[T: (f64,), N: int](xs: Array[T, N]) -> T | None: ...

@extern(\"mine.count\")
def count(xs: Slice[u8], more: i64) -> i64: ...

@extern(\"mine.tick\")
def tick() -> i32: ...

@extern(\"mine.area\")
def area(shape: usize, x: f64) -> f64: ...

@extern(\"mine.scale\")
def scale(up: bool, x: f64) -> f64: ...

@extern(\"mine.median\")
def median(xs: Slice[f64]) -> f64: ...

@extern(\"mine.sum\")
def sum(xs: Slice[f64]) -> f64: ...

def ninth_of(x: f64) -> f64:
    return ninth(x)

def positive(x: f64) -> f64:
    found = first(vec3(x, 0.0, 0.0))
    return -1.0 if found is None else found

def counted() -> i64:
    xs: FixedList[u8, Literal[8]] = FixedList()
    xs.append(1)
    xs.append(2)
    return count(xs, 40)

def ticks() -> i32:
    log.info(\"ticking\")
    m: Mat3 = eye()
    singular = inverse(m - m) is None
    return tick() * 10 + tick() + (100 if singular else 0)

def area_of(shape: usize, x: f64) -> f64:
    m: Mat3 = eye()
    return area(shape, x) + (m @ m)[0, 0]

def scaled(up: bool, x: f64) -> f64:
    return scale(up, x)

def middle(n: i32) -> f64:
    xs: FixedList[f64, Literal[64]] = FixedList()
    for i in range(usize(n)):
        xs.append(f64((i32(i) * 7) % n))
    return median(xs) * 1000.0 + sum(xs)
";

#[test]
fn a_library_is_called() {
    let mut host = load(SOURCE);
    assert_eq!(host.f64("ninth_of", &[18.0]), 2.0);
}

#[test]
fn a_library_gets_our_types() {
    let mut host = load(SOURCE);
    assert_eq!(host.f64("positive", &[2.5]), 2.5);
    assert_eq!(host.f64("positive", &[0.0]), -1.0);
    let counted = host.call("counted", &[]).expect("no trap");
    assert_eq!(counted.and_then(|v| v.i64()), Some(42));
}

/// The library's own memory is kept apart from the log, nox's constants, and
/// what the host allocates.
#[test]
fn a_library_keeps_its_memory() {
    let mut host = load(SOURCE);
    let mine = host.put(&[0xff; 64]);
    let ticks = host.call("ticks", &[]).expect("no trap");
    assert_eq!(ticks.and_then(|v| v.i32()), Some(112));
    assert_eq!(host.read(mine, 64), [0xff; 64]);
}

/// Pointers to functions work in constants and in code, beside nox's own.
#[test]
fn a_library_calls_through_pointers() {
    let mut host = load(SOURCE);
    let mut area = |shape: i32, x: f64| {
        let result = host.call("area_of", &[Val::I32(shape), Val::F64(x.into())]);
        result.map(|v| v.and_then(|v| v.f64()).map(f64::from))
    };
    assert_eq!(area(0, 3.0), Ok(Some(10.0)));
    assert_eq!(area(1, 3.0), Ok(Some(28.0)));
    assert_eq!(area(0, 1.0), Ok(Some(2.0)));
    let mut scaled = |up: i32| {
        let result = host.call("scaled", &[Val::I32(up), Val::F64(3.0.into())]);
        let result = result.expect("no trap").and_then(|v| v.f64());
        result.map(f64::from)
    };
    assert_eq!(scaled(1), Some(6.0));
    assert_eq!(scaled(0), Some(1.5));
    host.only_wasm();
    let past = host.call("area_of", &[Val::I32(2), Val::F64(3.0.into())]);
    assert!(past.is_err(), "it panics");
}

/// A panic traps, though `std` would format a message on the heap first.
#[test]
fn a_library_can_panic_and_use_simd() {
    let mut host = load(SOURCE);
    let mut middle = |n: i32| {
        let result = host.call("middle", &[Val::I32(n)]);
        result.map(|v| v.and_then(|v| v.f64()).map(f64::from))
    };
    assert_eq!(middle(30), Ok(Some(15.0 * 1000.0 + 435.0)));
    assert_eq!(middle(2), Ok(Some(1001.0)));
    host.only_wasm();
    assert!(host.call("middle", &[Val::I32(34)]).is_err());
}

/// Only what is called is linked, with the data it needs.
#[test]
fn the_rest_of_a_library_is_left_out() {
    let size = |source: &str| {
        let compiler = with_library(source);
        compiler.compile("test").expect("no errors").wasm.len()
    };
    let head = "@extern(\"mine.count\")\ndef f(xs: Slice[u8], more: i64) -> i64: ...\n";
    let count = size(&format!(
        "{head}def g(xs: Slice[u8]) -> i64:\n    return f(xs, 1)\n"
    ));
    assert!(count < 800, "{count}");
    let head = "@extern(\"mine.area\")\ndef f(shape: usize, x: f64) -> f64: ...\n";
    let area = size(&format!("{head}def g() -> f64:\n    return f(0, 1.0)\n"));
    assert!(area < 4000, "{area}");
}

/// Replaces each section of `LIBRARY` with what `change` gives.
fn changed(mut change: impl FnMut(&Payload<'_>, &[u8]) -> Option<Vec<u8>>) -> Vec<u8> {
    let mut module = Module::new();
    for payload in Parser::new(0).parse_all(LIBRARY) {
        let payload = payload.expect("a module");
        if let Some((id, range)) = payload.as_section()
            && let Some(data) = change(&payload, &LIBRARY[range])
        {
            module.section(&RawSection { id, data: &data });
        }
    }
    module.finish()
}

#[test]
fn a_library_that_cannot_be_linked_is_refused() {
    let error = |library: &[u8]| {
        let added = Compiler::default().set_library("x", library);
        added.expect_err("a bad library").to_string()
    };
    let stripped = changed(|payload, data| {
        let custom = matches!(payload, Payload::CustomSection(_));
        (!custom).then(|| data.to_vec())
    });
    assert!(error(&stripped).contains("link it with `--emit-relocs`"));
    // A tool that moves code, but does not know about relocations.
    let moved = changed(|payload, data| {
        let mut data = data.to_vec();
        if let Payload::CodeSectionStart { .. } = payload {
            // Writes the count, which comes first, in one more byte.
            let last = data.iter().position(|byte| byte & 0x80 == 0);
            let last = last.expect("a count");
            data[last] |= 0x80;
            data.insert(last + 1, 0);
        }
        Some(data)
    });
    assert!(error(&moved).contains("something changed it after"));
    let mut import = Module::new();
    let mut types = wasm_encoder::TypeSection::new();
    types.ty().function([], []);
    let mut imports = wasm_encoder::ImportSection::new();
    imports.import("env", "print", wasm_encoder::EntityType::Function(0));
    import.section(&types).section(&imports);
    assert_eq!(
        error(&import.finish()),
        "it imports something, and has to stand alone"
    );
    error(b"\0asm");
}

/// One function that cannot be linked, and what calls it, spoil no others.
#[test]
fn a_function_that_cannot_be_linked_is_refused() {
    let source = format!("@extern(\"mine.heap\")\ndef heap(n: usize) -> usize: ...\n{SOURCE}");
    let errors = with_library(&source).check();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].line, 2);
    let message = &errors[0].message;
    assert_eq!(message, "this cannot be linked, because it uses the heap");
}

#[test]
fn a_library_can_be_replaced() {
    let mut compiler = with_library(SOURCE);
    compiler.compile("test").expect("no errors");
    // The divisors, 1, 3, and 9.
    let three = 3.0_f64.to_le_bytes();
    let library = changed(|payload, data| {
        let mut data = data.to_vec();
        if let Payload::DataSection(_) = payload {
            let divisors: Vec<u8> = [1.0_f64, 3.0, 9.0].map(f64::to_le_bytes).concat();
            let at = data.windows(24).position(|bytes| bytes == divisors);
            let at = at.expect("the divisors") + three.len();
            data[at..at + 8].copy_from_slice(&27.0_f64.to_le_bytes());
        }
        Some(data)
    });
    compiler.set_library("mine", &library).expect("a library");
    let module = compiler.compile("test").expect("no errors");
    let mut host = Host::new(module.wasm, module.manifest.clone());
    assert_eq!(host.f64("ninth_of", &[1458.0]), 2.0);
}

#[test]
fn bad_externs_are_refused() {
    for (source, wanted) in [
        (
            "@extern(\"mine.absent\")\ndef f() -> None: ...",
            "2: `mine` has no function `absent`",
        ),
        (
            "@extern(\"yours.f\")\ndef f() -> None: ...",
            "2: no library is named `yours`",
        ),
        (
            "@extern(\"mine.third\")\ndef f(x: f32) -> f64: ...",
            "2: the library's function is `(f64) -> f64`, and this needs `(f32) -> f64`",
        ),
        (
            "@extern(\"mine.first\")\ndef f[T: (f32, f64), N: int](x: Array[T, N]) -> T | None: ...",
            "2: `mine` has no function `first_f32`",
        ),
        (
            "@extern(\"mine.third\")\ndef f(x: f64) -> f64:\n    return x",
            "2: an extern function's body is `...`",
        ),
        (
            "@extern(\"third\")\ndef f(x: f64) -> f64: ...",
            "1: name a library and a function, as in `@extern(\"nox.inverse\")`",
        ),
        (
            "@extern(\"mine.first\")\ndef f[T](x: T) -> None: ...",
            "2: an extern function lists its types, as in `T: (f32, f64)`",
        ),
        (
            "@extern(\"mine.count\")\ndef f(x: Slice[u8]) -> Slice[u8]: ...",
            "2: an extern function cannot return a view",
        ),
    ] {
        let errors = with_library(source).check();
        let errors: Vec<_> = errors
            .iter()
            .map(|e| format!("{}: {}", e.line, e.message))
            .collect();
        assert!(errors.contains(&wanted.into()), "{source}: {errors:?}");
    }
}
