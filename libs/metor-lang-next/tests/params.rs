//! How functions take arguments: `x: T` has a value of its own, `x: ref[T]` only
//! reads the caller's, and `x: mut[T]` changes that.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

    def moved(self: Self, by: i32) -> Point:
        self = Point(self.x + by, self.y)  # ty: ignore[invalid-assignment]
        return self

    def add(self: mut[Self], other: Point) -> None:
        self.x += other.x
        self.x += other.x

@dataclass
class Box:
    n: i32

    def finish(self: Self) -> i32:
        self.n += 100
        return self.n

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

    def read(self) -> i32:
        return self.n

@dataclass
class Reader:
    rest: Slice[i32]

type Four = Array[i32, Literal[4]]

def move(p: mut[Point]) -> i32:
    p.x += 1
    return p.x

def clamp(n: i32) -> i32:
    if n > 100:
        n = 100
    return n

def count_down(n: i32) -> i32:
    steps = 0
    while n > 0:
        n -= 1
        steps += 1
    return i32(steps)

def swapped(p: Point) -> Point:
    p = Point(p.y, p.x)
    return p

def before(p: Point, n: i32) -> i32:
    return p.x * 10 + n

def reversed(xs: Four) -> Four:
    xs = [xs[3], xs[2], xs[1], xs[0]]
    return xs

def grown(b: Box, by: i32) -> Box:
    b.n += by
    return b

def renewed(b: Box, n: i32) -> Box:
    old = b.n
    b = Box(n)
    b.n += old
    return b

def reused(b: Box) -> i32:
    n = b.finish()
    b = Box(n + 1)
    return b.finish()

def total(b: ref[Box], c: ref[Box]) -> i32:
    return b.n * 10 + c.n

def or_else(p: Point | None, x: i32) -> i32:
    if p is None:
        p = Point(x, 0)
    return p.x

def unbox(b: Box | None) -> i32:
    if b is None:
        return -1
    b.n += 1
    return b.finish()

def next_or(n: i32 | None = None) -> i32:
    if n is None:
        n = 7
    n += 1
    return n

def peek(b: ref[Box] | None) -> i32:
    return -1 if b is None else b.n

def tail(xs: ref[Four]) -> Slice[i32]:
    return xs[1:]

def first(xs: Slice[i32]) -> i32:
    xs = xs[1:]
    return xs[0]

def fill[T](xs: Array[T, Literal[2]], x: T) -> Array[T, Literal[2]]:
    xs[0] = x
    return xs

def id[T](x: T) -> T:
    return x

def twice[T](x: T) -> T:
    return id(id(x))

def other[T](x: T, y: T) -> T:
    x = y
    return x

def bump(n: mut[i32]) -> i32:
    n += 1
    return n

def lent(n: i32) -> i32:
    return bump(n) * 10 + n

";

#[test]
fn a_parameter_is_a_value() {
    let functions: &[(&str, i64)] = &[
        // Assigning to one does nothing to the caller's.
        ("m = 500\nreturn clamp(m) + m", 600),
        ("return count_down(n) * 10 + n", 55),
        ("return lent(n) * 10 + n", 665),
        (
            "p = Point(n, 7)\nq = swapped(p)\nreturn q.x * 1000 + q.y * 100 + p.x * 10 + p.y",
            7557,
        ),
        ("p = Point(n, 7)\nq = p.moved(2)\nreturn q.x * 10 + p.x", 75),
        (
            "xs: Four = [1, 2, 3, n]\nys = reversed(xs)\nreturn ys[0] * 10 + xs[0]",
            51,
        ),
        (
            "p = Point(1, 2)\nq = twice(p)\nq.x = 9\nreturn q.x * 10 + p.x",
            91,
        ),
        (
            "p, q = Point(1, 2), Point(n, 6)\nr = other(p, q)\nreturn r.x * 100 + p.x * 10 + q.x",
            515,
        ),
        (
            "xs = [1, 2]\nys = fill(xs, n)\nreturn ys[0] * 100 + xs[0] * 10 + ys[1]",
            512,
        ),
        (
            "bs = fill([Box(1), Box(2)], Box(n))\nreturn bs[0].n * 10 + bs[1].n",
            52,
        ),
        // It is what it was when it was passed.
        ("p = Point(1, 0)\nreturn before(p, move(p))", 12),
        ("p = Point(n, 0)\np.add(p)\nreturn p.x", 15),
        (
            "p: Point | None = Point(n, 0)\nreturn or_else(p, 1) if p is not None else 0",
            5,
        ),
        // What is not `Copy` is moved, and can be changed and made again.
        ("return grown(Box(n), 2).n", 7),
        (
            "b = Box(n)\nb = grown(b, 1)\nb = grown(b, 1)\nreturn b.n",
            7,
        ),
        ("return renewed(Box(n), 40).n", 45),
        ("return reused(Box(n))", 206),
        ("return twice(Box(n)).n + other(Box(1), Box(n)).n", 10),
        // Optionals.
        ("return or_else(None, n) * 10 + or_else(Point(3, 4), n)", 53),
        ("b = Box(n)\nreturn unbox(b) * 10 + unbox(None)", 1059),
        ("return next_or() * 10 + next_or(n)", 86),
        (
            "m: i32 | None = n\nk = next_or(m)\nreturn k * 10 + (0 if m is None else m)",
            65,
        ),
        (
            "b: Box | None = Box(n)\nreturn peek(b) * 100 + peek(None) + peek(Box(3)) + peek(b)",
            507,
        ),
        // One that is `ref` stays where it is.
        ("b = Box(n)\nreturn total(b, b) + b.read()", 60),
        (
            "xs: Four = [1, n, 3, 4]\nys = tail(xs)\nreturn ys[0] * 10 + first(ys)",
            53,
        ),
    ];
    let mut source = HEAD.to_string();
    for (i, (body, _)) in functions.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in functions.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[5]), *want, "{body}");
    }
}

