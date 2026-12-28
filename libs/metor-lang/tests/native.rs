//! What only machine code does. Every other test also runs it, beside WASM.

#![cfg(feature = "native")]

mod common;

use std::process::Command;

use common::sample;
use metor_lang::native::RAN;
use metor_lang::native::{Context, DIVIDED_BY_ZERO, OUT_OF_RANGE, STACK_OVERFLOW};
use metor_lang::{Compiler, Jit, Machine, NativeError, Object};

fn compiler(source: &str) -> Compiler {
    let mut compiler = Compiler::default();
    compiler.set_file("test", common::exported(source));
    compiler
}

fn jit(source: &str) -> Jit {
    let jit = compiler(source).jit("test", true, &|_| None);
    jit.expect("LLVM compiles it")
}

type Unary = unsafe extern "C" fn(*mut Context, *mut i32, i32) -> i32;

/// Calls an `i32` function of one, returning its result or its status.
fn call(jit: &Jit, name: &str, x: i32) -> Result<i32, i32> {
    let address = jit.address(&format!("{name}.call")).expect("an export");
    // SAFETY: this is the function's type.
    let function: Unary = unsafe { std::mem::transmute(address) };
    let context = Context::new(&jit.manifest, std::ptr::null_mut());
    let (mut context, mut out) = (context.expect("nox has them"), 0);
    // SAFETY: both addresses are good for the call.
    match unsafe { function(context.enter(), &raw mut out, x) } {
        RAN => Ok(out),
        status => Err(status),
    }
}

