//! `@overload`, and the operators of classes.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
from typing import overload

@derive(Copy)
@dataclass
class Vec3:
    x: f64
    y: f64
    z: f64

    def __add__(self, other: ref[Vec3]) -> Vec3:
        return Vec3(self.x + other.x, self.y + other.y, self.z + other.z)

    def __sub__(self, other: ref[Vec3]) -> Vec3:
        return Vec3(self.x - other.x, self.y - other.y, self.z - other.z)

    def __neg__(self) -> Vec3:
        return Vec3(-self.x, -self.y, -self.z)

    @overload
    def __mul__(self, k: f64) -> Vec3:
        return Vec3(self.x * k, self.y * k, self.z * k)

    @overload
    def __mul__(self, other: ref[Vec3]) -> Vec3:
        return Vec3(self.x * other.x, self.y * other.y, self.z * other.z)

    def __rmul__(self, k: f64) -> Vec3:
        return self * k

    def __rsub__(self, k: f64) -> Vec3:
        return Vec3(k - self.x, k - self.y, k - self.z)

    def __matmul__(self, other: ref[Vec3]) -> f64:
        return self.x * other.x + self.y * other.y + self.z * other.z

    def code(self) -> i32:
        return i32(self.x) * 10000 + i32(self.y) * 100 + i32(self.z)

@derive(Copy)
@dataclass
class Turn:
    # A quarter of a turn about z, this often.
    n: i32

    @overload
    def __mul__(self, other: ref[Turn]) -> Turn:
        return Turn((self.n + other.n) % 4)

    @overload
    def __mul__(self, v: ref[Vec3]) -> Vec3:
        out = copy(v)
        for i in range(self.n):
            out = Vec3(-out.y, out.x, out.z)
        return out
";

fn program(source: &str) -> Program {
    Program::new(&format!("{HEAD}{source}"))
}

#[test]
fn the_right_side_says_which_version_runs() {
    let mut program = program(
        "
def scaled() -> i32:
    v = Vec3(1.0, 2.0, 3.0)
    return (v * 2.0).code()

def by_parts() -> i32:
    v = Vec3(1.0, 2.0, 3.0)
    return (v * v).code()

def turned(n: i32) -> i32:
    q = Turn(n)
    return (q * Vec3(-1.0, -2.0, 3.0)).code()

def turned_twice() -> i32:
    return (Turn(1) * Turn(1) * Vec3(-1.0, -2.0, 3.0)).code()

def literal() -> i32:
    return (2 * Vec3(1.0, 2.0, 3.0) * 3).code()
",
    );
    assert_eq!(program.int("scaled", &[]), 20406);
    assert_eq!(program.int("by_parts", &[]), 10409);
    assert_eq!(program.int("turned", &[3]), -20000 + 100 + 3);
    assert_eq!(program.int("turned_twice", &[]), 10203);
    assert_eq!(program.int("literal", &[]), 61218);
}

#[test]
fn operators_nest_and_update() {
    let mut program = program(
        "
@dataclass
class Body:
    at: Vec3
    speed: Vec3

def step(n: i32) -> i32:
    b = Body(Vec3(1.0, 1.0, 1.0), Vec3(1.0, 2.0, 3.0))
    for i in range(n):
        b.at += b.speed * 2.0
        b.speed = -(b.speed - b.at) + b.speed
    return b.at.code()

def dot() -> i32:
    v = Vec3(1.0, 2.0, 3.0)
    v *= v
    return i32(v @ (10.0 - v))

def same() -> i32:
    v = Vec3(1.0, 2.0, 3.0)
    v = v + v * v - v
    return v.code()
",
    );
    // at: 3, 5, 7, then speed is `at` again.
    assert_eq!(program.int("step", &[1]), 30507);
    assert_eq!(program.int("step", &[2]), 91521);
    assert_eq!(program.int("dot", &[]), 9 + 4 * 6 + 9);
    assert_eq!(program.int("same", &[]), 10409);
}

/// The left side runs first, even where the method is of the right.
#[test]
fn sides_run_in_order() {
    let mut program = program(
        "
class Count:
    n: i32
    def __init__(self) -> None:
        self.n = 0
    def number(self: mut[Self]) -> f64:
        self.n += 1
        return f64(self.n)
    def vector(self: mut[Self]) -> Vec3:
        self.n += 1
        return Vec3(f64(self.n), 0.0, 0.0)

def f() -> i32:
    c = Count()
    v = c.number() - c.vector()
    w = c.vector() * c.number()
    return i32(v.x) * 100 + i32(w.x)
",
    );
    assert_eq!(program.int("f", &[]), -100 + 12);
}

