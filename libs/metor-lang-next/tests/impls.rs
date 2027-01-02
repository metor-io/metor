//! `@impl`, which gives a type a protocol, and the protocols of `math`.

mod common;

use common::{Program, errors, is_marked_right};
use metor_lang_next::Compiler;

const HEAD: &str = "from math import Real, Sin, Sqrt, cos, hypot, sin, sqrt

class Size(Protocol):
    def size(self) -> i64: ...

class Scaled(Size, Protocol):
    def scaled(self, by: i64) -> Self: ...

class Holds[T](Protocol):
    def held(self) -> T: ...

class Mode(Enum):
    Off = 0
    On = 1

@derive(Copy)
@dataclass
class Box[T]:
    x: T

@impl
class IntSize(Impl[Size, i64]):
    def size(self) -> i64:
        return self

@impl
class BoolSize(Impl[Size, bool]):
    def size(self: bool) -> i64:
        return 1 if self else 2

@impl
class ModeSize(Impl[Size, Mode]):
    def size(self) -> i64:
        return 10 if self == Mode.On else 20

@impl
class FloatSize[T: (f32, f64)](Impl[Size, T]):
    def size(self) -> i64:
        return i64(self)

@impl
class IntScaled(Impl[Scaled, i64]):
    def scaled(self, by: i64) -> i64:
        return self * by

# This one is for both.
@impl
class ArrayScaled[N: u32](Impl[Scaled, Array[i64, N]]):
    def size(self: ref[Array[i64, N]]) -> i64:
        return i64(len(self))

    def scaled(self: ref[Array[i64, N]], by: i64) -> Array[i64, N]:
        return self * by

@impl
class BoxSize[T: Size](Impl[Size, Box[T]]):
    def size(self: ref[Box[T]]) -> i64:
        return size(self.x) + 100

@impl
class BoxHolds[T: Copy](Impl[Holds[T], Box[T]]):
    def held(self: ref[Box[T]]) -> T:
        return self.x

@impl
class TextSize(Impl[Size, str]):
    def size(self: str) -> i64:
        return i64(len(self))

def size[T: Size](x: ref[T]) -> i64:
    return x.size()

def twice[T: Scaled](x: ref[T]) -> i64:
    return x.scaled(2).size()

def held[T: Holds[i64]](x: ref[T]) -> i64:
    return x.held()

def half[T: (f32, f64)](x: T) -> i64:
    return size(x / 2) + i64(sqrt(x))

@dataclass
class Row(Index[Box[u32], i64]):
    xs: Array[i64, Literal[2]]

    # The protocol only lends the key, so this gets a copy.
    def __getitem__(self, key: Box[u32]) -> ref[i64]:
        key = Box(key.x + 1)
        return self.xs[key.x]

def at[T: Index[Box[u32], i64]](x: ref[T]) -> i64:
    key = Box(u32(0))
    return x[key] * 10 + i64(key.x)

class Counts(Protocol):
    def count(self: mut[Self], by: i64) -> None: ...

@impl
class IntCounts(Impl[Counts, i64]):
    def count(self: mut[Self], by: i64) -> None:
        self += by

def count[T: Counts](x: mut[T]) -> None:
    x.count(1)
    x.count(2)

class Dual(Real):
    value: f64
    slope: f64

    def __init__(self, value: f64, slope: f64):
        self.value = value
        self.slope = slope
";

