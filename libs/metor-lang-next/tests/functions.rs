//! `__call__`, and functions as values.

mod common;

use common::{Program, errors, is_marked_right};

const HEAD: &str = "
from math import sin, sqrt

@derive(Copy)
@dataclass
class Vec:
    x: f64
    y: f64

@dataclass
class Big:
    n: i64
    m: i64

class Count:
    n: i64

    def __init__(self) -> None:
        self.n = 0

    def __call__(self: mut[Self], by: i64 = 1) -> i64:
        self.n += by
        return self.n

@dataclass
class Scale(Fn[[f64], f64]):
    by: f64

    def __call__(self, x: f64) -> f64:
        return x * self.by

@dataclass
class Sum(FnMut[[f64], f64]):
    total: f64

    def __call__(self: mut[Self], x: f64) -> f64:
        self.total += x
        return self.total

@dataclass
class Twice[F: Fn[[f64], f64]](Fn[[f64], f64]):
    f: F

    def __call__(self, x: f64) -> f64:
        return self.f(self.f(x))

@dataclass
class Shift(Fn[[Vec], Vec]):
    by: f64

    # Has a copy of its own to change.
    def __call__(self, v: Vec) -> Vec:
        v2 = copy(v)
        v2.x += self.by
        return v2

@dataclass
class Lines:
    xs: Array[f64, Literal[3]]

    def __call__(self) -> Slice[f64]:
        return self.xs[1:]

def double(x: f64) -> f64:
    return x * 2.0

def swap(v: Vec) -> Vec:
    return Vec(v.y, v.x)

def swap_lent(v: ref[Vec]) -> Vec:
    return Vec(v.y, v.x)

def total(b: ref[Big]) -> i64:
    return b.n + b.m

def add(a: f64, b: f64) -> f64:
    return a + b

