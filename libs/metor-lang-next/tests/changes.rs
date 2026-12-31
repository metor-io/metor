//! `mut` parameters and `borrow_mut(x)` of anything, and assigning to those as a whole.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@dataclass
class Box:
    n: i32
    small: u8

    def reset(self: mut[Self]) -> None:
        self = Box(0, 1)  # ty: ignore[invalid-assignment]

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

@dataclass
class Reader:
    rest: Slice[i32]

type Shape = Point | Box
type Two = Array[i32, Literal[2]]

def bump(n: mut[i32], by: i32 = 1) -> i32:
    n += by
    return n

def twice(n: mut[i32]) -> None:
    bump(n)
    bump(n)

def add(n: mut[i32], by: i32) -> None:
    n = n + by

def flip(b: mut[bool]) -> None:
    b = not b

def half(x: mut[f64]) -> None:
    x /= 2.0

def small(n: mut[u8]) -> None:
    n += 1

def swap[T](a: mut[T], b: mut[T]) -> None:
    old = copy(a)
    a = copy(b)
    b = old

def replace[T](to: mut[T], new: T) -> T:
    old = copy(to)
    to = new
    return old

def at[T](xs: mut[Array[T, Literal[2]]], i: u32) -> mut[T]:
    return xs[i]

def fresh[T](x: T, new: T) -> T:
    replace(x, new)
    return x

def own_bump(n: i32) -> i32:
    bump(n)
    return n

def small_of(b: mut[Box]) -> mut[u8]:
    return b.small

def first(a: Slice[i32], b: Slice[i32]) -> i32:
    return a[0] * 10 + b[0]

";