/// A class with a `__mul__` for each of these types, which returns its place.
fn versions(types: &[&str]) -> String {
    let mut head = "@derive(Copy)\n@dataclass\nclass K:\n    n: i32\n".to_string();
    for (i, ty) in types.iter().enumerate() {
        head += "    @overload\n";
        head += &format!("    def __mul__(self, k: {ty}) -> i32:\n        return {i}\n");
    }
    head
}

/// The types that a literal can be, and the one that it is.
#[test]
fn literals_pick_a_version() {
    for (types, value, picked) in [
        (&["f32", "K"][..], "2.0", 0),
        (&["f32", "f64"], "2.0", 1),
        (&["i32", "i64"], "2", 1),
        (&["f64", "i32"], "2", 1),
        (&["f32", "f64"], "2", 1),
        (&["i32", "f32", "f64"], "2.0", 2),
        (&["i8", "i16"], "i16(2)", 1),
        (&["Slice[f32]", "Slice[f64]"], "[2.0]", 1),
        (&["Slice[f64]", "Slice[i32]"], "[2, 3]", 1),
        (&["K | None", "i32"], "None", 0),
        (&["K | None", "i32"], "K(1)", 0),
    ] {
        let head = versions(types);
        let source = format!("{head}def f() -> i32:\n    return K(1) * {value}\n");
        assert_eq!(
            Program::new(&source).int("f", &[]),
            picked,
            "{types:?} {value}"
        );
    }
    let source = "def f() -> i32:\n    k = 2\n    return K(1) * k  # ERR this could be `i8` or `i16`; write which type it is\n";
    assert!(is_marked_right(&versions(&["i8", "i16"]), source));
    // The operator settles what `k` is.
    let source = "def f(x: i32) -> i32:\n    k = 2\n    return K(1) * k + (k + x)  # ERR `+` does not work on `i64` and `i32`\n";
    assert!(is_marked_right(&versions(&["i32", "i64"]), source));
}

#[test]
fn functions_and_methods_can_have_versions() {
    let mut program = program(
        "
@overload
def area(r: f64) -> i32:
    return i32(3.0 * r * r)

@overload
def area(w: f64, h: f64) -> i32:
    return i32(w * h)

@overload
def area(v: ref[Vec3], *, scale: f64 = 2.0) -> i32:
    return i32(v.x * v.y * scale)

@overload
def size[T](xs: Slice[T]) -> i32:
    return i32(len(xs))

@overload
def size[T: (i32, i64)](x: T) -> i32:
    return 100 + i32(x)

@overload
def size[T: (f32, f64)](x: T) -> i32:
    return 200 + i32(x)

class Sum:
    n: i32

    @overload
    def __init__(self) -> None:
        self.n = 0

    @overload
    def __init__(self, n: i32) -> None:
        self.n = n

    @overload
    def add(self: mut[Self], n: i32) -> None:
        self.n += n

    @overload
    def add(self: mut[Self], other: ref[Sum]) -> None:
        self.n += other.n

    @overload
    @staticmethod
    def of(n: i32) -> Sum:
        return Sum(n)

    @overload
    @staticmethod
    def of(yes: bool) -> Sum:
        return Sum(1 if yes else 0)

def areas() -> i32:
    v = Vec3(2.0, 3.0, 0.0)
    return area(2.0) * 10000 + area(h=2.0, w=3.0) * 100 + area(v) + area(v, scale=1.0)

def sizes() -> i32:
    return size([1.0, 2.0, 3.0]) * 1000000 + size(5) * 1000 + size(6.0)

def sums() -> i32:
    s = Sum(3)
    s.add(4)
    s.add(Sum())
    s.add(Sum.of(True))
    s.add(Sum.of(20))
    return s.n
",
    );
    assert_eq!(program.int("areas", &[]), 120_618);
    assert_eq!(program.int("sizes", &[]), 3_105_206);
    assert_eq!(program.int("sums", &[]), 28);
}

