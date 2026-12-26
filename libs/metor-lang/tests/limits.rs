//! What an edit changes, and how large a program can be.

mod common;

use std::fmt::Write;

use common::{compile, errors};
use metor_lang::Compiler;
use wasmi::Val;

/// The WASM for `source`, from a compiler that has seen nothing else.
fn clean(source: &str) -> Vec<u8> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    compiler.compile("test").expect("no errors").wasm.to_vec()
}

/// Zeros are equal to each other, and a NaN to nothing. Neither may decide
/// whether to compile a function again.
#[test]
fn an_edit_to_any_float_compiles_again() {
    let values = [
        "0.0",
        "-0.0",
        "1.0",
        "(0.0 * -1.0)",
        "(0.0 * 1.0)",
        "(1e999 - 1e999)",
        "1e999",
    ];
    let source = |value: &str| {
        format!(
            "K: f64 = {value}\n\
             def constant() -> f64:\n    return K\n\
             def literal(x: f64) -> f64:\n    return x * {value}\n\
             def default(x: f64 = {value}) -> f64:\n    return x\n\
             def defaulted() -> f64:\n    return default()\n\
             def narrow() -> f32:\n    x: f32 = {}\n    return x\n",
            if value.contains('e') { "0.5" } else { value },
        )
    };
    let mut edited = Compiler::default();
    for from in values {
        for to in values {
            for value in [from, to] {
                edited.set_file("test", source(value));
                let wasm = edited.compile("test").expect("no errors").wasm;
                assert!(wasm == clean(&source(value)), "{from} to {to}");
            }
        }
    }
}

fn sum(terms: usize) -> String {
    let more = " + x".repeat(terms - 1);
    format!("def f(x: i32) -> i32:\n    return x{more}\n")
}

fn both(terms: usize) -> String {
    let more = " and x > 0".repeat(terms - 1);
    format!("def f(x: i32) -> i32:\n    return 1 if x > 0{more} else 0\n")
}

fn cases(count: usize) -> String {
    let mut text = String::from("def f(x: i32) -> i32:\n    match x:\n");
    for i in 0..count {
        writeln!(text, "        case {i}:\n            return {}", i + 1).expect("to a string");
    }
    text + "        case _:\n            return -1\n"
}

fn elifs(count: usize) -> String {
    let mut text = String::from("def f(x: i32) -> i32:\n    if x == 0:\n        return 1\n");
    for i in 1..count {
        writeln!(text, "    elif x == {i}:\n        return {}", i + 1).expect("to a string");
    }
    text + "    return -1\n"
}

/// Compiles and calls `f`. Tests have small stacks, so this also checks that
/// the compiler makes room for itself.
fn run(source: String, x: i32) -> i32 {
    let mut host = compile(&[("test", &source)], "test");
    let result = host.call("f", &[Val::I32(x)]).expect("no trap");
    result.and_then(|value| value.i32()).expect("an i32")
}

#[test]
fn a_long_sum_compiles_and_runs() {
    assert_eq!(run(sum(3_900), 3), 11_700);
}

#[test]
fn a_long_condition_compiles_and_runs() {
    assert_eq!(run(both(1_900), 3), 1);
}

/// As deep as a program can be, on WASM alone.
#[test]
fn the_longest_chains_run_in_wasm() {
    for source in [cases(3_900), elifs(3_900)] {
        let mut compiler = Compiler::default();
        compiler.set_file("test", source);
        let module = compiler.compile("test").expect("no errors");
        let mut host = common::Host::new(module.wasm, module.manifest.clone());
        let result = host.call("f", &[Val::I32(3_899)]).expect("no trap");
        assert_eq!(result.and_then(|value| value.i32()), Some(3_900));
    }
}

#[test]
fn long_chains_compile_and_run() {
    assert_eq!(run(cases(800), 799), 800);
    assert_eq!(run(elifs(800), 799), 800);
}

/// The proof takes time quadratic in the number of paths.
#[test]
#[ignore = "takes a minute"]
fn the_longest_chains_are_proven() {
    assert_eq!(run(cases(3_900), 3_899), 3_900);
    assert_eq!(run(elifs(3_900), 3_899), 3_900);
}

#[test]
fn deeper_programs_are_refused() {
    for source in [sum(100_000), both(100_000), cases(20_000), elifs(20_000)] {
        let errors = errors(&source);
        let deep = errors.iter().filter(|e| e.contains("nested too deeply"));
        assert_eq!(deep.count(), 1, "{errors:?}");
    }
}