#[test]
fn a_trap_says_why_and_stops_only_the_call() {
    let jit = jit("
def divide(x: i32) -> i32:
    return 10 // x
def outer(x: i32) -> i32:
    return divide(x) + 1
def index(x: i32) -> i32:
    xs: FixedList[i32, Literal[4]] = FixedList()
    xs.append(1)
    xs.append(2)
    return xs[usize(x)]
def deep(x: i32) -> i32:
    xs: FixedList[i32, Literal[64]] = FixedList()
    xs.append(x)
    return 0 if x == 0 else deep(x - 1) + xs[0]
def huge(x: i32) -> i32:
    xs: FixedList[i32, Literal[65536]] = FixedList()
    ys = copy(xs)
    ys.append(x)
    return ys[0]
");
    assert_eq!(call(&jit, "outer", 3), Ok(4));
    assert_eq!(call(&jit, "outer", 0), Err(DIVIDED_BY_ZERO));
    assert_eq!(call(&jit, "index", 1), Ok(2));
    assert_eq!(call(&jit, "index", 2), Err(OUT_OF_RANGE));
    assert_eq!(call(&jit, "deep", 100), Ok(5050));
    assert_eq!(call(&jit, "deep", 1_000_000), Err(STACK_OVERFLOW));
    assert_eq!(call(&jit, "huge", 1), Err(STACK_OVERFLOW));
    assert_eq!(call(&jit, "outer", 3), Ok(4));
}

fn object(compiler: &Compiler, triple: &str) -> Result<Object, NativeError> {
    let machine = Machine {
        triple: triple.into(),
        optimize: true,
    };
    compiler.compile_project_native(&machine)
}

fn mode() -> Compiler {
    let mut compiler = common::compiler();
    for name in ["contracts", "mode"] {
        compiler.set_file(name, sample(name));
    }
    compiler
}

/// The object file links into a library that a host can load.
#[test]
fn an_object_becomes_a_library() {
    let object = object(&mode(), &Machine::host(true).triple).expect("LLVM compiles it");
    assert!(object.externs.is_empty());
    let dir = std::env::temp_dir().join(format!("metor-lang-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("creates");
    let (from, to) = (dir.join("mode.o"), dir.join("mode.so"));
    std::fs::write(&from, &object.bytes).expect("writes");
    let mut cc = Command::new("cc");
    // `defs` refuses anything the object needs but does not have.
    cc.arg("-shared")
        .arg("-Wl,-z,defs")
        .arg(&from)
        .arg("-o")
        .arg(&to);
    assert!(cc.status().expect("cc runs").success());

    type Params = unsafe extern "C" fn(*mut Context, *mut u8) -> i32;
    let system = &object.manifest.functions[0];
    let mut params = vec![0xFF_u8; system.defaults_size as usize];
    // SAFETY: loading it runs nothing, and this is the function's type.
    unsafe {
        let library = libloading::Library::new(&to).expect("loads");
        let function = library
            .get::<Params>(b"mode.defaults.call")
            .expect("an export");
        let context = Context::new(&object.manifest, std::ptr::null_mut());
        let mut context = context.expect("nox has them");
        assert_eq!(function(context.enter(), params.as_mut_ptr()), RAN);
        assert!(library.get::<Params>(b"mode.invoke").is_ok());
        assert!(library.get::<Params>(b"mode").is_err());
    }
    assert!(params.iter().any(|byte| *byte != 0xFF));
    std::fs::remove_dir_all(&dir).expect("removes");
}

#[test]
fn it_compiles_for_other_machines() {
    let object = object(&mode(), "aarch64-unknown-linux-gnu").expect("LLVM compiles it");
    assert_eq!(&object.bytes[..4], b"\x7fELF");
    // `e_machine`, which is 183 for AArch64.
    assert_eq!(object.bytes[18..20], [183, 0]);
    let error = self::object(&mode(), "pdp11-dec-unix");
    assert!(matches!(error, Err(NativeError::Llvm(_))), "{error:?}");
    let error = self::object(&compiler("def f() -> i32:\n    return x\n"), "x86_64");
    assert!(matches!(error, Err(NativeError::Source(_))));
}

/// Two builds of the same source are the same bytes.
#[test]
fn it_is_reproducible() {
    let triple = Machine::host(true).triple;
    let bytes = || object(&mode(), &triple).expect("LLVM compiles it").bytes;
    assert_eq!(bytes(), bytes());
}

/// nox is in the host, and anything else has to be given.
#[test]
fn libraries_are_found() {
    let source = "
def f(x: i32) -> i32:
    m: Mat3 = eye() * f64(x)
    r = inverse(m)
    if r is None:
        return -1
    t = cholesky(m)
    if t is None:
        return -2
    return i32(1.0 / r[1, 1] + (transpose(t) @ t)[2, 2])
";
    let jit = compiler(source)
        .jit("test", true, &|_| None)
        .expect("LLVM compiles it");
    assert_eq!(call(&jit, "f", 4), Ok(8));
    assert_eq!(call(&jit, "f", 0), Ok(-1));
    let mut missing = compiler(
        "@extern(\"mine.third\")\ndef f(x: f64) -> f64: ...\ndef g() -> f64:\n    return f(1.0)\n",
    );
    let library = include_bytes!("library.wasm");
    missing.set_library("mine", library).expect("a library");
    let missing = missing.jit("test", true, &|_| None);
    let NativeError::Llvm(error) = missing.expect_err("nothing provides them") else {
        panic!("the source is fine");
    };
    assert!(error.starts_with("nothing provides `"), "{error}");
}

#[test]
fn stack_overflow_not_bypassed_by_inlining() {
    // 16 nested functions, each keeping a live 32 KiB local FixedList across
    // its call (512 KiB total > 256 KiB budget).
    let mut source = String::from(
        "def f0(s: Slice[u8], x: i32) -> i32:\n    buf: FixedList[u8, Literal[32768]] = FixedList()\n    buf.append(u8(x))\n    return i32(buf[0]) + i32(s[0])\n",
    );
    for i in 1..15 {
        source.push_str(&format!(
            "def f{i}(s: Slice[u8], x: i32) -> i32:\n    buf: FixedList[u8, Literal[32768]] = FixedList()\n    buf.append(u8(x))\n    return f{}(buf[:], x) + i32(s[0])\n",
            i - 1
        ));
    }
    source.push_str(
        "def f15(x: i32) -> i32:\n    buf: FixedList[u8, Literal[32768]] = FixedList()\n    buf.append(u8(x))\n    return f14(buf[:], x)\n",
    );
    let jit = compiler(&source)
        .jit("test", true, &|_| None)
        .expect("LLVM compiles it");
    assert_eq!(call(&jit, "f15", 1), Err(STACK_OVERFLOW));
}

#[test]
fn extern_name_does_not_clash_with_dialect_function() {
    extern "C" fn host_third(x: f64) -> f64 {
        x * 3.0
    }
    let source = "
@extern(\"mine.third\")
def ext_third(x: f64) -> f64: ...

def third(x: i32) -> i32:
    return i32(ext_third(f64(x)))
";
    let mut c = compiler(source);
    let library = include_bytes!("library.wasm");
    c.set_library("mine", library).expect("a library");
    let jit = c
        .jit("test", true, &|name| {
            (name == "third").then_some(host_third as *const () as usize)
        })
        .expect("LLVM compiles it");
    assert_eq!(call(&jit, "third", 7), Ok(21));
}

#[cfg(feature = "verify")]
#[test]
fn non_ascii_function_name_compiles_and_proves() {
    let source = "def größe(x: i32) -> i32:\n    return x + 1\n";
    let machine = Machine::host(true);
    let (_object, proof) = compiler(source)
        .compile_proven("test", &machine)
        .expect("non-ASCII name proves and compiles");
    assert_eq!(proof.unproven, []);
}
