//! Assigning to a slice, as in `xs[:-1] = xs[1:]`.

mod common;

use common::{Host, compile, errors};
use wasmi::Val;

const PRELUDE: &str = "from dataclasses import dataclass
from typing import Literal

type Row = Array[i64, Literal[4]]
type List = FixedList[i64, Literal[6]]

@dataclass
class Window[N: int]:
    kept: Array[f64, N]

    def push(self: mut[Self], x: f64) -> None:
        self.kept[:-1] = self.kept[1:]
        self.kept[-1] = x

@dataclass
class Box:
    xs: List

    def grow(self: mut[Self]) -> usize:
        self.xs.append(9)
        return len(self.xs)

    def bump(self: mut[Self]) -> Row:
        self.xs[0] += 1
        return [self.xs[0]] * 4

    def all(self) -> Slice[i64]:
        return self.xs

def digits(xs: Slice[i64]) -> i64:
    n: i64 = 0
    for x in xs:
        n = n * 10 + x
    return n

def shift[N: int](xs: mut[Array[i64, N]]) -> None:
    xs[1:] = xs[:-1]

def one() -> usize:
    return 1
";

fn run(body: &str) -> Result<i64, String> {
    let body = body.replace('\n', "\n    ");
    let source = format!(
        "{PRELUDE}\n@export\ndef test(n: usize) -> i64:\n    a: Row = [1, 2, 3, 4]\n    xs: List = [5, 6, 7]\n    {body}\n"
    );
    let mut host: Host = compile(&[("test", &source)], "test");
    match host.call("test", &[Val::I32(2)])? {
        Some(Val::I64(n)) => Ok(n),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_slice_takes_as_many_as_it_holds() {
    for (body, want) in [
        ("a[1:3] = [8, 9]\nreturn digits(a)", 1894),
        ("a[:] = [9, 8, 7, 6]\nreturn digits(a)", 9876),
        ("a[1:1] = xs[3:]\nreturn digits(a)", 1234),
        ("a[n:] = xs[1:]\nreturn digits(a)", 1267),
        ("a[-2:] = xs[:n]\nreturn digits(a)", 1256),
        ("a[:3] = xs\nreturn digits(a)", 5674),
        ("xs[:] = a[1:]\nreturn digits(xs)", 234),
        ("a[one():] = xs\nreturn digits(a)", 1567),
        ("a[:] = a * 2\nreturn digits(a)", 2468),
        ("a[:2] = [7] * 2\nreturn digits(a)", 7734),
        ("a[:2] = a[2:] if n > 2 else xs[:2]\nreturn digits(a)", 5634),
        // Only what is in the list, and it stays as long.
        (
            "xs[1:] = [1, 2]\nreturn digits(xs) * 10 + i64(len(xs))",
            5123,
        ),
        // Either way over itself.
        ("a[:-1] = a[1:]\nreturn digits(a)", 2344),
        ("a[1:] = a[:-1]\nreturn digits(a)", 1123),
        ("xs[1:] = xs[:n]\nreturn digits(xs)", 556),
        ("v = a[1:]\na[:-1] = v\nreturn digits(a)", 2344),
        ("shift(a)\nreturn digits(a)", 1123),
        ("a[:2], b = xs[1:], 3\nreturn digits(a) + b", 6737),
        // The value comes first, then the slice.
        ("b = Box(xs)\nb.xs[:4] = b.bump()\nreturn digits(b.xs)", -1),
        (
            "b = Box([1, 2, 3, 4])\nb.xs[1:] = b.bump()[1:]\nreturn digits(b.xs)",
            2222,
        ),
        (
            "b = Box([1, 2])\nb.xs[1:] = [i64(b.grow()), 7]\nreturn digits(b.xs)",
            137,
        ),
    ] {
        if want < 0 {
            // The list holds three.
            assert!(run(body).is_err(), "{body}");
        } else {
            assert_eq!(run(body), Ok(want), "{body}");
        }
    }
}

#[test]
fn a_slice_can_be_of_rows_text_and_classes() {
    let source = "from dataclasses import dataclass
from typing import Literal

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: f64

@export
def rows() -> f64:
    m: Array[f64, Literal[3], Literal[2]] = [[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]]
    m[:-1] = m[1:]
    m[2:] = [[7.0, 8.0]]
    m[0][1:] = [9.0]
    return m[0, 0] * 1000.0 + m[0, 1] * 100.0 + m[1, 1] * 10.0 + m[2, 0]

@export
def points() -> f64:
    ps: FixedList[Point, Literal[4]] = [Point(1, 0.5), Point(2, 1.5), Point(3, 2.5)]
    ps[1:] = ps[:2]
    return f64(ps[2].x) * 10.0 + ps[1].y

@export
def words() -> f64:
    text: FrameStr[Literal[8]] = \"abc de\"
    all: Array[str, Literal[3]] = [\"x\", \"yy\", \"zzz\"]
    all[:2] = [text[:3], text[1:]]
    all[1:] = all[:2]
    return f64(len(all[0])) * 100.0 + f64(len(all[1])) * 10.0 + f64(len(all[2]))
";
    let mut host = compile(&[("test", source)], "test");
    assert_eq!(host.f64("rows", &[]), 3967.0);
    assert_eq!(host.f64("points", &[]), 20.5);
    assert_eq!(host.f64("words", &[]), 335.0);
}

#[test]
fn a_window_moves_along() {
    let source = format!(
        "{PRELUDE}
@export
def test() -> f64:
    w = Window([0.0] * 5)
    for i in range(8):
        w.push(f64(i))
    return w.kept[0] * 10.0 + w.kept[4]
"
    );
    let mut host = compile(&[("test", &source)], "test");
    assert_eq!(host.f64("test", &[]), 37.0);
}

#[test]
fn another_length_traps() {
    for body in [
        "a[:n] = xs",
        "a[n:] = xs[:1]",
        "xs[:] = a",
        "xs[:4] = a",
        "a[n:1] = xs[3:]",
    ] {
        let trapped = run(&format!("{body}\nreturn 0"));
        assert!(trapped.is_err(), "{body}: {trapped:?}");
    }
}

#[test]
fn bad_slices_are_refused() {
    for (body, wanted) in [
        ("a[1:3] = [1]", "this slice holds 2, and this has 1"),
        (
            "a[1:3] = []",
            "a slice keeps its length, so this cannot remove what is in it",
        ),
        (
            "a[:n] = [0] * n",
            "how long this is must be known when compiling",
        ),
        ("a[1:3] = [1, 2.5]", "expected `i64`"),
        ("a[:] = a[1:]", "this slice holds 4, and this has 3"),
        ("a[:5] = xs", "this range is out of order or past the end"),
        ("a[1:3] = 0", "expected `Slice[i64]`, found an integer"),
        ("a[1:3] = n", "expected `Slice[i64]`, found `usize`"),
        ("a[1:3] += [1, 2]", "`+=` does not work on a slice"),
        ("s[1:] = a[1:]", "a `Slice` is read-only"),
        ("a[1:][1:] = a[2:]", "a `Slice` is read-only"),
        (
            "r[1:] = a[1:]",
            "`r` is a read-only borrow; declare it `mut[Array[i64, Literal[4]]]`",
        ),
        ("t[1:] = t", "text cannot be changed in place"),
        ("n[1:] = a", "a `usize` cannot be sliced"),
        (
            "bs[1:] = bs[:1]",
            "a `Box` is not Copy, so assign one element at a time",
        ),
        (
            "b = Box([1])\na[b.grow():] = a[2:]",
            "call this first, in its own statement",
        ),
        ("v = a[1:]\na[:-1] = v\ndigits(v)", "`v` still borrows `a`"),
        (
            "b = Box([1])\nv = b.all()\nb.xs[:] = [2]\ndigits(v)",
            "`v` still borrows `b`",
        ),
    ] {
        let body = body.replace('\n', "\n    ");
        let source = format!(
            "{PRELUDE}
def f(a: mut[Row], xs: List, s: Slice[i64], r: Row, t: str, bs: mut[FixedList[Box, Literal[2]]], n: usize) -> None:
    {body}
"
        );
        let found = errors(&source);
        assert!(
            found.len() == 1 && found[0].contains(wanted),
            "{body}\n{found:#?}"
        );
    }
}

/// What a slice borrows is borrowed by what it is assigned to.
#[test]
fn a_slice_of_borrows_keeps_them_lent() {
    let start = "from typing import Literal

def f(out: mut[Array[str, Literal[2]]], s: str) -> usize:
    text: FrameStr[Literal[8]] = \"abc\"
    all: Array[str, Literal[2]] = [\"x\", \"y\"]
";
    for (body, wanted) in [
        (
            "    all[1:] = [text[1:]]\n    text = \"d\"\n    return len(all[1])",
            "`all` still borrows `text`",
        ),
        (
            "    out[1:] = [s]\n    return 0",
            "a caller could not know that `out` now borrows `s`",
        ),
    ] {
        let found = errors(&format!("{start}{body}\n"));
        assert!(
            found.len() == 1 && found[0].contains(wanted),
            "{body}\n{found:#?}"
        );
    }
}