#[test]
fn generic_classes_have_operators() {
    let mut program = program(
        "
from typing import Literal

@derive(Copy)
@dataclass
class Row[T: (f32, f64), N: u32]:
    xs: Array[T, N]

    @overload
    def __mul__(self, k: T) -> Row[T, N]:
        out = copy(self)
        for i in range(N):
            out.xs[i] *= k
        return out

    @overload
    def __mul__(self, other: ref[Row[T, N]]) -> Row[T, N]:
        out = copy(self)
        for i in range(N):
            out.xs[i] *= other.xs[i]
        return out

    def total(self) -> T:
        total: T = 0
        for x in self.xs:
            total += x
        return total

def small(k: f32) -> f32:
    row: Row[f32, Literal[3]] = Row([1.0, 2.0, 3.0])
    return (row * k * 2 * row).total()

def f() -> i32:
    return i32(small(2.0))
",
    );
    assert_eq!(program.int("f", &[]), 4 * (1 + 4 + 9));
}

/// One of the versions is what a protocol asks for, and generic code calls that.
#[test]
fn a_version_can_be_a_protocols() {
    let mut program = program(
        "
class Filter(Protocol):
    def step(self: mut[Self], x: f64) -> f64: ...

class Times(Protocol):
    def __mul__(self, k: f64) -> Self: ...

@dataclass
class Low(Filter):
    y: f64

    @overload
    def step(self: mut[Self], v: ref[Vec3]) -> f64:
        return self.step(v.x) + 100.0

    @overload
    def step(self: mut[Self], x: f64) -> f64:
        self.y += x
        return self.y

@derive(Copy)
@dataclass
class Half(Times):
    n: f64

    @overload
    def __mul__(self, other: ref[Half]) -> Half:
        return Half(self.n * other.n)

    @overload
    def __mul__(self, k: f64) -> Half:
        return Half(self.n * k * 0.5)

def run[T: Filter](f: mut[T], x: f64) -> f64:
    return f.step(x) + f.step(x)

def twice[T: Times](x: ref[T]) -> T:
    return x * 2.0 * 2.0

def f() -> i32:
    low = Low(1.0)
    total = run(low, 2.0) + low.step(Vec3(5.0, 0.0, 0.0))
    return i32(total) * 100 + i32(twice(Half(8.0)).n)
",
    );
    assert_eq!(program.int("f", &[]), (3 + 5 + 110) * 100 + 8);
}

#[test]
fn bad_versions_are_refused() {
    for source in [
        "def f(x: i32) -> i32:\n    return x\ndef f(x: f64) -> f64:  # ERR `f` is defined twice\n    return x",
        "@overload\ndef f(x: i32) -> i32:\n    return x\ndef f(x: f64) -> f64:  # ERR `f` is defined twice; mark each version with `@overload`\n    return x",
        "@overload\ndef f(x: i32) -> i32:  # ERR this is the only version, so it needs no `@overload`\n    return x",
        "class A:\n    @overload\n    def f(self) -> i32:\n        return 1\n    @overload\n    @staticmethod\n    def f(x: i32) -> i32:  # ERR either all versions have a `self`, or none has\n        return x",
        "@export\n@overload\ndef f(x: i32) -> i32:  # ERR a host calls this by its name, so it cannot have other versions\n    return x\n@overload\ndef f(x: f64) -> f64:\n    return x",
        "class A(Seq[i32]):\n    n: i32\n    def __len__(self) -> u32:\n        return 1\n    @overload\n    def __getitem__(self, i: u32) -> ref[i32]:  # ERR `__getitem__` cannot have versions yet\n        return self.n\n    @overload\n    def __getitem__(self, i: bool) -> ref[i32]:  # ERR `__getitem__` cannot have versions yet\n        return self.n",
    ] {
        assert!(is_marked_right(HEAD, source), "{source}");
    }
}