#[test]
fn a_mut_can_be_of_anything() {
    let functions: &[(&str, i64)] = &[
        ("bump(n)\nreturn n", 6),
        ("twice(n)\nadd(n, n)\nreturn n", 14),
        ("p = Point(n, 1)\nbump(p.x, 3)\nreturn p.x * 10 + p.y", 81),
        ("xs = [1, 2]\nbump(xs[1])\nreturn xs[0] * 10 + xs[1]", 13),
        ("b = True\nflip(b)\nreturn i32(b)", 0),
        ("x = 5.0\nhalf(x)\nreturn i32(x * 2.0)", 5),
        // The number after it stays what it is.
        (
            "b = Box(n, 255)\nsmall(b.small)\nreturn b.n * 1000 + i32(b.small)",
            5000,
        ),
        (
            "a: u8 = 255\nb: u8 = 7\nsmall(a)\nreturn i32(a) * 10 + i32(b)",
            7,
        ),
        (
            "m: i32 | None = n\nif m is not None:\n    bump(m)\n    return m\nreturn 0",
            6,
        ),
        // As in Python, what is to the left is read first.
        ("return n * 10 + bump(n)", 56),
        ("return bump(n) * 10 + n", 66),
        ("n += bump(n)\nreturn n", 11),
        ("n = n + bump(n) + n\nreturn n", 17),
        ("p = Point(n, bump(n))\nreturn p.x * 10 + p.y", 56),
        ("a, b = n, bump(n)\nreturn a * 10 + b", 56),
        ("return n * 10 + n if bump(n) > 5 else 0", 66),
        ("return i32(n < bump(n) < bump(n) and n == 7)", 1),
        ("i: i32 = 0\nwhile bump(i) < n:\n    pass\nreturn i", 5),
        (
            "t = 0\nfor i in range(3):\n    bump(i, 10)\n    t += i\nreturn t",
            33,
        ),
        (
            "xs = [1, 2]\nt: i32 = 0\nfor x in xs:\n    bump(x)\n    t = t * 10 + x\nreturn t * 100 + xs[0] * 10 + xs[1]",
            2312,
        ),
        // One that has no name can be changed too, though nothing sees it.
        ("return bump(3) + bump(n + 1)", 11),
        // Changing all of it.
        (
            "b = Box(n, 9)\nb.reset()\nreturn b.n * 10 + i32(b.small)",
            1,
        ),
        ("a, b = n, 7\nswap(a, b)\nreturn a * 10 + b", 75),
        (
            "a, b = Box(1, 2), Box(n, 4)\nswap(a, b)\nreturn a.n * 10 + b.n",
            51,
        ),
        (
            "a, b = True, False\nswap(a, b)\nreturn i32(a) * 10 + i32(b)",
            1,
        ),
        (
            "xs, ys = [1, 2], [3, n]\nswap(xs, ys)\nreturn xs[1] * 10 + ys[1]",
            52,
        ),
        (
            "s: Shape = Point(n, 1)\nt: Shape = Box(2, 3)\nswap(s, t)\nmatch s:\n    case Box(k):\n        return k\n    case Point():\n        return 0",
            2,
        ),
        ("old = replace(n, 8)\nreturn old * 10 + n", 58),
        (
            "return fresh(n, 8) * 10 + fresh(Box(1, 1), Box(n, 2)).n",
            85,
        ),
        ("return own_bump(n) * 10 + n", 65),
        // A part that is lent can be any type.
        (
            "xs = [1, 2]\nbump(at(xs, 1))\nreturn at(xs, 0) * 10 + at(xs, 1)",
            13,
        ),
        (
            "bs = [Box(1, 1), Box(2, 2)]\nreplace(at(bs, 0), Box(n, 3))\nreturn bs[0].n * 10 + bs[1].n",
            52,
        ),
        ("b = Box(n, 9)\nsmall(small_of(b))\nreturn i32(b.small)", 10),
        // And one that `borrow` names.
        ("b = borrow_mut(n)\nb += 2\nb = b * 2\nreturn n", 14),
        (
            "xs = [1, 2]\ne = borrow_mut(xs[1])\ne = n\ne = borrow_mut(xs[0])\ne += 7\nreturn xs[0] * 10 + xs[1]",
            85,
        ),
        (
            "b = Box(1, 1)\nc = borrow_mut(b)\nc = Box(n, 2)\nreturn b.n * 10 + i32(b.small)",
            52,
        ),
        (
            "b = Box(1, 1)\nc = borrow_mut(b)\nc = Box(c.n + n, c.small)\nreturn b.n",
            6,
        ),
        (
            "p = Point(1, n)\nq = borrow_mut(p)\nq = Point(q.y, q.x)\nreturn p.x * 10 + p.y",
            51,
        ),
        (
            "a, b = n, 7\nc = borrow_mut(a)\nd = borrow_mut(b)\nc, d = d, c\nreturn a * 10 + b",
            75,
        ),
        // Slices follow the same rules.
        (
            "a, b = [1, 2], [3, 4]\nx, y = a[:], b[:]\nswap(x, y)\nreturn first(x, y)",
            31,
        ),
    ];
    let mut source = HEAD.to_string();
    for (i, (body, _)) in functions.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(start: i32) -> i32:\n    n = start\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in functions.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[5]), *want, "{body}");
    }
}