/// The methods of the `Dual` in `wrappers.md`, with all that a `Real` has.
fn head() -> String {
    let mut head = HEAD.to_string();
    let one = [
        ("sqrt", "0.5 / sqrt(self.value)"),
        ("sin", "cos(self.value)"),
        ("cos", "-sin(self.value)"),
    ];
    for (name, slope) in one {
        head += &format!(
            "\n    def {name}(self) -> Dual:\n        return Dual({name}(self.value), {slope} * self.slope)\n"
        );
    }
    for name in [
        "tan", "asin", "acos", "atan", "exp", "log", "log2", "log10", "floor", "ceil", "trunc",
    ] {
        head += &format!("\n    def {name}(self) -> Dual:\n        return Dual(0.0, 0.0)\n");
    }
    for (name, other) in [
        ("atan2", "x"),
        ("pow", "y"),
        ("hypot", "y"),
        ("copysign", "sign"),
    ] {
        head += &format!(
            "\n    def {name}(self, {other}: ref[Dual], /) -> Dual:\n        return Dual(0.0, 0.0)\n"
        );
    }
    for (name, both, plain, right) in [
        (
            "add",
            "self.value + o.value, self.slope + o.slope",
            "self.value + o, self.slope",
            "o + self.value, self.slope",
        ),
        (
            "sub",
            "self.value - o.value, self.slope - o.slope",
            "self.value - o, self.slope",
            "o - self.value, -self.slope",
        ),
        (
            "mul",
            "self.value * o.value, self.slope * o.value + self.value * o.slope",
            "self.value * o, self.slope * o",
            "o * self.value, o * self.slope",
        ),
        (
            "truediv",
            "self.value / o.value, (self.slope * o.value - self.value * o.slope) / (o.value * o.value)",
            "self.value / o, self.slope / o",
            "o / self.value, -o * self.slope / (self.value * self.value)",
        ),
    ] {
        head += &format!(
            "
    @overload
    def __{name}__(self, o: ref[Dual], /) -> Dual:
        return Dual({both})

    @overload
    def __{name}__(self, o: f64, /) -> Dual:
        return Dual({plain})

    def __r{name}__(self, o: f64, /) -> Dual:
        return Dual({right})
"
        );
    }
    head + "
    def __neg__(self) -> Dual:
        return Dual(-self.value, -self.slope)

def curve[T: Real](x: ref[T]) -> T:
    return x * sin(x) - 1.0

def far[T: Real](x: ref[T]) -> T:
    return 2 * sqrt(x * x + 1.0) / (1.0 - x) + -x

@derive(Copy)
@dataclass
class Checked[T]:
    value: T
    ok: bool

    def __apply__[R](self, f: Fn[[T], R]) -> Checked[R]:
        return Checked(f(self.value), self.ok)

@derive(Copy)
@dataclass
class Metre(Sqrt):
    n: f64

    def sqrt(self) -> Metre:
        return Metre(self.n * 1000.0)
"
}

#[test]
fn a_type_can_be_given_a_protocol() {
    let head = head();
    let programs = [
        ("return size(5) * 10 + size(True) + size(False)", 53),
        ("return size(Mode.On) + size(Mode.Off)", 30),
        ("x: f32 = 3.5\n    return size(x) * 10 + size(7.9)", 37),
        ("return size(\"abc\")", 3),
        // Both of these have an `@impl` for `Scaled`, and one for `Size` comes first.
        ("return twice(4) * 10 + twice([1, 2, 3])", 83),
        ("return size(Box(5)) * 1000 + size(Box(Box(True)))", 105_201),
        ("return held(Box(9))", 9),
        ("x: f32 = 16.0\n    return half(x) * 100 + half(9.0)", 1207),
        (
            "row = Row([4, 7])\n    return at(row) * 10 + row[Box(0)]",
            707,
        ),
        ("n = 5\n    count(n)\n    return n", 8),
        ("xs = [3, 4]\n    return xs[0] + size(xs)", 5),
    ];
    for (body, result) in programs {
        let source = format!("{head}\ndef f() -> i64:\n    {body}\n");
        assert_eq!(Program::new(&source).int("f", &[]), result, "{body}");
    }
}

#[test]
fn a_real_can_be_a_number_or_a_class() {
    let head = head();
    let x: f64 = 2.0;
    let root = (x * x + 1.0).sqrt();
    let programs = [
        ("return curve(2.0)", x * x.sin() - 1.0),
        ("return curve(Dual(2.0, 1.0)).value", x * x.sin() - 1.0),
        ("return curve(Dual(2.0, 1.0)).slope", x.sin() + x * x.cos()),
        ("return far(2.0)", 2.0 * root / (1.0 - x) - x),
        (
            "return far(Dual(2.0, 1.0)).value",
            2.0 * root / (1.0 - x) - x,
        ),
        (
            "return far(Dual(2.0, 1.0)).slope",
            2.0 * x / root / (1.0 - x) + 2.0 * root / ((1.0 - x) * (1.0 - x)) - 1.0,
        ),
        (
            "x: f32 = 2.0\n    return f64(curve(x))",
            f64::from(2.0_f32 * 2.0_f32.sin() - 1.0),
        ),
        // A class with the protocol comes before its `__apply__`, and else that runs.
        ("return sqrt(Metre(4.0)).n", 4000.0),
        ("return sqrt(Checked(4.0, True)).value", 2.0),
        ("return curve(Checked(2.0, True)).value", x * x.sin() - 1.0),
        ("return hypot(3.0, 4.0)", 5.0),
    ];
    for (body, result) in programs {
        let source = format!(
            "{head}\ndef f() -> f64:\n    {body}\n\ndef near() -> bool:\n    d = f() - {result:?}\n    return d < 1e-6 and d > -1e-6\n"
        );
        assert_eq!(Program::new(&source).int("near", &[]), 1, "{body}");
    }
}

