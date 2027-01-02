//! Shared libraries, which this loads and calls.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;

use libloading::{Library, Symbol};
use metor_lang_next::{Compiler, Context, NativeError, Trap};
use metor_lang_std::Slice;

/// How much of the stack a program can use.
const STACK: usize = 256 * 1024;

const SOURCE: &str = r#"
from typing import Literal

type Text = FixedStr[Literal[32]]

@export
def divide(a: i64, b: i64 = 2) -> i64:
    return a // b

@export
def show(x: f64, n: u8) -> Text:
    return f"{x} {n}"

@export
def large() -> f64:
    """Of an inverse that is too large for the stack."""
    m: Array[f64, Literal[40], Literal[40]] = [[0.0] * 40] * 40
    for i in range(40):
        m[i, i] = 4.0
    found = inverse(m)
    return 0.0 if found is None else found[0, 0] + found[39, 39]
"#;

fn compile(source: &str) -> Result<Vec<u8>, NativeError> {
    let mut compiler = Compiler::default();
    compiler.set_file("main", source);
    compiler.shared_library(&[]).map(|library| library.bytes)
}

fn load(bytes: &[u8]) -> Library {
    let file = tempfile::NamedTempFile::new().expect("there is room for a file");
    std::fs::write(file.path(), bytes).expect("there is room for a file");
    // SAFETY: nothing runs when it is loaded.
    unsafe { Library::new(file.path()) }.expect("it has all it needs")
}

/// Calls `NAME_call`, for a result of type `T`.
///
/// # Safety
///
/// The function takes what `args` have the address of, and returns a `T`.
unsafe fn call<T>(library: &Library, name: &str, args: &[*const c_void]) -> Result<T, Trap> {
    type Call = unsafe extern "C" fn(&Context, *mut c_void, *const *const c_void) -> i32;
    let mut out = std::mem::MaybeUninit::<T>::uninit();
    // SAFETY: each `_call` has this type, and sets `out` if it returns 0.
    unsafe {
        let function: Symbol<'_, Call> = library
            .get(format!("{name}_call").as_bytes())
            .expect("it has one");
        Trap::check(function(
            &Context::new(STACK),
            out.as_mut_ptr().cast(),
            args.as_ptr(),
        ))?;
        Ok(out.assume_init())
    }
}

fn divide(library: &Library, a: i64, b: i64) -> Result<i64, Trap> {
    let args = [&a, &b].map(|arg| std::ptr::from_ref(arg).cast());
    // SAFETY: it takes two of these, and returns one.
    unsafe { call(library, "divide", &args) }
}

#[test]
fn a_host_loads_and_calls_a_library() {
    let library = load(&compile(SOURCE).expect("it compiles"));
    assert_eq!(divide(&library, -7, 2), Ok(-4));
    assert_eq!(divide(&library, 1, 0), Err(Trap::DividedByZero));
    // SAFETY: each has the type that is given here.
    unsafe {
        assert_eq!(call::<i64>(&library, "divide_defaults", &[]), Ok(2));
        let (x, n) = (-2.5_f64, 7_u8);
        let args = [std::ptr::from_ref(&x).cast(), std::ptr::from_ref(&n).cast()];
        let text: [u8; 36] = call(&library, "show", &args).expect("it fits");
        assert!(text.windows(6).any(|part| part == b"-2.5 7"), "{text:?}");
        assert_eq!(call::<f64>(&library, "large", &[]), Ok(0.5));
    }
}

#[test]
fn two_libraries_can_have_the_same_names() {
    let other = SOURCE.replace("a // b", "a + b");
    let [one, two] = [SOURCE, &other].map(|source| load(&compile(source).expect("it compiles")));
    assert_eq!(divide(&one, 9, 3), Ok(3));
    assert_eq!(divide(&two, 9, 3), Ok(12));
}

#[test]
fn only_exports_can_be_found() {
    let library = load(&compile(SOURCE).expect("it compiles"));
    // SAFETY: this only looks for them.
    let has = [
        "divide",
        "metor_format_f64",
        "nox_inverse_f64",
        "rust_eh_personality",
    ]
    .map(|name| unsafe { library.get::<*const ()>(name.as_bytes()) }.is_ok());
    assert_eq!(has, [true, false, false, false]);
}

thread_local!(static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });

/// What `log` calls. The `build.rs` has the linker make this visible to a library.
#[unsafe(no_mangle)]
unsafe extern "C" fn metor_log(level: u8, text: &Slice, file: &Slice, line: u32) {
    let [text, file] = [text, file].map(|slice| {
        let from = std::ptr::with_exposed_provenance::<u8>(slice.address as usize);
        // SAFETY: each is a `str` in the program.
        let bytes = unsafe { std::slice::from_raw_parts(from, slice.len as usize) };
        std::str::from_utf8(bytes).expect("a `str` is UTF-8")
    });
    LINES.with_borrow_mut(|lines| lines.push(format!("{level} {file}:{line} {text}")));
}

#[test]
fn a_host_gets_what_a_library_logs() {
    let mut compiler = Compiler::default();
    let source = "import log\n\n@export\ndef f(x: f64) -> None:\n    log.warn(f\"{x=}\")\n";
    compiler.set_file("main", source);
    let object = compiler.shared_library(&[]).expect("it compiles");
    assert_eq!(object.externs, ["metor_log"]);
    let x = 1.5_f64;
    // SAFETY: it takes one of these, and returns nothing.
    let done = unsafe { call(&load(&object.bytes), "f", &[std::ptr::from_ref(&x).cast()]) };
    assert_eq!(done, Ok(()));
    assert_eq!(LINES.take(), ["30 main:5 x=1.5"]);
}

/// Compiles this Rust to a static library.
fn rust(folder: &Path, source: &str, args: &[&str]) -> PathBuf {
    let [from, to] = ["own.rs", "libown.a"].map(|name| folder.join(name));
    std::fs::write(&from, source).expect("there is room for a file");
    let mut command = Command::new("rustc");
    command.args(["--edition=2024", "--crate-type=staticlib", "-o"]);
    let status = command.args([&to, &from]).args(args).status();
    assert!(status.expect("there is a Rust compiler").success());
    to
}

#[test]
fn a_library_can_have_rust_of_its_own() {
    let folder = tempfile::tempdir().expect("there is room for a folder");
    let own = "#[unsafe(no_mangle)]
        extern \"C\" fn test_sum(n: u32) -> f64 {
            let all: Vec<f64> = (0..n).map(f64::from).collect();
            all.iter().sum()
        }";
    let own = rust(folder.path(), own, &[]);
    let source = "@extern(\"test_sum\")\ndef sum(n: u32) -> f64: ...\n";
    let export = "@export\ndef with_ours(n: u32) -> f64:\n    return sum(n) + large()\n";
    let mut compiler = Compiler::default();
    compiler.set_file("main", &*format!("{SOURCE}\n{source}\n{export}"));
    let object = compiler.shared_library(&[&own]).expect("it compiles");
    assert_eq!(object.externs, [""; 0]);
    let n = 5_u32;
    // SAFETY: it takes one of these, and returns an `f64`.
    let sum = unsafe {
        call(
            &load(&object.bytes),
            "with_ours",
            &[std::ptr::from_ref(&n).cast()],
        )
    };
    assert_eq!(sum, Ok(10.5));
}
