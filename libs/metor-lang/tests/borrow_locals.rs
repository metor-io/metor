//! `name = borrow(x)`: a local that stands for something else, and can change
//! it.

mod common;

use common::compile;
use metor_lang::Compiler;

const HEAD: &str = r#"
from dataclasses import dataclass
from typing import Literal

@derive(Copy)
@dataclass
class Point:
    x: i64
    y: i64

@dataclass
class Filter:
    gain: i64
    at: Point
    taps: FixedList[i64, Literal[4]]

    def bump(self: mut[Self], by: i64) -> i64:
        self.gain += by
        return self.gain

    def view(self) -> Slice[i64]:
        return self.taps

@dataclass
class Nav:
    one: Filter
    all: FixedList[Filter, Literal[3]]
    count: i64
    maybe: Point | None

@dataclass
class Reader:
    rest: str
    last: str
    n: i64

def filter(gain: i64) -> Filter:
    return Filter(gain, Point(gain, 2), [gain, gain + 1])

def nav() -> Nav:
    return Nav(filter(1), [filter(2), filter(3)], 0, None)

def double(f: mut[Filter]) -> None:
    f.gain *= 2

def total(f: Filter) -> i64:
    n = f.gain * 1000 + f.at.x * 100
    for tap in f.taps:
        n += tap
    return n

def name(c: bool) -> FrameStr[Literal[16]]:
    return "abc" if c else "xy"
"#;

fn refused(source: &str) -> Vec<String> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", format!("{HEAD}{source}\n"));
    let above = HEAD.lines().count() as u32;
    let errors = compiler.check().into_iter();
    errors
        .map(|error| format!("{}: {}", error.line - above, error.message))
        .collect()
}

#[test]
fn changes_reach_the_original() {
    for (body, wanted) in [
        (
            "f = borrow(n.one)\n    f.gain = 7\n    return n.one.gain",
            7,
        ),
        (
            "f = borrow(n.one)\n    f.gain += 7\n    f.gain *= 2\n    return n.one.gain",
            16,
        ),
        (
            "f = borrow(n.all[1])\n    f.at.x = 9\n    return n.all[1].at.x * 10 + n.all[0].at.x",
            92,
        ),
        (
            "f = borrow(n.all[-1])\n    f.taps.append(5)\n    f.taps[0] = 8\n    return total(n.all[1])",
            3317,
        ),
        (
            "f = borrow(n.one)\n    a = f.bump(4)\n    double(f)\n    return a * 100 + n.one.gain",
            510,
        ),
        // A part of a borrow, after which the borrow itself goes on.
        (
            "f = borrow(n.one)\n    p = borrow(f.at)\n    p.y = 5\n    f.gain = p.y\n    return n.one.at.y * 10 + n.one.gain",
            55,
        ),
        (
            "t = borrow(n.one.taps)\n    t.clear()\n    t.append(3)\n    t[0] += 1\n    return n.one.taps[0] + i64(len(n.one.taps))",
            5,
        ),
        // The index is worked out once.
        (
            "i: usize = 0\n    f = borrow(n.all[i])\n    i = 1\n    f.gain = 50\n    return n.all[0].gain + n.all[i].gain",
            53,
        ),
        // It stops being lent when it is last used.
        (
            "f = borrow(n.one)\n    f.gain = 3\n    n.one = filter(8)\n    return n.one.gain",
            8,
        ),
        (
            "f = borrow(n.one)\n    f.gain = 3\n    f = borrow(n.all[0])\n    f.gain = 4\n    return n.one.gain * 10 + n.all[0].gain",
            34,
        ),
        (
            "for i in range(2):\n        f = borrow(n.all[i])\n        f.gain += 10\n    return n.all[0].gain * 100 + n.all[1].gain",
            1213,
        ),
        (
            "if c:\n        f = borrow(n.one)\n    else:\n        f = borrow(n.all[0])\n    f.gain = 70\n    return n.one.gain * 100 + n.all[0].gain",
            7002,
        ),
        (
            "a = borrow(n.one)\n    b = borrow(n.all)\n    a.gain = 6\n    b[0].gain = a.gain + 1\n    return n.one.gain * 10 + n.all[0].gain",
            67,
        ),
        // What is read from it is a value of its own.
        (
            "f = borrow(n.one)\n    p = f.at\n    g = copy(f)\n    f.at.x = 40\n    f.gain = 40\n    return p.x * 10 + g.gain",
            11,
        ),
        (
            "f = borrow(n.one)\n    s = 0\n    for x in f.taps:\n        s += x\n    f.gain = s\n    return n.one.gain",
            3,
        ),
        (
            "f: Filter = borrow(n.one)\n    f.gain = 2\n    return n.one.gain",
            2,
        ),
        // It can hold only what the original does.
        (
            "s = name(c)\n    r = Reader(s, \"\", 0)\n    q = borrow(r)\n    q.last = q.rest[1:]\n    q.rest = \"new\"\n    return i64(len(r.last)) * 10 + i64(len(r.rest))",
            23,
        ),
    ] {
        let source =
            format!("{HEAD}\n@export\ndef test(c: bool) -> i64:\n    n = nav()\n    {body}\n");
        let mut host = compile(&[("test", &source)], "test");
        let result = host.call("test", &[wasmi::Val::I32(1)]);
        let result = result.unwrap_or_else(|error| panic!("{body}: {error:?}"));
        assert_eq!(result.and_then(|value| value.i64()), Some(wanted), "{body}");
    }
}