def six(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> f64:
    return a + 2.0 * b + 3.0 * c + 4.0 * d + 5.0 * e + 6.0 * f

def many(g: Fn[[f64, f64, f64, f64, f64, f64], f64]) -> f64:
    return g(1.0, 2.0, 3.0, 4.0, 5.0, 6.0)

# It has more type parameters than what it calls.
def longest[A, B, C, D, E, R](a: A, b: B, c: C, d: D, e: E, f: Fn[[A, B, C, D, E], R]) -> R:
    return f(a, b, c, d, e)

def pick(a: f64, b: i32, v: Vec, d: bool, e: f64) -> Vec:
    return Vec(v.y, a) if d else Vec(e, e)

def seven() -> i64:
    return 7

def is_big(x: f64) -> bool:
    return x > 100.0

def same[T: Copy](x: T) -> T:
    return x

def first[T: Copy](xs: Slice[T]) -> T:
    return xs[0]

def rest(xs: Slice[f64]) -> Slice[f64]:
    return xs[1:]

def nothing(x: f64) -> None:
    pass

def apply(f: Fn[[f64], f64], x: f64) -> f64:
    return f(x)

def named[F: Fn[[f64], f64]](f: F, x: f64) -> f64:
    return f(x) + f(x)

def again(f: Fn[[f64], f64], x: f64) -> f64:
    return lent(f, lent(f, x))

def lent(f: ref[Fn[[f64], f64]], x: f64) -> f64:
    return f(x)

def feed(f: mut[FnMut[[f64], f64]], n: i32) -> f64:
    y = 0.0
    for i in range(n):
        y = f(1.0)
    return y

def taken(f: FnMut[[f64], f64]) -> f64:
    f(1.0)
    return f(2.0)

def turn(f: Fn[[Vec], Vec], v: Vec) -> f64:
    w = f(v)
    return w.x * 10.0 + w.y + v.x * 100.0

def ask(f: Fn[[Big], i64], b: Big) -> i64:
    return f(b) + f(b) + b.n

def make(f: Fn[[], i64]) -> i64:
    return f()

def call(f: Fn[[f64], None]) -> None:
    f(1.0)

def map[T, R](x: T, f: Fn[[T], R]) -> R:
    return f(x)

def fold[T: Copy, R](xs: Slice[T], start: R, f: Fn[[R, T], R]) -> R:
    y = start
    for x in xs:
        y = f(y, x)
    return y

def compose[A, B, C](x: A, f: Fn[[A], B], g: Fn[[B], C]) -> C:
    return g(f(x))

";

/// Each body, and what it returns.
#[test]
fn values_can_be_called() {
    for (body, expected) in [
        // What has a `__call__`, which can have any parameters.
        (
            "c = Count()\n    c()\n    c(3)\n    return f64(c(by=2))",
            6.0,
        ),
        (
            "cs = [Count(), Count()]\n    cs[1](4)\n    return f64(cs[1]() * 10 + cs[0]())",
            51.0,
        ),
        (
            "t = Twice(Scale(3.0))\n    return t.f(1.0) * 100.0 + t(1.0)",
            309.0,
        ),
        ("return Scale(3.0)(2.0)", 6.0),
        // A function.
        ("return apply(double, 3.0)", 6.0),
        ("f = double\n    return f(3.0) + apply(f, 1.0)", 8.0),
        ("return apply(sin, 0.0) + apply(sqrt, 9.0)", 3.0),
        ("return apply(same, 5.0)", 5.0),
        ("return named(double, 3.0)", 12.0),
        ("return again(double, 3.0)", 12.0),
        ("return again(Scale(3.0), 2.0)", 18.0),
        (
            "s = Scale(3.0)\n    return lent(s, 2.0) + lent(s, 3.0) + lent(double, 1.0)",
            17.0,
        ),
        (
            "return Twice(double)(1.0) + Twice(Twice(double))(1.0)",
            20.0,
        ),
        // One that changes.
        (
            "s = Sum(0.5)\n    y = feed(s, 3)\n    return y * 10.0 + s.total",
            38.5,
        ),
        (
            "return taken(Sum(0.0)) + taken(double) + taken(Scale(5.0))",
            17.0,
        ),
        // What is lent, or copied.
        ("return turn(swap, Vec(1.0, 2.0))", 121.0),
        ("return turn(swap_lent, Vec(1.0, 2.0))", 121.0),
        ("return turn(Shift(5.0), Vec(1.0, 2.0))", 162.0),
        ("return f64(ask(total, Big(1, 2)))", 7.0),
        ("return many(six)", 91.0),
        (
            "return longest(5.0, 1, Vec(1.0, 2.0), True, 3.0, pick).y",
            5.0,
        ),
        ("call(nothing)\n    return f64(make(seven))", 7.0),
        // The types of one argument say what the others are.
        ("return 1.0 if map(200.0, is_big) else 0.0", 1.0),
        ("return map(map(3.0, double), double)", 12.0),
        ("return map(Vec(1.0, 2.0), swap).x", 2.0),
        ("return f64(map(7, same))", 7.0),
        ("return map([4.0, 5.0], first_of)", 4.0),
        ("return fold([1.0, 2.0, 3.0], 0.5, add)", 6.5),
        ("return 1.0 if compose(60.0, double, is_big) else 0.0", 1.0),
        ("xs = [1.0, 2.0, 3.0]\n    return map(xs[1:], first)", 2.0),
        ("return map(x=1.0, f=double)", 2.0),
    ] {
        let source = format!(
            "{HEAD}def first_of(xs: Array[f64, Literal[2]]) -> f64:\n    return xs[0]\n\n\
             def value() -> f64:\n    {body}\n\n\
             def test() -> i64:\n    return i64(value() * 10.0)\n"
        );
        let mut program = Program::new(&source);
        assert_eq!(program.int("test", &[]) as f64, expected * 10.0, "{body}");
    }
}

#[test]
fn mistakes_are_refused() {
    for source in [
        "def f(x: f64) -> f64:\n    return x(1.0)  # ERR a `f64` cannot be called",
        "def f(b: ref[Big]) -> i64:\n    return b.n(1)  # ERR a `i64` cannot be called",
        "def f(b: ref[Big]) -> i64:\n    return b.q(1)  # ERR `Big` has no `q`",
        "def f(b: ref[Big]) -> i64:\n    return b()  # ERR a `Big` cannot be called",
        "def f() -> f64:\n    return apply(swap, 1.0)  # ERR `apply` needs a `Fn[[f64], f64]`, and `swap` is `def swap(v: Vec) -> Vec`",
        "def f() -> f64:\n    return apply(add, 1.0)  # ERR `apply` needs a `Fn[[f64], f64]`, and `add` is `def add(a: f64, b: f64) -> f64`",
        "def f() -> f64:\n    return apply(Big(1, 2), 1.0)  # ERR `apply` needs a `Fn[[f64], f64]`, and `Big` is none",
        "def f() -> f64:\n    return apply(1.0, 1.0)  # ERR `apply` needs a `Fn[[f64], f64]`, and `f64` is none",
        // One that changes itself is no `Fn`.
        "def f() -> f64:\n    return apply(Sum(0.0), 1.0)  # ERR `apply` needs a `Fn[[f64], f64]`",
        "def f(s: ref[Sum]) -> f64:\n    return s(1.0)  # ERR `s` is a read-only borrow",
        "def f(s: ref[Sum]) -> f64:\n    return feed(s, 1)  # ERR `s` is a read-only borrow",
        "def f(g: ref[FnMut[[f64], f64]]) -> f64:\n    return g(1.0)  # ERR `g` is a read-only borrow",
        // It would own what is only lent.
        "def eat(b: Big) -> i64:\n    return b.n\n\ndef f() -> i64:\n    return ask(eat, Big(1, 2))  # ERR `ask` needs a `Fn[[Big], i64]`, and `eat` is `def eat(b: Big) -> i64`",
        "def f() -> f64:\n    return map(1.0, first)  # ERR `map` needs a `Fn[[f64], ",
        // Nothing would say what these results borrow.
        "def view(b: ref[Lines]) -> Slice[f64]:\n    return b.xs[1:]\n\ndef f(b: ref[Lines]) -> f64:\n    return map(copy(b), view)[0]  # ERR what is called here cannot return a `Slice`",
        "def f(b: ref[Lines]) -> f64:\n    return map(b.xs[:], rest)[0]  # ERR what is called here cannot return a `Slice`",
        "def f(g: Fn[[], Slice[f64]]) -> None:  # ERR what is called here cannot return a `Slice`\n    pass",
        "class A(Fn[[], Slice[f64]]):  # ERR what is called here cannot return a `Slice`\n    x: f64",
        // These are ordinary borrows.
        "def f(b: mut[Lines]) -> f64:\n    s = b()\n    b.xs[1] = 9.0  # ERR `s` still borrows `b`\n    return s[0]",
        "def f(b: mut[Lines]) -> f64:\n    g = rest\n    s = g(b.xs)\n    b.xs[1] = 9.0  # ERR `s` still borrows `b.xs`\n    return s[0]",
        "class Keep(FnMut[[Slice[f64]], None]):\n    last: Slice[f64]\n    def __call__(self: mut[Self], x: Slice[f64]) -> None:\n        self.last = x  # ERR a caller could not know that `self` now borrows `x`",
        "def f() -> None:\n    g = same  # ERR nothing here says what `T` is in `same`",
        "def f(g: Fn[f64, f64]) -> None:  # ERR write this as `Fn[[i32, f64], bool]`\n    pass",
        "def f(g: Fn[[ref[Big]], f64]) -> None:  # ERR leave this out\n    pass",
        "def f[T, F: Fn[[T], T]](g: F, x: T) -> None:  # ERR write this for the parameter itself\n    pass",
        "@export\ndef f(g: Fn[[f64], f64]) -> None:  # ERR a generic function cannot be exported\n    pass",
        "class A(Fn[[f64], f64]):  # ERR a `Fn[[f64], f64]` has a `def __call__(self, x0: f64, /) -> f64`\n    x: f64",
        "def f(s: Scale) -> f64:\n    g = s\n    return s(1.0)  # ERR `s` was moved",
        "def f() -> f64:\n    return apply(HEAD, 1.0)  # ERR nothing is named `HEAD`",
        "def f() -> bool:\n    return double == double  # ERR ",
    ] {
        let whole = format!("{HEAD}{source}");
        assert!(
            is_marked_right(HEAD, source),
            "{source}\n{:?}",
            errors(&whole)
        );
    }
}

/// A function as a value takes no memory, and neither does a class without fields.
#[test]
fn nothing_can_be_a_value() {
    let source = "
@derive(Copy)
@dataclass
class Empty:
    pass

    def one(self) -> i64:
        return 1

def ask(e: ref[Empty] | None) -> i64:
    if e is None:
        return 0
    return e.one()

def test(x: f64) -> i64:
    e = Empty()
    es = [Empty(), Empty()]
    i: u32 = 1
    return ask(e) * 100 + ask(None) * 10 + es[i].one() + es[0].one()
";
    let mut program = Program::new(&source.replace("x: f64", ""));
    assert_eq!(program.int("test", &[]), 102);
}