#[test]
fn bad_uses_are_refused() {
    let sources = [
        "def f() -> i32:\n    b = Box(1)\n    grown(b, 1)\n    return b.n  # ERR `grown` took ownership of `b`; declare it a `ref[..]` there to only read it, or pass `copy(b)`",
        "def f(b: ref[Box]) -> Box:\n    return grown(b, 1)  # ERR cannot move out of a borrow",
        "def f(b: mut[Box]) -> Box:\n    return grown(b, 1)  # ERR cannot move out of a borrow",
        "def f(b: Box) -> i32:\n    b.finish()\n    return b.n  # ERR `finish` took ownership of `b`",
        "def f(b: Box | None) -> i32:\n    unbox(b)\n    return unbox(b)  # ERR `unbox` took ownership of `b`",
        "def f(b: ref[Box]) -> None:\n    b.n = 1  # ERR `b` is a read-only borrow; declare it `mut[Box]`",
        "def f(b: ref[Box]) -> None:\n    b = Box(1)  # ERR `b` is a read-only borrow; assign to a new name",
        // In Python these would change what the caller has.
        "def f(p: Point) -> None:\n    p.x = 1  # ERR `p` is a copy, so this would not change what the caller has; declare it `mut[Point]`, or change a `copy(p)`",
        "def f(p: Point) -> None:\n    move(p)  # ERR `p` is a copy",
        "def f(p: Point | None) -> None:\n    if p is not None:\n        p.x = 1  # ERR `p` is a copy, so this would not change what the caller has; declare it `mut[Point]`",
        "def f(xs: Four) -> None:\n    xs[0] = 1  # ERR `xs` is a copy",
        "def f(xs: Four) -> None:\n    b = borrow_mut(xs)  # ERR `xs` is a copy",
        "@derive(Copy)\n@dataclass\nclass C:\n    n: i32\n    def go(self: Self) -> None:\n        self.n = 1  # ERR declare it `mut[Self]`",
        // This one is the function's own.
        "def f(p: Point) -> i32:\n    p = Point(1, 2)\n    p.x = 1\n    return move(p)",
        "def f(p: Point) -> i32:\n    q = copy(p)\n    q.x = 1\n    return move(q)",
        "def f(p: Point, c: bool) -> None:\n    if c:\n        p = Point(1, 2)\n    p.x = 1  # ERR `p` is a copy",
        // Loans.
        "def f(xs: Four) -> Slice[i32]:\n    return tail(xs)  # ERR `xs` does not outlive this call",
        "def f(xs: ref[Four]) -> Slice[i32]:\n    return tail(xs)",
        "def f() -> i32:\n    xs: Four = [1, 2, 3, 4]\n    ys = tail(xs)\n    xs[0] = 3  # ERR `ys` still borrows `xs`\n    return ys[0]",
        "def g(p: ref[Point], n: i32) -> i32:\n    return p.x + n\ndef f() -> i32:\n    p = Point(1, 2)\n    return g(p, move(p))  # ERR `p` is already borrowed",
        "def f(xs: Slice[i32]) -> Slice[i32]:\n    ys = [1, 2]\n    xs = ys\n    return xs  # ERR `ys` does not outlive this call",
        "def f(r: Reader, xs: Slice[i32]) -> Reader:\n    r.rest = xs\n    return r",
        "def f(r: Reader) -> Reader:\n    ys = [1, 2]\n    r = Reader(ys)\n    return r  # ERR `ys` does not outlive this call",
        "def f(r: Reader) -> Reader:\n    ys = [1, 2]\n    r.rest = ys\n    return r  # ERR `ys` does not outlive this call",
        "def f(r: Reader) -> i32:\n    ys = [1, 2]\n    r.rest = ys\n    ys[0] = 2  # ERR `r` still borrows `ys`\n    return r.rest[0]",
        "def f(r: Reader, xs: Slice[i32]) -> i32:\n    ys = [1, 2]\n    r = Reader(ys)\n    r = Reader(xs)\n    ys[0] = 2\n    return r.rest[0]",
        "def f(n: i32 | None) -> i32:\n    if n is None:\n        return 0\n    while True:\n        n += 1  # ERR `+` does not work on `i32 | None`\n        n = None",
        // How it is written.
        "def f(b: own[Box]) -> None:  # ERR leave out the `own`\n    pass",
        "def f(xs: ref[Slice[i32]]) -> None:  # ERR a `Slice` is always a read-only borrow\n    pass",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    def go(self: C) -> None:  # ERR `self` is a `mut[Self]`, a `Self`, or has no type\n        pass",
    ];
    let wrong = sources
        .iter()
        .filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}