#[test]
fn mistakes_are_refused() {
    let head = head();
    for source in [
        "def f() -> i64:\n    return size([True])  # ERR `size` needs a `Size`, and `Array[bool, Literal[1]]` is none",
        "def f(x: i32) -> i32:\n    return sqrt(x)  # ERR `sqrt` needs a `Sqrt`, and `i32` is none",
        "def f(x: Box[f32 | None]) -> None:  # ERR `Box` cannot have an optional\n    pass",
        "def f[T](x: Box[T]) -> i64:\n    return size(x)  # ERR `size` needs a `T` that names `Size`",
        "def f(x: f64) -> f64:\n    return x.sin()  # ERR `f64` has no",
        "def f() -> None:\n    IntSize()  # ERR `IntSize` only holds methods",
        "def f() -> None:\n    x = IntSize  # ERR `IntSize` only holds methods",
        "def f(x: IntSize) -> None:  # ERR `IntSize` is not a type\n    pass",
        // How it is written.
        "@impl\nclass A(Size):  # ERR write this as `@impl`\n    def size(self) -> i64:\n        return 1",
        "class A(Impl[Size, i32]):  # ERR write this as `@impl`\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Size]):  # ERR write this as `@impl`\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Size, i32], Sin):  # ERR write this as `@impl`\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Box, i32]):  # ERR `Box` is not a protocol\n    pass",
        "@impl\nclass A(Impl[Size, i32]):\n    n: i32  # ERR an `@impl` only holds methods\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A[T](Impl[Size, T]):  # ERR an `@impl` cannot be for every type yet\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A[T](Impl[Size, i32]):  # ERR each type parameter has to be in this type\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Size, i32 | None]):  # ERR this can have no protocol\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Fn[[i32], i32], Mode]):  # ERR give the class a `__call__`\n    def __call__(self, x: i32) -> i32:\n        return 1",
        // What it has.
        "@impl\nclass A(Impl[Size, i32]):  # ERR a `Size` has a `def size(self) -> i64`\n    pass",
        "@impl\nclass A(Impl[Size, i32]):\n    def size(self) -> i32:  # ERR a `Size` has a `def size(self) -> i64`\n        return 1",
        "@impl\nclass A(Impl[Size, i32]):\n    def size(self) -> i64:\n        return 1\n    def more(self) -> i64:  # ERR nothing calls this, as `Size` does not have it\n        return 1",
        "@impl\nclass A(Impl[Scaled, f64]):\n    def size(self) -> i64:  # ERR nothing calls this\n        return 1\n    def scaled(self, by: i64) -> f64:\n        return self",
        "@derive(Copy)\n@dataclass\nclass New[T]:\n    x: T\n@impl\nclass A[T](Impl[Size, New[T]]):\n    @extern(\"a_size\")\n    def size(self) -> i64: ...  # ERR an extern has to list its types",
        // There is one for each type.
        "@impl\nclass A(Impl[Size, i64]):  # ERR another `@impl` gives `Size` to the same type\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Size, f32]):  # ERR another `@impl` gives `Size` to the same type\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Size, Box[bool]]):  # ERR another `@impl` gives `Size` to the same type\n    def size(self) -> i64:\n        return 1",
        "@impl\nclass A(Impl[Sqrt, Metre]):  # ERR `Metre` names `Sqrt` itself\n    def sqrt(self) -> Metre:\n        return Metre(1.0)",
        "@impl\nclass A(Impl[Sin, i32]):  # ERR this has to be in the file of `Sin`, or in that of `i32`\n    def sin(self) -> i32:\n        return 1",
    ] {
        let source = format!("{source}\n");
        assert!(is_marked_right(&head, &source), "{source}");
    }
}