#[test]
fn a_parameter_can_be_borrowed_in_part() {
    let source = "
@export
def test(c: bool) -> i64:
    n = nav()
    t = tune(n, 1)
    k = i64(len(t))
    return total(n.all[1]) + k
def tune(n: mut[Nav], i: usize) -> Slice[i64]:
    f = borrow(n.all[i])
    f.gain = 4
    f.taps[0] = 0
    n.count += 1
    g = borrow(n.all[i])
    g.at.x = 5
    return g.taps
";
    let mut host = compile(&[("test", &format!("{HEAD}{source}"))], "test");
    let result = host.call("test", &[wasmi::Val::I32(1)]).expect("runs");
    assert_eq!(result.and_then(|value| value.i64()), Some(4506));
}

#[test]
fn the_original_stays_lent() {
    let lent = "`f` still borrows `n.one`";
    for (body, line, wanted) in [
        (
            "f = borrow(n.one)\n    x = n.one.gain\n    f.gain = x",
            4,
            lent,
        ),
        (
            "f = borrow(n.one)\n    n.one.gain = 2\n    f.gain = 3",
            4,
            lent,
        ),
        (
            "f = borrow(n.one)\n    n.one = filter(1)\n    return f.gain",
            4,
            lent,
        ),
        ("f = borrow(n.one)\n    m = n\n    return f.gain", 4, lent),
        (
            "f = borrow(n.one)\n    g = borrow(n.one)\n    f.gain = g.gain",
            4,
            lent,
        ),
        (
            "f = borrow(n.one)\n    g = borrow(n.one.at)\n    f.gain = g.x",
            4,
            lent,
        ),
        (
            "f = borrow(n.all[0])\n    g = borrow(n.all[1])\n    f.gain = g.gain",
            4,
            "`f` still borrows `n.all`",
        ),
        (
            "v = n.one.view()\n    f = borrow(n.one)\n    f.gain = v[0]",
            4,
            "`v` still borrows `n.one`",
        ),
        // What borrows from the borrow.
        (
            "f = borrow(n.one)\n    v = f.view()\n    f.taps.clear()\n    return v[0]",
            5,
            "`v` still borrows `f`",
        ),
        (
            "f = borrow(n.one)\n    v = f.taps[:]\n    n.one.taps.clear()\n    return v[0]",
            5,
            "`v` still borrows",
        ),
        (
            "f = borrow(n.one)\n    p = borrow(f.at)\n    f.at.x = 1\n    p.x = 2",
            5,
            "`p` still borrows `f.at`",
        ),
        (
            "f = borrow(n.one)\n    p = borrow(f.at)\n    n.one.at.x = 1\n    p.x = 2",
            5,
            "still borrows",
        ),
        (
            "f = borrow(n.one)\n    for x in f.taps:\n        f.taps.append(x)",
            5,
            "the loop borrows `f.taps`",
        ),
        (
            "f = borrow(n.all[0])\n    for i in range(2):\n        f.gain = 1\n        f = borrow(n.all[i])\n        n.all.clear()",
            7,
            "`f` still borrows `n.all`",
        ),
    ] {
        let found = refused(&format!(
            "def test(c: bool) -> i64:\n    n = nav()\n    {body}\n    return 0"
        ));
        let ok = found
            .iter()
            .any(|error| error.starts_with(&format!("{line}: ")) && error.contains(wanted));
        assert!(ok, "{body}\n{found:#?}");
    }
}

