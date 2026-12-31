//! Wrappers, which are classes with an `__apply__`.

mod common;

use common::{Program, is_marked_right};
use metor_lang_next::Compiler;

const HEAD: &str = "
from math import sqrt

@derive(Copy)
@dataclass
class Imu:
    rate: Array[f64, Literal[3]]
    count: i64
    limit: f64 | None

    def twice(self) -> i64:
        return self.count * 2

    def plus(self, x: i64, y: i64) -> i64:
        return self.count + x * y

    def __add__(self, o: i64) -> i64:
        return self.count + o

    def __neg__(self) -> i64:
        return -self.count

    def bump(self: mut[Self]) -> None:
        self.count += 1

@derive(Copy)
@dataclass
class Checked[T]:
    value: T
    ok: bool

    @overload
    def __apply__[R](self, f: Fn[[T], R]) -> Checked[R]:
        return Checked(f(self.value), self.ok)

    @overload
    def __apply__[U, R](self, f: Fn[[T, U], R], other: Checked[U]) -> Checked[R]:
        return Checked(f(self.value, other.value), self.ok and other.ok)

    def or_else(self, other: T) -> T:
        return copy(self.value) if self.ok else other

# Has nothing for two values.
@dataclass
class Stamped:
    value: f64
    at: i64

    def __apply__(self, f: Fn[[f64], f64]) -> Stamped:
        return Stamped(f(self.value), self.at)

@dataclass
class Count:
    n: i64

    def next(self: mut[Self], by: i64) -> i64:
        self.n = self.n * 10 + by
        return self.n

@dataclass
class Big:
    n: i64

def double(x: i64) -> i64:
    return x * 2

def clamp(x: i64, low: i64, high: i64 = 5) -> i64:
    return low if x < low else high if x > high else x

def four(a: i64, b: i64, c: i64, d: i64) -> i64:
    return a * 1000 + b * 100 + c * 10 + d

def last(xs: Array[i64, Literal[3]], x: i64) -> i64:
    return xs[2] * x

def big(x: i64, b: Big) -> i64:
    return x + b.n

def same[T](x: T) -> T:
    return x

def larger[T: (i64, f64)](a: T, b: T) -> T:
    return a if a > b else b

@overload
def kind(x: i64) -> i64:
    return 1

@overload
def kind(x: f64) -> i64:
    return 2

def ok_of(x: Checked[i64]) -> i64:
    return 1 if x.ok else 0

def shifted[T: (i64, f64)](x: Checked[T], by: T) -> Checked[T]:
    return x + by

X: Checked[i64] = Checked(1, True) + 2

def of_default(x: Checked[i64] = Checked(1, True) * 3) -> i64:
    return x.value

def first(xs: Slice[i64], x: i64) -> i64:
    return xs[0] + x

def maybe(x: i64, y: i64 | None) -> i64:
    return x if y is None else x + y

@dataclass
class Pair[T: (i64, f64)]:
    x: Checked[T]

    def up[U: (i64, f64)](self, by: T, u: U) -> Checked[T]:
        v = larger(Checked(u, True), u)
        return self.x * by + self.x

def imu() -> Checked[Imu]:
    return Checked(Imu([1.0, 2.0, 3.0], 7, None), True)

def one(x: i64) -> Checked[i64]:
    return Checked(x, True)

def bad(x: i64) -> Checked[i64]:
    return Checked(x, False)

";

