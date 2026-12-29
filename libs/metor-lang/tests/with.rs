//! `with`, what a function lends to be changed, and `new[T]`.

mod common;

use common::{Host, compile};
use metor_lang::Compiler;
use wasmi::Val;

const HEAD: &str = r#"
from dataclasses import dataclass
from typing import Literal

@derive(Copy)
@dataclass
class Point:
    x: i64
    y: i64 = 7

@dataclass
class Row:
    n: i64
    at: Point
    all: FixedList[i64, Literal[4]]
    flag: bool = True
    k: i64 = 5

class Table:
    count: i64
    left: i64
    rows: Array[Row, Literal[3]]

    def __init__(self) -> None:
        self.count = 0
        self.left = 0
        self.rows = [row(), row(), row()]

    def __enter__(self: mut[Self]) -> new[Row]:
        return self.rows[usize(self.count)]

    def __exit__(self: mut[Self], *_: object) -> None:
        self.count += 1

    def pick(self: mut[Self], i: usize) -> mut[Row]:
        if i > 1:
            return self.rows[2]
        r = borrow(self.rows[i])
        return r

    def sum(self) -> i64:
        n = self.count * 1000
        for r in self.rows:
            n += r.n + r.at.x + i64(len(r.all))
        return n

@dataclass
class Book:
    table: Table
    n: i64 = 0

    def row(self: mut[Self]) -> mut[Table]:
        return self.table

# Counts up as it enters and leaves.
@dataclass
class Guard:
    n: i64 = 1
    items: FixedList[i64, Literal[4]] = [4, 5]

    def __enter__(self: mut[Self]) -> i64:
        self.n *= 10
        return self.n

    def __exit__(self: mut[Self], *_: object) -> None:
        self.n += 1
        self.items.clear()

    def look(self) -> Slice[i64]:
        return self.items

@dataclass
class Quiet:
    n: i64

    def __enter__(self) -> None:
        pass

    def __exit__(self, *_: object) -> None:
        pass

def row() -> Row:
    return Row(0, Point(0, 0), [])
"#;

fn refused(source: &str) -> Vec<String> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", format!("{HEAD}{source}\n"));
    let above = HEAD.lines().count() as u32;
    let errors = compiler.check().into_iter();
    errors
        .map(|error| format!("{}: {}", error.line.saturating_sub(above), error.message))
        .collect()
}

fn call(host: &mut Host, c: bool) -> Option<i64> {
    let result = host.call("test", &[Val::I32(c.into())]);
    result.expect("runs").and_then(|value| value.i64())
}

fn run(body: &str) -> [Option<i64>; 2] {
    let source = format!("{HEAD}\n@export\ndef test(c: bool) -> i64:\n    {body}\n");
    let mut host = compile(&[("test", &source)], "test");
    [false, true].map(|c| call(&mut host, c))
}

#[test]
fn a_block_fills_in_a_value_where_it_is() {
    for (body, no, yes) in [
        (
            "t = Table()\n    with t as r:\n        r.n = 5\n        r.at = Point(r.n + 1)\n        r.all = [1, r.at.y]\n        r.all.append(r.k)\n    return t.sum()",
            1014,
            1014,
        ),
        (
            "t = Table()\n    with t as r:\n        r.at = Point(1)\n        r.at.x = 9\n        r.all = []\n        if c:\n            r.n = 1\n        else:\n            r.n = 2\n        r.n += 1\n    return t.sum()",
            1012,
            1011,
        ),
        // The same name again, for another place and another type.
        (
            "t = Table()\n    with t as r:\n        r.n = 5\n        r.at = Point(1)\n        r.all = []\n    with t as r:\n        r.at = Point(2)\n        r.n = 6\n        r.all = [1]\n    with Guard() as r:\n        r += 3\n    return t.sum()",
            2015,
            2015,
        ),
        (
            "b = Book(Table())\n    for i in range(3):\n        with b.row() as r:\n            r.n = i64(i)\n            r.at = Point(i64(i))\n            r.all = []\n            if i == 1 and c:\n                break\n            r.k = 8\n    return b.table.sum()",
            3006,
            2002,
        ),
        (
            "t = Table()\n    n = 0\n    while n < 3:\n        n += 1\n        with t as r:\n            r.n = n\n            r.at = Point(0)\n            r.all = []\n            if c:\n                continue\n            r.at.x = 1\n    return t.sum()",
            3009,
            3006,
        ),
    ] {
        assert_eq!(run(body), [Some(no), Some(yes)], "{body}");
    }
}

