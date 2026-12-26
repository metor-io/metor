//! Any bytes are refused as a library, or link into a valid module.

#![no_main]

use libfuzzer_sys::fuzz_target;
use metor_lang::Compiler;

/// Calls functions of `tests/library.wasm`, which is the seed. Each is a module
/// of its own, so that one that is gone does not hide the others.
const SOURCE: &str = "
@extern(\"lib.third\")
def third(x: f64) -> f64: ...

@extern(\"lib.area\")
def area(shape: usize, x: f64) -> f64: ...

@extern(\"lib.median\")
def median(xs: Slice[f64]) -> f64: ...

def one(x: f64) -> f64:
    return third(x)

def two(x: f64) -> f64:
    return area(1, x)

def three(xs: Slice[f64]) -> f64:
    return median(xs)
";

fuzz_target!(|bytes: &[u8]| {
    let mut compiler = Compiler::default();
    if compiler.set_library("lib", bytes).is_err() {
        return;
    }
    let (externs, calls) = SOURCE.split_once("def one").expect("it is there");
    let calls = format!("def one{calls}");
    let externs: Vec<_> = externs.trim().split("\n\n").collect();
    for (external, call) in externs.iter().zip(calls.trim().split("\n\n")) {
        compiler.set_file("test", format!("{external}\n\n{call}\n"));
        if let Ok(module) = compiler.compile("test") {
            wasmparser::validate(module.wasm).expect("the module is valid");
        }
    }
});