#[test]
fn what_works_on_the_inside_works() {
    for (body, expected) in [
        // Operators, with a value on either side or on both.
        ("return (one(3) + 4).value", 7),
        ("return (10 - one(3)).value", 7),
        ("return (one(3) * one(4)).value", 12),
        ("x = one(3)\n    return (x * x - x).value", 6),
        ("return (-one(3)).value + (~one(3)).value", -7),
        ("x = one(3)\n    x += 4\n    x *= x\n    return x.value", 49),
        ("return 1 if (one(3) + bad(4)).ok else 0", 0),
        ("n = 5\n    return ((one(3) + n) * n - 1).value", 39),
        ("return 1 if (one(3) < 4).value else 0", 1),
        ("return 1 if (one(3) >= one(4)).value else 0", 0),
        ("return 1 if (one(3) == 3).value else 0", 1),
        ("return 1 if (1 < one(3) < 3).value else 0", 0),
        // Fields, indices, and methods.
        ("return imu().count.value", 7),
        ("return i64(imu().rate[1].value)", 2),
        (
            "i: u32 = 2\n    x = imu()\n    return i64(x.rate[i].value)",
            3,
        ),
        ("return imu().twice().value", 14),
        ("n = 3\n    return imu().plus(n, one(2)).value", 13),
        ("return imu().plus(one(2), one(3)).value", 13),
        ("return (imu() + 1).value + (-imu()).value", 1),
        ("return i64(len(imu().rate).value)", 3),
        // Functions.
        ("return double(one(4)).value", 8),
        ("return i64(sqrt(Checked(16.0, True)).value)", 4),
        ("return clamp(one(9), 1).value", 5),
        ("return clamp(9, high=one(7), low=1).value", 7),
        ("return clamp(one(9), one(1), one(8)).value", 8),
        ("return four(one(1), 2, one(3), one(4)).value", 1234),
        ("return four(one(1), one(2), one(3), one(4)).value", 1234),
        (
            "return 1 if four(one(1), one(2), one(3), bad(4)).ok else 0",
            0,
        ),
        (
            "xs = [1, 2, 3]\n    return last(xs, one(4)).value + xs[0]",
            13,
        ),
        (
            "return larger(one(3), 4).value + larger(5, one(4)).value",
            9,
        ),
        (
            "return kind(one(3)).value * 10 + kind(Checked(1.0, True)).value",
            12,
        ),
        ("return i64(one(3)).value + i64(f64(one(3)).value)", 6),
        // What takes the wrapper gets it.
        ("return ok_of(one(3)) + same(one(4)).value", 5),
        ("return one(3).or_else(5) + bad(3).or_else(5)", 8),
        ("return 1 if one(3).ok else 0", 1),
        ("x = Checked(one(3), True)\n    return x.value.value", 3),
        // One in another.
        (
            "x = Checked(one(3), True)\n    return (x + 4).value.value",
            7,
        ),
        (
            "n = 4\n    x = Checked(one(3), True)\n    return double(x * n + x).value.value",
            30,
        ),
        (
            "x = Checked(one(3), True)\n    return four(x, one(2), 3, x).value.value",
            3233,
        ),
        (
            "x = Checked(one(3), True)\n    return i64(f64(x).value.value) + kind(x).value.value",
            4,
        ),
        (
            "x = Checked(imu(), True)\n    return x.plus(one(2), 3).value.value + x.count.value.value",
            20,
        ),
        (
            "x = Checked(Checked(one(3), True), True)\n    return double(x).value.value.value + (x + x).value.value.value",
            12,
        ),
        // In generic code.
        (
            "return shifted(one(3), 4).value + i64(shifted(Checked(1.0, True), 2.0).value)",
            10,
        ),
        (
            "return Pair(one(3)).up(4, 1.0).value + i64(Pair(Checked(1.5, True)).up(2.0, 3).value)",
            19,
        ),
        ("return X.value * 10 + of_default()", 33),
        (
            "xs = [5, 6]\n    y = first(xs[1:], one(1))\n    xs[1] = 9\n    return y.value + first(xs, one(1)).value",
            13,
        ),
        (
            "return maybe(one(3), None).value + maybe(one(3), one(4)).value + maybe(1, one(2)).value",
            13,
        ),
        (
            "x = one(3)\n    match x + 1:\n        case Checked(value=v):\n            return v",
            4,
        ),
        (
            "return i64((Checked([1.0, 2.0], True) * [2.0, 3.0])[1].value)",
            6,
        ),
        // Without a type parameter.
        (
            "x = Stamped(9.0, 4)\n    y = sqrt(x) + 1.0\n    return i64(y.value) * 10 + y.at",
            44,
        ),
        // Literals become what is inside.
        ("x = Checked(1.5, True)\n    return i64((x * 2).value)", 3),
        (
            "x = Checked(1, True)\n    y: u8 = 4\n    return i64((x + y).value)",
            5,
        ),
        // Called by its name.
        ("return one(3).__apply__(double).value", 6),
        ("return one(3).__apply__(larger, one(8)).value", 8),
        // All runs once, from left to right.
        (
            "c = Count(0)\n    x = four(c.next(1), one(c.next(2)), 3, 4).value\n    return x * 1000 + c.n",
            2_234_012,
        ),
        (
            "c = Count(0)\n    x = four(one(c.next(1)), c.next(2), c.next(3), 4).value\n    return x + c.n",
            1000 + 1200 + 1230 + 4 + 123,
        ),
        (
            "c = Count(0)\n    x = (one(c.next(1)) - c.next(2)).value\n    return x",
            -11,
        ),
        (
            "c = Count(0)\n    x = (c.next(1) - one(c.next(2))).value\n    return x",
            -11,
        ),
    ] {
        let mut program = Program::new(&format!("{HEAD}def test() -> i64:\n    {body}\n"));
        assert_eq!(program.int("test", &[]), expected, "{body}");
    }
}

/// A signal and a wrapper do not get in the way of each other.
#[test]
fn signals_can_use_wrappers() {
    let source = format!(
        "{HEAD}
def total(x: Signal[Checked[i64]], by: i64) -> Signal[Checked[i64]]:
    y = keep(one(1) + by)
    y += x * by
    return y

def test() -> i64:
    s = start(total, 10)
    s(one(2))
    return s(one(3)).value
"
    );
    assert_eq!(Program::new(&source).int("test", &[]), 61);
}