#[test]
fn each_mistake_is_said_once() {
    for (source, expected) in [
        (
            "@impl\nclass A(Impl[Seq[i64], Nothing]): ...\n",
            &["2: no type is named `Nothing`"][..],
        ),
        (
            "class P(Protocol):\n    def a(self) -> i32: ...\n@impl\nclass A(Impl[P, i32]):\n    def a(self: i64) -> i32:\n        return 1\n",
            &[
                "5: `self` is a `mut[Self]`, a `Self`, or has no type",
                "5: a `P` has a `def a(self) -> i32`",
            ],
        ),
        // Two that need each other have no end, so there is neither.
        (
            "class P(Protocol):\n    def a(self) -> i32: ...\nclass Q(Protocol):\n    def b(self) -> i32: ...\n@impl\nclass A[T: Q](Impl[P, Array[T, Literal[2]]]):\n    def a(self) -> i32:\n        return 1\n@impl\nclass B[T: P](Impl[Q, Array[T, Literal[2]]]):\n    def b(self) -> i32:\n        return 1\ndef f[T: P](x: ref[T]) -> i32:\n    return x.a()\ndef g() -> None:\n    f([[1, 2], [3, 4]])\n",
            &["16: `f` needs a `P`, and `Array[i64, Literal[2], Literal[2]]` is none"],
        ),
    ] {
        let mut found = errors(source);
        found.sort();
        let mut expected = expected.to_vec();
        expected.sort();
        assert_eq!(found, expected, "{source}");
    }
}

/// It can be with the type or with the protocol, and what it says is found again after
/// an edit.
#[test]
fn another_module_can_have_it() {
    let shape = "class Size(Protocol):\n    def size(self) -> i64: ...\n\ndef size[T: Size](x: ref[T]) -> i64:\n    return x.size()\n";
    let point = |by: &str| {
        format!(
            "from shape import Size\n\n@derive(Copy)\n@dataclass\nclass Point:\n    x: i64\n\n@impl\nclass A(Impl[Size, Point]):\n    def size(self) -> i64:\n        return self.x * {by}\n"
        )
    };
    let main = "from shape import size\nfrom point import Point\n\n@export\ndef f() -> i64:\n    return size(Point(3))\n";
    let mut edited = Compiler::default();
    let mut last = Vec::new();
    for by in ["2", "3", "self", "4"] {
        let mut fresh = Compiler::default();
        for compiler in [&mut edited, &mut fresh] {
            compiler.set_file("shape", shape);
            compiler.set_file("point", point(by));
            compiler.set_file("main", main);
        }
        match (edited.compile(), fresh.compile()) {
            (Ok(a), Ok(b)) => {
                assert!(a.wasm == b.wasm && a.wasm != last, "{by}");
                last = a.wasm;
            }
            (Err(a), Err(b)) => assert_eq!(a, b),
            _ => panic!("only one of them compiles this: {by}"),
        }
    }
}

/// Nothing here has an `__apply__`, so `check.sh` has ty check it too. That needs the type
/// of each `self`, and it cannot know what an `@impl` gives a type.
#[test]
fn an_editor_can_check_it() {
    let source = "from math import Real, atan2, pow, sin, sqrt

class Size(Protocol):
    def size(self) -> i64: ...

@impl
class IntSize(Impl[Size, i64]):
    def size(self: i64) -> i64:
        return self + 1

@impl
class ArraySize[T: Size, N: u32](Impl[Size, Array[T, N]]):
    def size(self: ref[Array[T, N]]) -> i64:
        return i64(len(self)) * size(self[0])

def size[T: Size](x: ref[T]) -> i64:
    return x.size()

def curve[T: Real](x: ref[T]) -> T:
    return x * sin(x) - 1.0 + 2 * x * x + -x

def both(x: f64, y: f32) -> f64:
    a: f64 = curve(x) + sqrt(2.0) + pow(x, 2.0) + atan2(0.0, x)
    b: f32 = curve(y) + sqrt(y) + pow(2.0, y)
    return a + f64(b) + curve(0.0)

def f() -> i64:
    n: i64 = 4
    some = size(n)  # ty: ignore[invalid-argument-type]
    return some * 100 + i64(both(1.0, 1.0) * 10.0)
";
    // 2 * sin(1) is 1.683, and with the rest of both that is 6.097.
    assert_eq!(Program::new(source).int("f", &[]), 560);
}
