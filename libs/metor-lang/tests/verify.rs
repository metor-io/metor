//! Whether the interpreter would notice if the compiler were wrong.

#![cfg(feature = "verify")]

mod common;

use metor_lang::Compiler;
use metor_lang::verify::{Program, Stop};

const PRELUDE: &str = "
from dataclasses import dataclass
from typing import Literal

type Bytes = FixedList[i32, Literal[8]]

@dataclass
class Box:
    n: i32
    items: Bytes

    def view(self) -> Slice[i32]:
        return self.items

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        self.items.append(self.n)
        return self.n

    def finish(self: own[Self]) -> i32:
        self.n = 100
        return self.n

def box(n: i32) -> Box:
    b = Box(n, FixedList())
    b.items.append(n)
    b.items.append(n + 1)
    return b

def total(xs: Slice[i32]) -> i32:
    n: i32 = 0
    for x in xs:
        n += x
    return n

def consume(b: own[Box]) -> i32:
    return b.n

def both(a: mut[Box], b: Box) -> i32:
    a.n = 5
    return a.n + b.n

def swap(a: mut[Box], b: mut[Box]) -> None:
    n = a.n
    a.n = b.n
    b.n = n
";

/// Runs `test` even if the project has errors, which it must if `refused`.
fn run(source: &str, refused: bool) -> Result<Option<u64>, Stop> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", common::exported(&(format!("{PRELUDE}\n{source}"))));
    let errors = compiler.check();
    assert_eq!(errors.is_empty(), !refused, "{source}\n{errors:#?}");
    let mut program = Program::new(&compiler, "test", 0).expect("it is there");
    program.call("test", &[])
}

/// Each of these is refused by the borrow checker alone. Without it, the
/// interpreter has to find what would go wrong.
#[test]
fn what_the_borrow_checker_refuses_is_a_fault() {
    let ended = "used after";
    let unwritten = "nothing wrote them";
    let held = "while a call borrows it";
    let cases = [
        // Used after a move.
        ("a = box(1)\nconsume(a)\nreturn a.n", unwritten),
        ("a = box(1)\nn = a.finish()\nreturn a.n", unwritten),
        ("a = box(1)\nb = a\nreturn b.n + a.n", unwritten),
        (
            "a = box(1)\nn: i32 = 0\nwhile n < 3:\n    n += consume(a)\nreturn n",
            unwritten,
        ),
        // Changed while a view looks at it.
        ("a = box(1)\nv = a.view()\na.bump()\nreturn total(v)", ended),
        (
            "a = box(1)\nv = a.view()\nw = v[0:]\na.bump()\nreturn w[0]",
            ended,
        ),
        (
            "a = box(1)\nv: Slice[i32] = a.items\na.items.clear()\nreturn v[0]",
            ended,
        ),
        ("a = box(1)\nv = a.view()\na = box(2)\nreturn v[1]", ended),
        ("a = box(1)\nv = a.view()\nconsume(a)\nreturn v[0]", ended),
        (
            "a = box(1)\nfor x in a.items:\n    a.items.append(x)\nreturn 0",
            ended,
        ),
        (
            "a = box(1)\nv = a.view()\nn: i32 = 0\nwhile n < 3:\n    n += v[0]\n    a.bump()\nreturn n",
            ended,
        ),
        (
            "b = box(9)\nv = b.view()\nn: usize = 0\nwhile n < 3:\n    w = v\n    v = box(1).view()\n    n += 1\n    if n > 2:\n        return w[0]\nreturn 0",
            ended,
        ),
        (
            "xs: FixedList[Box, Literal[2]] = FixedList()\nxs.append(box(1))\nv: Slice[Box] = xs\nw = v[0].view()\nxs[0].n = 3\nxs.clear()\nreturn w[0]",
            ended,
        ),
        // Lent twice to one call.
        ("a = box(1)\nreturn both(a, a)", held),
        ("a = box(1)\nswap(a, a)\nreturn a.n", held),
    ];
    for (body, expected) in cases {
        let body: String = body.lines().map(|line| format!("    {line}\n")).collect();
        let source = format!("def test() -> i32:\n{body}");
        match run(&source, true) {
            Err(Stop::Fault(why)) => assert!(why.contains(expected), "{why}\n{source}"),
            other => panic!("{other:?}\n{source}"),
        }
    }
    let cases = [
        // Outlives what it looks at.
        "def bad() -> Slice[i32]:\n    a = box(1)\n    return a.view()",
        "def bad() -> Slice[i32]:\n    return box(1).view()",
        "def lose(a: own[Box]) -> Slice[i32]:\n    return a.items\n\ndef bad() -> Slice[i32]:\n    return lose(box(1))",
    ];
    for source in cases {
        let source = format!("{source}\n\ndef test() -> i32:\n    v = bad()\n    return v[0]\n");
        let stop = run(&source, true);
        let ok = matches!(&stop, Err(Stop::Fault(why)) if why.contains("used after") || why.contains(unwritten));
        assert!(ok, "{stop:?}\n{source}");
    }
}

/// Near misses of the above, which are fine.
#[test]
fn what_the_borrow_checker_accepts_is_not() {
    let cases = [
        (
            "a = box(1)\nv = a.view()\nn = total(v)\na.bump()\nreturn n",
            3,
        ),
        (
            "a = box(1)\nb = box(2)\nswap(a, b)\nreturn a.n * 10 + b.n",
            21,
        ),
        ("a = box(1)\nv = a.view()\na.n = 7\nreturn a.n", 7),
        (
            "a = box(1)\nv: Slice[i32] = a.items\na.n = 7\nreturn v[1] + a.n",
            9,
        ),
        ("a = box(1)\nconsume(a)\na = box(4)\nreturn a.n", 4),
        ("a = box(1)\nb = copy(a)\na.bump()\nreturn both(a, b)", 6),
    ];
    for (body, expected) in cases {
        let body: String = body.lines().map(|line| format!("    {line}\n")).collect();
        let source = format!("def test() -> i32:\n{body}");
        assert_eq!(run(&source, false), Ok(Some(expected)), "{source}");
    }
}
