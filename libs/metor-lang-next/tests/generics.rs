//! Functions that are generic over types.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@dataclass
class Item:
    n: i32

    def same[T](self, x: T) -> T:
        return x

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

@dataclass
class Count:
    n: i32

    def next(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

type Two = Array[i32, Literal[2]]

def last[T: Copy](xs: Slice[T], otherwise: T) -> T:
    if len(xs) == 0:
        return otherwise
    return xs[-1]

def id[T](x: T) -> T:
    return x

def pick[T](a: ref[T], b: ref[T], first: bool) -> T:
    return copy(a) if first else copy(b)

def found[T](x: ref[T] | None, otherwise: ref[T]) -> T:
    if x is None:
        return copy(otherwise)
    return copy(x)

def swap[A, B](pair: tuple[A, B]) -> tuple[B, A]:
    a, b = pair
    return (b, a)

def put[T](xs: mut[Array[T, Literal[2]]], i: u32, x: T) -> u32:
    xs[i] = x
    return len(xs)

def tail[T](xs: Slice[T]) -> Slice[T]:
    return xs[1:]

def rows[T](xs: ref[Array[T, Literal[2]]]) -> Slice[T]:
    return xs

def sum[T: (i32, i64, f32, f64)](xs: Slice[T], start: T) -> T:
    all = start
    for x in xs:
        all += x
    return all

def scale[T: (f32, f64)](x: T) -> T:
    return x * 0.1 - 1

def sign[T: (i8, i32, f64)](x: T) -> T:
    if x < 0:
        return -1
    return 1 if x > 0 else 0

def count[T](xs: Slice[T]) -> i32:
    n: i32 = 0
    for x in xs:
        y = borrow_none(x)
        n += y
    return n

def borrow_none[T](x: ref[T]) -> i32:
    return 1

def nothing[T]() -> T | None:
    return None

def digits(xs: Slice[i32]) -> i32:
    n: i32 = 0
    for x in xs:
        n = n * 10 + x
    return n

";

#[test]
fn one_function_works_on_every_type() {
    let functions: &[(&str, i64)] = &[
        ("return last([1, 2, n], 7)", 5),
        ("return last([1, 2, n][:0], 7)", 7),
        ("return last([Point(1, 2), Point(3, n)], Point(0, 0)).y", 5),
        ("return i32(last([0.5, 2.5], 1.0) * 2.0)", 5),
        (
            "xs = [1, 2, 3]\nreturn digits(last([xs[:1], xs[1:]], xs))",
            23,
        ),
        ("return id(n) + id(Item(3)).n + i32(id(True))", 9),
        ("return pick(Item(1), Item(n), False).n", 5),
        (
            "return pick(n, 1, True) * 10 + pick([1, 2], [3, 4], False)[1]",
            54,
        ),
        (
            "x: Item | None = Item(4) if n > 5 else None\nreturn found(x, Item(n)).n",
            5,
        ),
        ("return found(None, n) * 10 + found(n, 1)", 55),
        ("a, b = swap((n, Item(30)))\nreturn a.n + b", 35),
        (
            "xs = [1, 2]\nk = put(xs, 1, n)\nreturn digits(xs) * 10 + i32(k)",
            152,
        ),
        (
            "xs = [Item(1), Item(2)]\nput(xs, 0, Item(n))\nreturn xs[0].n * 10 + xs[1].n",
            52,
        ),
        (
            "return digits(tail([1, 2, n])) + tail([Item(1), Item(n)])[0].n",
            30,
        ),
        (
            "return sum([1, 2, n], 10) + i32(sum([0.5, 0.25], 0.25))  # ty: ignore[unsupported-operator]",
            19,
        ),
        ("return i32(sum([i64(4294967296), 1], 0) - 4294967296)", 1),
        // Each rounds the literal for itself.
        (
            "return i32(scale(f32(1.0)) == f32(1.0) * 0.1 - 1.0) + i32(scale(1.0) == 0.1 - 1.0) * 10",
            11,
        ),
        (
            "return sign(n) * 100 + i32(sign(i8(-3))) * 10 + i32(sign(-0.5))",
            89,
        ),
        (
            "return count([1, 2, 3]) + count([Item(1)]) + count([[1, 2], [3, 4]])",
            6,
        ),
        (
            "x: i32 | None = nothing()\ny: Item | None = nothing()\nreturn i32(x is None) + i32(y is None)",
            2,
        ),
        ("return Item(1).same(n) + Item(1).same(Point(1, 2)).y", 7),
        // Each argument runs once, and in order.
        (
            "c = Count(0)\nx = id(id(pick(c.next(), c.next(), False)))\nreturn x * 10 + c.n",
            22,
        ),
        ("x: f32 = scale(1)\nreturn i32(x * -10.0)", 9),
        // The first is one, whatever the literal beside it could be.
        (
            "big = pick(1, i64(4294967296), False)\nreturn i32(big // 4294967296)",
            1,
        ),
        ("small: u8 = pick(1, 255, False)\nreturn i32(small + 1)", 0),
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

fn check_all(sources: &[&str]) {
    let wrong = sources
        .iter()
        .filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

/// A body can use only what the bounds promise, whoever calls it.
#[test]
fn a_body_is_checked_by_itself() {
    check_all(&[
        "def f[T](x: ref[T]) -> T:\n    return x + x  # ERR `+` does not work on `T`",
        "def f[T](x: ref[T]) -> T:\n    return x  # ERR cannot move out of a borrow",
        "def f[T](x: T) -> tuple[T, T]:\n    return (x, x)  # ERR `x` was already moved",
        "def f[T](x: ref[T]) -> bool:\n    return x == x  # ERR `T` values cannot be compared this way",
        "def f[T](x: ref[T]) -> i32:\n    return x.n  # ERR `T` has no `n`",
        "def f[T](x: ref[T]) -> i32:\n    return x  # ERR expected `i32`, found `T`",
        "def f[T, U](x: T) -> U:\n    return x  # ERR expected `U`, found `T`",
        "def f[T](x: ref[T]) -> T:\n    return 0  # ERR expected `T`, found an integer",
        // What one of the numbers cannot do.
        "def f[T: (f32, f64)](x: T) -> f64:\n    return x  # ERR expected `f64`, found `T`",
        "def f[T: (u8, i32)](x: T) -> T:\n    return x + 300  # ERR 300 does not fit `T`",
        "def f[T: (u8, i32)](x: T) -> T:\n    return -x  # ERR `-` does not work on `T`",
        "def f[T: (i32, f64)](x: T) -> T:\n    return x / x  # ERR `/` is for floats; use `//` to divide integers",
        "def f[T: (i32, f64)](x: T) -> T:\n    return x & x  # ERR `&` does not work on `T`",
        "def f[T: (i32, f64)](x: T) -> T:\n    return ~x  # ERR `~` does not work on `T`",
        "def f[T: (i32, f64)](x: T) -> T:\n    return x + 0.5  # ERR `+` does not work on `T` and `f64`",
        "def f[T: (i32, i64)](x: T) -> T:\n    return x // 0  # ERR this divides by zero",
        // The parameters themselves.
        "def f[T, T](x: ref[T]) -> None:  # ERR `T` is declared twice\n    pass",
        "def f[T: f64](x: ref[T]) -> None:  # ERR a type parameter is a `T`, a `T: Copy`, a `T: Eq`, a `T: P` for a protocol `P`, more of these as in `T: P & Copy`, or lists numbers\n    pass",
        "def f[T: (i32, Item)](x: T) -> None:  # ERR a type parameter can only list numbers\n    pass",
        "def f[T: (i32, i64)](x: T = 0) -> None:  # ERR a type parameter cannot be in what has a default yet\n    pass",
        "@export\ndef f[T](x: ref[T]) -> None:  # ERR a generic function cannot be exported\n    pass",
        "class A:\n    n: i32\n    def __init__[T](self, x: ref[T]) -> None:  # ERR `__init__` cannot be generic\n        self.n = 0",
        "def f(x: ref[T]) -> None:  # ERR no type is named `T`\n    pass",
    ]);
}

#[test]
fn bad_calls_are_refused() {
    check_all(&[
        "def f() -> None:\n    x = nothing()  # ERR nothing here says what `T` is in `nothing`",
        "def f() -> None:\n    id(nothing())  # ERR nothing here says what `T` is in `nothing`",
        "def f(a: i32, b: i64) -> None:\n    pick(a, b, True)  # ERR expected `i32`, found `i64`",
        "def f(a: i32) -> None:\n    tail(a)  # ERR expected `Slice[_]`, found `i32`",
        "def f(xs: Slice[Item]) -> None:\n    last(xs, Item(1))  # ERR `last` needs a `T` that is Copy, and `Item` is not",
        "def f(xs: Slice[bool]) -> None:\n    sum(xs, True)  # ERR `sum` works on `i32` or `i64` or `f32` or `f64`, not on `bool`",
        "def f(x: i32 | None) -> None:\n    pick(x, x, True)  # ERR `pick` cannot have an optional for `T` yet, and this is a `i32 | None`",
        "def f() -> None:\n    tail()  # ERR `xs` is missing",
        "def f() -> f32:\n    return scale(i32(1))  # ERR expected `f32`, found `i32`",
        "def f() -> i32:\n    return scale(1)  # ERR `scale` works on `f32` or `f64`, not on `i32`",
        "def f[T](x: T) -> T:\n    return last([x], x)  # ERR `last` needs a `T` that is Copy, and `T` is not",
        "def f() -> None:\n    id(None)  # ERR `id` needs a type for `T`, not `None`",
        "class Raw:\n    n: i32\ndef f(x: ref[Raw], y: ref[Raw]) -> None:\n    pick(x, y, True)  # ERR `pick` cannot work on a `Raw`, because only a host can make one",
    ]);
}

/// What a call can borrow depends on the types that a function declares, in which
/// a `T` is a `T`.
#[test]
fn loans_go_through_a_type_parameter() {
    check_all(&[
        // A `T` comes from another, and is no part of what they are in.
        "def f(a: mut[Two]) -> i32:\n    x = last(a, 0)\n    a[0] = 1\n    return x",
        "def f(a: mut[Array[Two, Literal[2]]]) -> i32:\n    x = last(a, [0, 0])\n    a[0, 0] = 1\n    return x[0]",
        // Unless it borrows something itself.
        "def f(a: mut[Two]) -> u32:\n    v = id(a[:])\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Two], b: Two) -> u32:\n    v = pick(a[:], b[:], True)\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f() -> Slice[i32]:\n    a = [1, 2]\n    return id(a[:])  # ERR `a` does not outlive this call",
        "def f(a: Slice[i32]) -> Slice[i32]:\n    return id(a[1:])",
        // A slice of them borrows the argument.
        "def f(a: mut[Two]) -> u32:\n    v = tail(a)\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Two]) -> u32:\n    v = rows(a)\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        // What takes one borrows what that did.
        "def f(a: mut[Two], b: Slice[i32]) -> u32:\n    vs = [b, b]\n    put(vs, 0, a)\n    a[0] = 1  # ERR `vs` still borrows `a`\n    return len(vs[0])",
        "def f(b: Slice[i32]) -> Slice[i32]:\n    a = [1, 2]\n    vs = [b, b]\n    put(vs, 0, a)\n    return vs[1]  # ERR `a` does not outlive this call",
        "def f(b: Slice[i32]) -> u32:\n    a = [1, 2]\n    vs = [b, b]\n    put(vs, 0, a)\n    return len(vs[1])",
        "def f(vs: mut[Array[Slice[i32], Literal[2]]], a: Slice[i32]) -> None:\n    put(vs, 0, a)  # ERR a caller could not know that `vs` now borrows `a`",
        "def f(a: mut[Two]) -> i32:\n    xs = [1, 2]\n    put(xs, 0, a[1])\n    a[0] = 1\n    return xs[0]",
        // In a body, a `T` can go wherever there is one.
        "def f[T](xs: mut[Array[T, Literal[2]]], x: T) -> None:\n    put(xs, 0, x)",
        "def f[T](xs: mut[Array[T, Literal[2]]], x: T) -> None:\n    b = borrow_mut(xs)\n    b[0] = x",
        "def f[T: Copy](xs: mut[Array[T, Literal[2]]], ys: Slice[T]) -> None:\n    xs[0] = ys[0]",
        "def f[T](x: T) -> T:\n    a = [id(x)]\n    v: Slice[T] = a\n    return copy(v[0])",
        "def f[T](out: mut[Array[Slice[T], Literal[2]]], xs: Slice[T]) -> None:\n    out[0] = xs  # ERR a caller could not know that `out` now borrows `xs`",
        "def f[T](x: T) -> Slice[T]:\n    a = [x]\n    return a  # ERR `a` does not outlive this call",
        "def f[T](x: T) -> Slice[T]:\n    a = [x]\n    return tail(a)  # ERR `a` does not outlive this call",
        "def f[T](xs: mut[Array[T, Literal[2]]], x: T) -> u32:\n    v = tail(xs)\n    xs[0] = x  # ERR `v` still borrows `xs`\n    return len(v)",
    ]);
}

#[test]
fn endless_instances_are_refused() {
    check_all(&[
        "def f[T](x: ref[T], n: i32) -> i32:  # ERR `f` calls itself with ever larger types\n    return 0 if n == 0 else f((copy(x), copy(x)), n - 1)\ndef g() -> i32:\n    return f(1, 3)",
        "def f[T](x: Slice[T], n: i32) -> i32:  # ERR `f` calls itself with ever larger types\n    return 0 if n == 0 else g([x], n - 1)\ndef g[U](x: Slice[U], n: i32) -> i32:  # ERR `g` calls itself with ever larger types\n    return f(x, n)",
        // These come back to the same types.
        "def f[A, B](a: ref[A], b: ref[B], n: i32) -> i32:\n    return 0 if n == 0 else f(b, a, n - 1)\ndef g() -> i32:\n    return f(1, True, 3)",
        "def f[T](x: ref[T], n: i32) -> i32:\n    return 0 if n == 0 else f(True, n - 1) + count([copy(x)])\ndef g() -> i32:\n    return f(Item(1), 3)",
    ]);
}

/// What is wrong with only some of the types is reported where it is called.
#[test]
fn an_instance_can_need_too_much_stack() {
    check_all(&[
        "type Big = Array[i64, Literal[8000]]\ndef two[T](x: ref[T]) -> i32:\n    a = [copy(x), copy(x)]\n    return 1\ndef f(x: Big) -> i32:\n    two(1)\n    return two(x)  # ERR `two[Array[i64, Literal[8000]]]` needs 125 KiB of stack",
    ]);
}