#[test]
fn bad_changes_are_refused() {
    let sources = [
        // Who can change what.
        "def f(n: ref[i32]) -> None:\n    bump(n)  # ERR `bump` needs `mut[i32]`, but `n` is a read-only borrow",
        "def f(n: ref[i32]) -> None:\n    n = 1  # ERR `n` is a read-only borrow; assign to a new name",
        "def f[T](x: ref[T], y: T) -> None:\n    replace(x, y)  # ERR `replace` needs `mut[T]`, but `x` is a read-only borrow",
        "def f(xs: Slice[i32]) -> None:\n    bump(xs[0])  # ERR `bump` needs `mut[i32]`, but a `Slice` is read-only",
        "def f(n: i64) -> None:\n    m = n\n    bump(m)  # ERR expected `i32`, found `i64`",
        "def f(n: mut[i32]) -> None:\n    n = 0.5  # ERR expected `i32`, found `f64`",
        "def f(a: mut[Box], b: ref[Box]) -> None:\n    a = b  # ERR cannot move out of a borrow",
        "def f[T](a: mut[T], b: mut[T]) -> None:\n    a = b  # ERR cannot move out of a borrow",
        "def f(a: mut[Box]) -> Box:\n    return a  # ERR cannot move out of a borrow",
        // A `for` and a `case` give new names.
        "def f(n: mut[i32]) -> None:\n    for n in range(3):  # ERR `n` stands for something else already; use a new name\n        pass",
        "def f(n: mut[i32], p: Point) -> None:\n    match p:\n        case Point(x=n):  # ERR `n` stands for something else already; use a new name\n            pass",
        "def f(n: mut[i32], xs: Two) -> None:\n    for i, n in enumerate(xs):  # ERR `n` stands for something else already; use a new name\n        pass",
        // Loans.
        "def f() -> i32:\n    n: i32 = 1\n    b = borrow_mut(n)\n    n = 2  # ERR `b` still borrows `n`\n    return b",
        "def f() -> i32:\n    n: i32 = 1\n    b = borrow_mut(n)\n    m = n  # ERR `b` still borrows `n`\n    return b + m",
        "def f() -> None:\n    n: i32 = 1\n    swap(n, n)  # ERR `n` is already borrowed",
        "def f(xs: mut[Two], i: u32) -> None:\n    swap(xs[i], xs[1])  # ERR `xs[..]` is already borrowed",
        "def f(xs: mut[Two]) -> None:\n    swap(xs[0], xs[1])",
        "def f() -> mut[i32]:\n    n: i32 = 1\n    return n  # ERR `n` does not outlive this call",
        "def f(n: i32) -> mut[i32]:\n    return n  # ERR `n` does not outlive this call",
        "def f[T](x: T) -> mut[T]:\n    return x  # ERR `x` does not outlive this call",
        "def f(n: mut[i32]) -> mut[i32]:\n    return n",
        "def f(xs: mut[Two]) -> i32:\n    e = borrow_mut(at(xs, 0))\n    xs[1] = 2  # ERR `e` still borrows `xs`\n    return e",
        "def f(b: mut[Box]) -> i32:\n    c = borrow_mut(b.n)\n    b = Box(1, 2)  # ERR `c` still borrows `b.n`\n    return c",
        "def f(b: mut[Box]) -> i32:\n    c = borrow_mut(b.n)\n    c = 3\n    b = Box(c, 2)\n    return b.n",
        // There has to be something to change.
        "def f(c: bool) -> None:\n    b = Box(1, 2)\n    if c:\n        d = borrow_mut(b)\n    d = Box(3, 4)  # ERR `d` may not have a value here",
        "def f(c: bool) -> None:\n    n: i32 = 1\n    if c:\n        d = borrow_mut(n)\n    d = 4  # ERR `d` may not have a value here",
        "def f() -> None:\n    n: i32\n    bump(n)  # ERR `n` may not have a value here",
        "def f(c: bool) -> None:\n    if c:\n        n: i32 = 1\n    bump(n)  # ERR `n` may not have a value here",
        // What it borrows after it was replaced.
        "def f(r: mut[Reader], xs: Slice[i32]) -> None:\n    r = Reader(xs)  # ERR a caller could not know that `r` now borrows `xs`",
        "def f(r: mut[Reader]) -> None:\n    r = Reader(r.rest[1:])",
        "def f(xs: Slice[i32]) -> i32:\n    ys = [1, 2]\n    r = Reader(xs)\n    replace(r, Reader(ys))\n    ys[0] = 3  # ERR `r` still borrows `ys`\n    return r.rest[0]",
        "def f(xs: Slice[i32]) -> Slice[i32]:\n    ys = [1, 2]\n    x, y = xs, ys[:]\n    swap(x, y)\n    return x  # ERR `ys` does not outlive this call",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 1\n        self = C()  # ERR `self` is what this makes; assign to its fields",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        bump(self.n)  # ERR `self.n` is not set yet\n        self.n = 1",
    ];
    let wrong = sources
        .iter()
        .filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}