/// Versions that one call could be for are only wrong where there is such a call.
#[test]
fn a_call_is_for_one_version() {
    for source in [
        "@overload\ndef f(x: i32) -> i32:\n    return x\n@overload\ndef f(y: i32) -> i32:\n    return y\ndef g() -> i32:
    return f(1)  # ERR this fits more than one version",
        "@overload\ndef f(x: i32) -> i32:\n    return x\n@overload\ndef f(x: i32, y: i32 = 1) -> i32:\n    return x\ndef g() -> i32:
    return f(1)  # ERR this fits more than one version",
        "@overload\ndef f(x: Vec3 | None) -> i32:\n    return 1\n@overload\ndef f(x: Turn | None) -> i32:\n    return 2\ndef g() -> i32:
    return f(None)  # ERR this fits more than one version",
        "@overload\ndef f(a: Slice[i32], b: ref[Array[i32, Literal[2]]]) -> i32:\n    return 1\n@overload\ndef f(a: ref[Array[i32, Literal[2]]], b: Slice[i32]) -> i32:\n    return 2\ndef g() -> i32:
    return f([1, 2], [3, 4])  # ERR this fits more than one version",
        "@overload\ndef f(xs: Slice[i32]) -> i32:\n    return 1\n@overload\ndef f(xs: Array[i32, Literal[2]] | None) -> i32:\n    return 2\ndef g(xs: ref[Array[i32, Literal[2]]]) -> i32:
    return f(xs)  # ERR this fits more than one version",
        "@overload\ndef f(x: i32 | None) -> i32:\n    return 1\n@overload\ndef f(x: i64 | None) -> i32:\n    return 2\ndef g() -> i32:
    return f(None)  # ERR this fits more than one version",
        "@overload\ndef f[T](xs: Slice[T], n: i32) -> i32:\n    return 1\n@overload\ndef f(xs: Slice[i32], n: i32) -> i32:\n    return 2\ndef g(xs: Slice[i32]) -> i32:
    return f(xs, 1)  # ERR this fits more than one version",
        "@overload\ndef f[T: Copy](x: T) -> i32:\n    return 1\n@overload\ndef f(x: i32) -> i32:\n    return 2\ndef g(x: i32) -> i32:
    return f(x)  # ERR this fits more than one version",
        "@overload\ndef f[T: (i32, i64)](x: T) -> i32:\n    return 1\n@overload\ndef f[T: (i64, f64)](x: T) -> i32:\n    return 2\ndef g(x: i64) -> i32:
    return f(x)  # ERR this fits more than one version",
        "@dataclass\nclass B[T: Copy]:\n    x: T\n    @overload\n    def __mul__(self, k: T) -> i32:\n        return 1\n    @overload\n    def __mul__(self, k: f64) -> i32:\n        return 2\ndef g(b: ref[B[f64]]) -> i32:
    return b * 2.0  # ERR this could be",
        "@overload\ndef f[T: Copy](x: T) -> i32:\n    return 1\n@overload\ndef f(x: i32) -> i32:\n    return 2\ndef g(x: f64) -> i32:\n    return f(x)",
    ] {
        assert!(is_marked_right(HEAD, source), "{source}");
    }
}

#[test]
fn bad_calls_are_refused() {
    let head = format!(
        "{HEAD}
@overload
def g(x: i32) -> i32:
    return x
@overload
def g(x: bool, y: i32) -> i32:
    return y
@overload
def g(x: ref[Vec3], y: i32 = 1) -> i32:
    return y
@overload
def h(a: i32, b: bool) -> i32:
    return a
@overload
def h(b: bool, a: i32) -> i32:
    return a
"
    );
    for source in [
        "def f() -> i32:\n    return g(1.5)  # ERR no version of `g` takes this; there are `def g(x: i32) -> i32` and `def g(x: bool, y: i32) -> i32` and",
        "def f() -> i32:\n    return g(1, 2, 3)  # ERR no version of `g` takes this",
        "def f() -> i32:\n    return g(z=1)  # ERR no version of `g` takes this",
        "def f(xs: Slice[i32]) -> i32:\n    return g(*xs)  # ERR no version of `g` takes this",
        "def f() -> i32:\n    return g(y=2, x=1)  # ERR no version of `g` takes this",
        "@overload\ndef k(*, x: i32) -> i32:\n    return x\n@overload\ndef k(*, x: bool) -> i32:\n    return 1\ndef f() -> i32:\n    return k(x=1.5)  # ERR no version of `k` takes this; there are `def k(*, x: i32) -> i32` and",
        "def f() -> i32:\n    return h(a=1, b=True)  # ERR this fits more than one version, `def h(a: i32, b: bool) -> i32` and",
        "def f() -> i32:\n    return g[i32](1)  # ERR leave this out; the arguments say which version this calls",
        "def f() -> i32:\n    return g(nothing)  # ERR nothing is named `nothing`",
        "def f(q: ref[Turn]) -> Turn:\n    return q * 1.0  # ERR `*` does not work on `Turn` and `f64`; the other side of `Turn` can be `Turn` or `Vec3`",
        "def f(q: ref[Turn]) -> Turn:\n    return q + q  # ERR `+` does not work on `Turn`",
        "def f(q: ref[Turn]) -> Turn:\n    return -q  # ERR `-` does not work on `Turn`",
        "def f(v: ref[Vec3]) -> Vec3:\n    return True * v  # ERR `*` does not work on `bool` and `Vec3`; the other side of `Vec3` can be `f64`",
        "def f(v: ref[Vec3], w: Vec3 | None) -> Vec3:\n    return v + w  # ERR `+` does not work on `Vec3` and `Vec3 | None`",
    ] {
        assert!(is_marked_right(&head, source), "{source}");
    }
}

