//! Shared libraries, which this loads and calls.

use std::ffi::c_void;

use libloading::{Library, Symbol};
use metor_lang_next::{Compiler, Context, NativeError, Trap};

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
    compiler.shared_library().map(|library| library.bytes)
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

#[test]
fn a_library_cannot_need_another() {
    let source = "@extern(\"test_other\")\ndef other() -> i32: ...\n\n@export\ndef f() -> i32:\n    return other()\n";
    assert_eq!(
        compile(source),
        Err(NativeError::Missing("test_other".into()))
    );
}