#[test]
fn some_things_cannot_be_borrowed() {
    for (body, wanted) in [
        (
            "f = borrow(n.count)",
            "`borrow` works on what holds fields or elements, not on a `i64`",
        ),
        (
            "f = borrow(n.maybe)",
            "`borrow` does not work on an optional yet",
        ),
        (
            "f = borrow(n.one.taps[:])",
            "a `Slice[i64]` is always a read-only borrow",
        ),
        (
            "f = borrow(filter(1))",
            "`borrow` needs something that has a name",
        ),
        (
            "f = borrow(filter(1).at)",
            "`borrow` needs something that has a name",
        ),
        (
            "f = borrow(p)",
            "`p` is a read-only borrow; declare it `mut[Filter]`",
        ),
        (
            "f = borrow(p.at)",
            "`p` is a read-only borrow; declare it `mut[Filter]`",
        ),
        (
            "for x in n.all:\n        f = borrow(x)",
            "`x` is a read-only borrow of an element",
        ),
        ("f = borrow(n.all[:][0])", "a `Slice` is read-only"),
        ("f = borrow()", ""),
        ("f = borrow(n.one, n.one)", ""),
        (
            "double(borrow(n.one))",
            "`borrow` only works as in `name = borrow(x)`",
        ),
        (
            "borrow(n.one).gain = 1",
            "`borrow` only works as in `name = borrow(x)`",
        ),
        (
            "f = borrow(n.one)\n    f = filter(1)",
            "`f` is a borrow; change its parts, or use a new name",
        ),
        (
            "f = borrow(n.one)\n    f = borrow(n.all)",
            "`f` is already a `Filter`; use another name",
        ),
        (
            "f = borrow(n.one)\n    g = f",
            "cannot move out of a borrow",
        ),
        (
            "f: Point = borrow(n.one)",
            "expected `Point`, found `Filter`",
        ),
        (
            "f = filter(1)\n    f = borrow(n.one)",
            "`f` is already a `Filter`; use another name",
        ),
        // The original would have to borrow it too, or one of two would.
        (
            "s = name(c)\n    r = Reader(\"\", \"\", 0)\n    q = borrow(r)\n    q.rest = s",
            "`q` is a borrow, so it cannot be made to borrow `s`",
        ),
        (
            "s = name(c)\n    r = Reader(\"\", \"\", 0)\n    t = Reader(s, \"\", 0)\n    q = borrow(r)\n    if c:\n        q = borrow(t)\n    q.last = q.rest",
            "`q` already borrows something; use another name",
        ),
    ] {
        let found = refused(&format!(
            "def test(c: bool, p: Filter) -> None:\n    n = nav()\n    {body}"
        ));
        assert!(
            found.len() == 1 && found[0].contains(wanted),
            "{body}\n{found:#?}"
        );
    }
    let found = refused(
        "def f(n: mut[Nav]) -> Slice[i64]:\n    m = nav()\n    b = borrow(m.one)\n    return b.taps",
    );
    assert!(
        found.len() == 1 && found[0].contains("`m` does not outlive this call"),
        "{found:#?}"
    );
    // A function of this name is still the one that is called.
    let found = refused(
        "def borrow(x: i64) -> i64:\n    return x\ndef f() -> i64:\n    y = borrow(3)\n    return y",
    );
    assert!(found.is_empty(), "{found:#?}");
}