#[test]
fn bad_operators_are_refused() {
    for source in [
        "class A:\n    n: i32\n    def __add__(self) -> i32:  # ERR `__add__` takes `self` and one value, and changes neither\n        return 1",
        "class A:\n    n: i32\n    def __add__(self: mut[Self], x: i32) -> i32:  # ERR `__add__` takes `self` and one value\n        return 1",
        "class A:\n    n: i32\n    def __add__(self, x: mut[i32]) -> i32:  # ERR `__add__` takes `self` and one value\n        return 1",
        "class A:\n    n: i32\n    def __add__(self, x: i32 = 1) -> i32:  # ERR `__add__` takes `self` and one value\n        return 1",
        "class A:\n    n: i32\n    @staticmethod\n    def __add__(x: i32, y: i32) -> i32:  # ERR `__add__` takes `self` and one value\n        return 1",
        "class A:\n    n: i32\n    def __neg__(self, x: i32) -> i32:  # ERR `__neg__` takes only `self`, and does not change it\n        return 1",
        "class A:\n    n: i32\n    def __iadd__(self, x: i32) -> i32:  # ERR no operator calls a `__iadd__` yet\n        return 1",
    ] {
        assert!(is_marked_right("", source), "{source}");
    }
}

const NARROWER: &str = "
from typing import Literal

@overload
def size(xs: Slice[i32]) -> i32:
    return 1

@overload
def size(xs: ref[Array[i32, Literal[2]]]) -> i32:
    return 2

def slices() -> bool:
    two: Array[i32, Literal[2]] = [1, 2]
    three: Array[i32, Literal[3]] = [1, 2, 3]
    return size(two) == 2 and size(three) == 1 and size(two[:]) == 1

@overload
def maybe(x: i32 | None) -> i32:
    return 1

@overload
def maybe(x: i32) -> i32:
    return 2

def optionals(n: i32) -> bool:
    x: i32 | None = None if n < 0 else n
    return maybe(n) == 2 and maybe(x) == 1 and maybe(None) == 1 and maybe(5) == 2

@overload
def total[T: (i32, f64)](xs: Slice[T]) -> i32:
    return 1

@overload
def total[T: (i32, f64), N: u32](xs: ref[Array[T, N]]) -> i32:
    return 2

@overload
def total(xs: ref[Array[bool, Literal[1]]]) -> i32:
    return 3

def generics() -> bool:
    xs = [1.0, 2.0]
    return total(xs) == 2 and total(xs[1:]) == 1 and total([True]) == 3

@dataclass
class Bag[T]:
    x: T

    @overload
    def put(self, xs: Slice[T]) -> i32:
        return 1

    @overload
    def put(self, xs: ref[Array[T, Literal[2]]]) -> i32:
        return 2

    @overload
    def put(self, xs: ref[Array[T, Literal[2]]], n: i32) -> i32:
        return 3

def methods() -> bool:
    bag = Bag(1.5)
    xs = [1.0, 2.0]
    return bag.put(xs) == 2 and bag.put(xs[:]) == 1 and bag.put(xs, 1) == 3 and bag.put([1.0]) == 1
";

/// What takes less comes first, whatever the order that they are in.
#[test]
fn the_more_specific_version_runs() {
    let mut program = Program::new(NARROWER);
    for name in ["slices", "generics", "methods"] {
        assert_eq!(program.int(name, &[]), 1, "{name}");
    }
    for n in [4, -4] {
        assert_eq!(program.int("optionals", &[n]), 1, "{n}");
    }
}