#[test]
fn mistakes_are_refused() {
    let mut wrong = 0;
    for source in [
        "def f() -> None:\n    x = Stamped(1.0, 2) + Stamped(1.0, 2)  # ERR `Stamped` has no `__apply__` for two values, so `+` does not work on two of them",
        "def f() -> None:\n    x = Checked(1.0, True) + Stamped(1.0, 2)  # ERR `+` has to run on what is in a `Checked[f64]` and in a `Stamped`",
        "def f() -> None:\n    x = Stamped(1.0, 2) > 1.0  # ERR expected `f64`, found `bool`",
        "def f() -> None:\n    x = one(1) + True  # ERR `+` does not work on `i64` and `bool`",
        "def f() -> None:\n    x = imu().nothing  # ERR `Imu` has no `nothing`",
        "def f() -> None:\n    x = imu().nothing()  # ERR `Imu` has no `nothing`",
        "def f() -> None:\n    x = one(1)[0]  # ERR a `i64` cannot be indexed",
        // Only a `bool` is one.
        "def f() -> None:\n    if one(1) > 0:  # ERR expected `bool`, found `Checked[bool]`\n        pass",
        "def f() -> bool:\n    return one(1) > 0 and True  # ERR expected `bool`, found `Checked[bool]`",
        "def f() -> i64:\n    return one(1) + 1  # ERR expected `i64`, found `Checked[i64]`",
        // What changes it needs the value itself.
        "def f() -> None:\n    imu().bump()  # ERR `bump` needs `mut[Imu]`, but what is in a wrapper is read-only",
        "def g(x: mut[i64]) -> None:\n    x += 1\n\ndef f(x: mut[Checked[i64]]) -> None:\n    g(x)  # ERR expected `i64`, found `Checked[i64]`",
        "def f(x: mut[Checked[Imu]]) -> None:\n    x.count = 3  # ERR this cannot be assigned",
        "def f(x: mut[Checked[Imu]]) -> None:\n    x.rate[0] = 3.0  # ERR this cannot be assigned",
        "def g(x: i64, c: mut[Count]) -> i64:\n    return c.next(x)\n\ndef f(c: mut[Count]) -> None:\n    x = g(one(1), c)  # ERR `g` changes what it is given, so it cannot run on what is in a wrapper",
        // What it takes along.
        "def f(b: Big) -> None:\n    x = big(one(1), b)  # ERR `big` runs on what is in a wrapper here, and can only take what is `Copy` along, which `Big` is not",
        // Nothing would say what it borrows.
        "def f(x: Checked[Array[i64, Literal[3]]]) -> None:\n    y = x[0:2]  # ERR what is called here cannot return a `Slice`",
        // The order would change.
        "def f(c: mut[Count]) -> None:\n    x = four(c.next(1), one(c.next(2)), c.next(3), 4)  # ERR give each of these a name first",
        "def f() -> None:\n    for x in one(3):  # ERR `Checked[i64]` is no `Seq`\n        pass",
        "def f() -> None:\n    x = one(3) + z  # ERR nothing is named `z`",
        // How it is written.
        "@dataclass\nclass W:\n    v: i64\n    def __apply__(self, f: i64) -> W:  # ERR this has to be `def __apply__[R](self, f: Fn[[T], R])\n        return copy(self)",
        "@dataclass\nclass W:\n    v: i64\n    def __apply__(self: mut[Self], f: Fn[[i64], i64]) -> W:  # ERR this has to be `def __apply__\n        return W(f(self.v))",
        "@dataclass\nclass W:\n    v: i64\n    def __apply__(self, f: Fn[[i64, i64], i64], o: W) -> W:  # ERR this also needs an `__apply__` for one value\n        return W(f(self.v, o.v))",
        "@dataclass\nclass W:\n    v: i64\n    @overload\n    def __apply__(self, f: Fn[[i64], i64]) -> W:  # ERR there is another\n        return W(f(self.v))\n    @overload\n    def __apply__(self, f: Fn[[i64], f64]) -> W:  # ERR there is another\n        return W(1)",
    ] {
        wrong += usize::from(!is_marked_right(HEAD, source));
    }
    assert_eq!(wrong, 0);
}

/// The functions that the checker makes are new ones after an edit.
#[test]
fn an_edit_gives_what_a_fresh_compiler_does() {
    let mut edited = Compiler::default();
    for (by, before) in [
        ("1", ""),
        ("2", ""),
        ("x", ""),
        ("2", "# a line\n"),
        ("2.0", ""),
        ("1", "def h() -> None:\n    y = one(1) - 1\n\n"),
    ] {
        let source = format!(
            "{HEAD}{before}@export\ndef f(x: i64) -> i64:\n    return (one(x) + {by}).value\n\n\
             @export\ndef g(x: i64) -> i64:\n    n = x\n    return (one(x) * n).value\n"
        );
        let mut fresh = Compiler::default();
        for compiler in [&mut edited, &mut fresh] {
            compiler.set_file("test", source.clone());
        }
        match (edited.compile(), fresh.compile()) {
            (Ok(a), Ok(b)) => assert!(a.wasm == b.wasm, "{by}"),
            (Err(a), Err(b)) => assert_eq!(a, b),
            _ => panic!("only one of them compiles this: {by}"),
        }
    }
}
