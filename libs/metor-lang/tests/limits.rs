//! What an edit changes, and how large a program can be.

mod common;

use std::fmt::Write;

use common::{compile, errors};
use metor_lang::Compiler;
use wasmi::Val;

/// The WASM for `source`, from a compiler that has seen nothing else.
fn clean(source: &str) -> Vec<u8> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", common::exported(source));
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
                edited.set_file("test", common::exported(&(source(value))));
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
        compiler.set_file("test", common::exported(&source));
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

#[test]
#[ignore = "takes a minute"]
fn the_longest_chains_compile_and_run() {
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

/// Each constant uses the one before twice.
fn doubled(count: usize, first: &str) -> String {
    let mut text = format!("K0: f64 = {first}\n");
    for i in 1..count {
        let last = i - 1;
        writeln!(text, "K{i}: f64 = K{last} + K{last}").expect("to a string");
    }
    let last = count - 1;
    text + &format!("def f(x: i32) -> i32:\n    return x + i32(K{last} * 0.0)\n")
}

#[test]
fn constants_do_not_double_the_work() {
    assert_eq!(run(doubled(200, "1.0"), 3), 3);
}

/// These cannot be kept, as they are code and not a number.
#[test]
fn what_would_double_the_work_is_refused() {
    let constants = doubled(60, "one()") + "def one() -> f64:\n    return 1.0\n";
    let mut defaults = String::from("def f0(x: i32 = 1) -> i32:\n    return x\n");
    for i in 1..60 {
        let last = i - 1;
        writeln!(
            defaults,
            "def f{i}(x: i32 = f{last}() + f{last}()) -> i32:\n    return x"
        )
        .expect("to a string");
    }
    for source in [constants, defaults] {
        let errors = errors(&source);
        assert!(!errors.is_empty());
        for error in &errors {
            assert!(error.contains("inside one another"), "{error}");
        }
    }
}

#[test]
fn a_long_chain_of_constants_is_refused() {
    let chain = |count: usize| {
        let mut text = String::from("K0: i32 = 0\n");
        for i in 1..count {
            writeln!(text, "K{i}: i32 = K{} + 1", i - 1).expect("to a string");
        }
        text + &format!("def f(x: i32) -> i32:\n    return x + K{}\n", count - 1)
    };
    assert_eq!(run(chain(250), 1), 250);
    let errors = errors(&chain(3_000));
    assert!(errors[0].contains("inside one another"), "{}", errors[0]);
}

#[test]
fn a_default_that_needs_itself_is_refused() {
    let source = "
from dataclasses import dataclass

@dataclass
class A:
    x: i32 = size(A())

def size(a: A) -> i32:
    return a.x

def f() -> i32:
    return A().x
";
    let errors = errors(source);
    assert!(errors[0].contains("inside one another"), "{errors:?}");
}

/// One that cannot fit would trap on every call.
#[test]
fn values_too_large_for_the_stack_are_refused() {
    let source = |n: usize| {
        let matrix = format!("Array[f64, Literal[{n}], Literal[{n}]]");
        format!(
            "from typing import Literal\n\ndef twice(m: {matrix}) -> {matrix}:\n    \
             a: {matrix} = m + m\n    return a @ a\n"
        )
    };
    let mut compiler = Compiler::default();
    compiler.set_file("test", common::exported(&(source(60))));
    assert!(compiler.compile("test").is_ok());
    compiler.set_file("test", common::exported(&(source(100))));
    let errors = compiler.compile("test").expect_err("no room");
    let message = &errors[0].message;
    assert!(message.contains("KiB of stack"), "{message}");
}

/// `__init__` makes each field where it stays, not on the stack first.
#[test]
fn a_field_can_be_larger_than_the_stack() {
    let source = "class Ring[N: int]:
    items: Array[f64, N]
    total: f64

    def __init__(self, first: f64) -> None:
        self.items = zeros()
        self.items[0] = first
        self.total = first

class State:
    small: Ring[Literal[4]]
    large: Ring[Literal[60000]]
    again: Ring[Literal[60000]]

    def __init__(self, first: f64) -> None:
        self.small = Ring[Literal[4]](first)
        self.large = Ring[Literal[60000]](self.small.total + 1.0)
        self.again = Ring[Literal[60000]](self.large.items[0] + 1.0)

@export
def read(s: State, i: usize) -> f64:
    return s.small.items[0] + s.large.items[i] * 10.0 + s.again.items[i] * 100.0
";
    let mut host = common::compile(&[("test", source)], "test");
    let size = 8 * (4 + 60_000 + 60_000 + 3);
    let state = host.put(&vec![0xff; size]);
    let address = Val::I32(state as i32);
    let first = Val::F64(2.0.into());
    host.call("test.State.__init__", &[address.clone(), first])
        .expect("no trap");
    for (i, value) in [(0, 432.0), (1, 2.0), (59_999, 2.0)] {
        let result = host.call("read", &[address.clone(), Val::I32(i)]);
        let found = result.expect("no trap").and_then(|value| value.f64());
        assert_eq!(found.map(f64::from), Some(value), "{i}");
    }
}

/// Only a field that is not set yet is made in place.
#[test]
fn making_a_field_again_can_read_the_old_one() {
    let source = "class Pair:
    ab: Array[f64, Literal[2]]

    def __init__(self) -> None:
        self.ab = [1.0, 2.0]
        self.ab = [self.ab[1], self.ab[0]]

    def swap(self: mut[Self]) -> None:
        self.ab = [self.ab[1], self.ab[0]]

@export
def f() -> f64:
    p = Pair()
    once = p.ab[0] * 10.0 + p.ab[1]
    p.swap()
    return once * 100.0 + p.ab[0] * 10.0 + p.ab[1]
";
    let mut host = common::compile(&[("test", source)], "test");
    assert_eq!(host.f64("f", &[]), 2112.0);
    let early = source.replacen("[1.0, 2.0]", "[1.0, self.ab[0]]", 1);
    assert!(!common::errors(&early).is_empty(), "it is not set yet");
}