#[test]
fn leaving_a_block_runs_its_exit() {
    for (body, no, yes) in [
        (
            "g = Guard()\n    with g as n:\n        n += 1\n    return g.n * 100 + n",
            1111,
            1111,
        ),
        (
            "g = Guard()\n    with g:\n        if c:\n            return 5\n    return g.n",
            11,
            5,
        ),
        (
            "g = Guard()\n    x = early(g, c)\n    return g.n * 100 + x",
            1110,
            1101,
        ),
        // The inner one leaves first.
        (
            "g = Guard()\n    h = Guard(2)\n    with g as a, h as b:\n        g2 = a + b\n    return g2 * 1000 + g.n + h.n",
            30032,
            30032,
        ),
        ("with Guard(4) as n:\n        pass\n    return n", 40, 40),
        (
            "q = Quiet(3)\n    with q:\n        n = q.n\n    return n",
            3,
            3,
        ),
        (
            "g = Guard()\n    for i in range(3):\n        with g:\n            for j in range(4):\n                if c:\n                    break\n                if j == 2:\n                    continue\n    return g.n",
            1111,
            1111,
        ),
        (
            "g = Guard()\n    for i in range(3):\n        with g:\n            if c and i == 1:\n                break\n    return g.n",
            1111,
            111,
        ),
    ] {
        let source = format!(
            "{HEAD}
def early(g: mut[Guard], c: bool) -> i64:
    with g as n:
        if c:
            return i64(len(\"a\"))
        return n
@export
def test(c: bool) -> i64:
    {body}
"
        );
        let mut host = compile(&[("test", &source)], "test");
        assert_eq!(
            [false, true].map(|c| call(&mut host, c)),
            [Some(no), Some(yes)],
            "{body}"
        );
    }
}

#[test]
fn a_function_can_lend_its_result() {
    for (body, wanted) in [
        (
            "r = borrow(t.pick(1))\n    r.n = 4\n    r.all.append(1)\n    return t.sum()",
            5,
        ),
        ("t.pick(0).all.append(3)\n    return t.sum()", 1),
        ("n = t.pick(0).at\n    return n.x + n.y", 0),
        (
            "r = borrow(again(t))\n    r.k = 9\n    return t.pick(1).k",
            9,
        ),
        (
            "r = copy(t.pick(1))\n    r.n = 8\n    return t.sum() + r.n",
            8,
        ),
        (
            "p = borrow(t.pick(1).at)\n    p.x = 6\n    return t.sum()",
            6,
        ),
    ] {
        let source = format!(
            "{HEAD}
def again(t: mut[Table]) -> mut[Row]:
    return t.pick(1)
@export
def test(c: bool) -> i64:
    t = Table()
    {body}
"
        );
        let mut host = compile(&[("test", &source)], "test");
        assert_eq!(call(&mut host, true), Some(wanted), "{body}");
    }
}

/// The body of `def f(c: bool, t: mut[Table], o: Table) -> i64`, the line that
/// is refused, and why.
#[test]
fn mistakes_are_refused() {
    let set = "r.at = Point(1)\n        r.all = []";
    for (body, line, wanted) in [
        ("with t as r:\n        r.n = 1", 2, "`r.at` is not set yet"),
        (
            "with t as r:\n        r.n = r.n + 1",
            3,
            "`r.n` is not set yet",
        ),
        ("with t as r:\n        r.n += 1", 3, "`r.n` is not set yet"),
        (
            "with t as r:\n        r.at.x = 1",
            3,
            "`r.at` is not set yet",
        ),
        (
            "with t as r:\n        r.all.append(1)",
            3,
            "`r.all` is not set yet",
        ),
        (
            "with t as r:\n        x = copy(r)",
            3,
            "`r.n` is not set yet",
        ),
        (
            "with t as r:\n        SET\n        if c:\n            r.n = 1",
            2,
            "`r.n` is not set yet",
        ),
        (
            "with t as r:\n        SET\n        if c:\n            return 1\n        r.n = 1",
            6,
            "`r.n` is not set yet",
        ),
        (
            "for i in range(2):\n        with t as r:\n            if c:\n                break\n            r.n = 1\n            r.at = Point(1)\n            r.all = []",
            5,
            "`r.n` is not set yet",
        ),
        (
            "for i in range(2):\n        with t as r:\n            if c or i == 0:\n                r.n = 1\n            r.at = Point(1)\n            r.all = []",
            3,
            "`r.n` is not set yet",
        ),
        // The block borrows what it enters.
        (
            "with t as r:\n        SET\n        r.n = t.count",
            5,
            "borrows `t`",
        ),
        (
            "with t as r:\n        SET\n        r.n = 1\n        t.count = 1",
            6,
            "the `with` borrows `t`",
        ),
        (
            "with t as r:\n        SET\n        r.n = 1\n        x = borrow(r)\n    x.n = 1",
            2,
            "`x` still borrows",
        ),
        (
            "with t as r:\n        SET\n        r.n = 1\n        x = r.all[:]\n    return x[0]",
            2,
            "`x` still borrows",
        ),
        (
            "with t as r:\n        SET\n        r.n = 1\n    r.n = 2",
            6,
            "nothing is named `r`",
        ),
        (
            "with t:\n        pass",
            2,
            "name this with `as`, to fill it in",
        ),
        (
            "with t as c:\n        pass",
            2,
            "`c` is something else already; use another name",
        ),
        (
            "with o as r:\n        pass",
            2,
            "this `with` needs `mut[Table]`, but `o` is a read-only borrow",
        ),
        (
            "with 3 as r:\n        r.n = 1",
            2,
            "a `with` needs `__enter__` and `__exit__`, which `i64` lacks",
        ),
        (
            "with Point(1) as r:\n        r.n = 1",
            2,
            "a `with` needs `__enter__` and `__exit__`, which `Point` lacks",
        ),
        (
            "with Quiet(1) as r:\n        pass",
            2,
            "`__enter__` of `Quiet` returns nothing to name",
        ),
        (
            "with t as (a, b):\n        pass",
            2,
            "a `with` gives its value one name",
        ),
        // What is lent.
        ("r = t.pick(0)", 2, "cannot move out of a borrow"),
        (
            "r = borrow(t.pick(0))\n    t.count = 1\n    r.n = 1",
            3,
            "`r` still borrows `t`",
        ),
        (
            "r = borrow(t.pick(0))\n    q = borrow(t.pick(1))\n    r.n = q.n",
            3,
            "`r` still borrows `t`",
        ),
        (
            "r = borrow(o.pick(0))",
            2,
            "`pick` needs `mut[Table]`, but `o` is a read-only borrow",
        ),
        (
            "t.pick(0).n = 1",
            2,
            "call this first, as in `x = borrow(..)`",
        ),
        (
            "t.pick(0).n += 1",
            2,
            "call this first, as in `x = borrow(..)`",
        ),
        (
            "t.__enter__().n = 1",
            2,
            "only a `with` can fill in what this returns",
        ),
        (
            "r = borrow(t.__enter__())",
            2,
            "only a `with` can fill in what this returns",
        ),
    ] {
        let body = body.replace("SET", set);
        let found = refused(&format!(
            "def f(c: bool, t: mut[Table], o: Table) -> i64:\n    {body}\n    return 0"
        ));
        let ok = found
            .iter()
            .any(|error| error.starts_with(&format!("{line}: ")) && error.contains(wanted));
        assert!(ok, "{body}\n{found:#?}");
    }
    for (source, wanted) in [
        (
            "def f(o: Table) -> mut[Row]:\n    return o.rows[0]",
            "2: `o` is a read-only borrow; declare it `mut[Table]`",
        ),
        (
            "def f() -> mut[Row]:\n    r = row()\n    return r",
            "3: `r` does not outlive this call",
        ),
        (
            "def f(t: own[Table]) -> mut[Row]:\n    return t.rows[0]",
            "2: `t` does not outlive this call",
        ),
        (
            "def f(t: mut[Table]) -> mut[Row]:\n    return row()",
            "2: this lends its result, so return something that has a name",
        ),
        (
            "def f(t: mut[Table]) -> mut[Row]:\n    return t.rows[0].at",
            "2: expected `Row`, found `Point`",
        ),
        (
            "def f(t: mut[Table]) -> mut[Row]:\n    pass",
            ": not every path returns a `Row`",
        ),
        ("def f(t: mut[Table]) -> mut[Row]:\n    return", ""),
        (
            "def f(t: mut[Table]) -> mut[i64]:\n    return t.count",
            "1: a `mut` holds fields or elements; return a new value instead",
        ),
        (
            "def f(t: mut[Table]) -> new[Row]:\n    return t.rows[0]",
            "1: only what `__enter__` returns can be `new`",
        ),
        (
            "def f(t: mut[Table]) -> own[Row]:\n    return t.rows[0]",
            "1: only a parameter can be `own`",
        ),
        (
            "def f(t: new[Table]) -> None:\n    pass",
            "1: only what `__enter__` returns can be `new`",
        ),
        (
            "@export\ndef f(t: mut[Table]) -> mut[Row]:\n    return t.rows[0]",
            ": what a host calls cannot lend its result; return a value",
        ),
        (
            "class A:\n    x: i64\n    def __exit__(self, *args: object) -> None:\n        pass",
            "3: `__exit__` takes `self` and `*_: object`",
        ),
        (
            "class A:\n    x: i64\n    def __exit__(self, *_: object) -> bool:\n        return True",
            "3: `__exit__` returns nothing",
        ),
        (
            "def f(*_: object) -> None:\n    pass",
            "1: `*args` and `**kwargs` are not supported",
        ),
        // A returned view cannot look at what the exit changes.
        (
            "@dataclass\nclass Lock:\n    g: Guard\n    def __enter__(self: mut[Self]) -> mut[Guard]:\n        return self.g\n    def __exit__(self: mut[Self], *_: object) -> None:\n        self.g.items.clear()\ndef f(g: mut[Lock]) -> Slice[i64]:\n    with g as k:\n        return k.look()",
            "still borrow",
        ),
    ] {
        let found = refused(source);
        assert!(
            found.iter().any(|error| error.contains(wanted)),
            "{source}\n{found:#?}"
        );
    }
}
