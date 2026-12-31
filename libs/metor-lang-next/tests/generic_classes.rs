//! Classes that are generic, and their methods.

mod common;

use common::{Host, Program, is_marked_right};
use metor_lang_next::Compiler;

const HEAD: &str = "
@derive(Copy)
@dataclass
class Pair[A, B]:
    a: A
    b: B

    def swapped(self) -> Pair[B, A]:
        return Pair(copy(self.b), copy(self.a))

    def with_a[C](self, a: C) -> Pair[C, B]:
        return Pair(a, copy(self.b))

    def set(self: mut[Self], a: A, b: B) -> None:
        self.a = a
        self.b = b

@dataclass
class Item:
    n: i32

@dataclass
class Other:
    x: f64

class Stack[T, N: u32]:
    items: Array[T | None, N]
    len: u32

    def __init__(self) -> None:
        self.items = [None] * N
        self.len = 0

    def push(self: mut[Self], x: T) -> bool:
        if self.len == N:
            return False
        self.items[self.len] = x
        self.len += 1
        return True

    def room(self) -> u32:
        return N - self.len

    def top(self) -> T | None:
        if self.len == 0:
            return None
        return copy(self.items[self.len - 1])

class Ring[T: Copy, N: u32]:
    items: Array[T, N]
    at: u32

    def __init__(self, first: T) -> None:
        self.items = [first] * N
        self.at = 0

    def push(self: mut[Self], x: T) -> T:
        old = self.items[self.at]
        self.items[self.at] = x
        self.at = (self.at + 1) % N
        return old

    def all(self) -> Slice[T]:
        return self.items

    def of(x: T) -> Ring[T, N]:
        return Ring(x)

@dataclass
class View[T]:
    xs: Slice[T]

    def first(self) -> T:
        return copy(self.xs[0])

    def rest(self) -> View[T]:
        return View(self.xs[1:])

@dataclass
class Tree[T]:
    value: T
    below: Slice[Tree[T]]

@dataclass
class Sum[T: (i32, f64)]:
    all: T
    count: i32 = 0

    def add(self: mut[Self], x: T) -> None:
        self.all += x
        self.count += 1

@dataclass
class Tagged[TAG: u8]:
    n: i32

    def tag() -> i32:
        return i32(TAG)

type Two = Pair[i32, i32]

def digits(xs: Slice[i32]) -> i32:
    n: i32 = 0
    for x in xs:
        n = n * 10 + x
    return n

def flipped[A, B](p: Pair[A, B]) -> Pair[B, A]:
    return p.swapped()

";

/// The head, whose functions without a `self` are static.
fn head() -> String {
    HEAD.replace("    def of(", "    @staticmethod\n    def of(")
        .replace("    def tag(", "    @staticmethod\n    def tag(")
}

#[test]
fn one_class_works_for_every_type() {
    let functions: &[(&str, i64)] = &[
        ("p = Pair(n, True)\nreturn p.a + i32(p.b)", 6),
        (
            "p = Pair(1, Pair(n, 2.5)).swapped()\nreturn p.a.a * 10 + p.b",
            51,
        ),
        (
            "p = flipped(Pair(Item(n), [1, 2]))\nreturn digits(p.a) * 10 + p.b.n",
            125,
        ),
        (
            "p = Pair(1, n).with_a(Item(7))\nreturn p.a.n * 10 + p.b",
            75,
        ),
        (
            "p = Pair(1, 2)\np.set(n, 3)  # ty: ignore[invalid-argument-type]\np.b += 1\nreturn p.a * 10 + p.b",
            54,
        ),
        (
            "p: Pair[u8, i64] = Pair(255, 1)\nreturn i32(p.a + 1) + i32(p.b)",
            1,
        ),
        ("p = Pair[u8, _](255, n)\nreturn i32(p.a + 1) + p.b", 5),
        (
            "p: Two = Pair(1, n)\nq = p\nq.a = 7\nreturn p.a * 10 + q.a",
            17,
        ),
        (
            "return i32(Pair(1, n) == Pair(1, 5)) + i32(Pair(1, n) == Pair(1, 6)) * 10",
            1,
        ),
        (
            "match Pair(Item(3), n):\n    case Pair(Item(x), y):\n        return x * 10 + y",
            35,
        ),
        ("a, b = (Pair(1, n), Pair(n, 1))\nreturn a.b * 10 + b.a", 55),
        // How long it is comes from where it goes, or from what is written.
        (
            "s: Stack[i32, Literal[2]] = Stack()\nk = i32(s.push(1)) + i32(s.push(n)) + i32(s.push(3))\nt = s.top()\nreturn k * 10 + (0 if t is None else t)",
            25,
        ),
        (
            "s = Stack[_, Literal[3]]()\ns.push(Item(n))\nt = s.top()\nreturn i32(s.room()) * 10 + (0 if t is None else t.n)",
            25,
        ),
        (
            "s = Stack[i32, Literal[3]]()\nreturn i32(s.top() is None) + i32(s.room())",
            4,
        ),
        (
            "r: Ring[i32, Literal[2]] = Ring(7)\nreturn r.push(1) * 100 + r.push(n) * 10 + r.push(3)",
            771,
        ),
        (
            "r: Ring[i32, Literal[2]] = Ring(7)\nr.push(1)\nreturn digits(r.all())",
            17,
        ),
        (
            "return digits(Ring[i32, Literal[3]].of(n).all())  # ty: ignore[invalid-attribute-access]",
            555,
        ),
        (
            "xs = [1, 2, n]\nv = View(xs[:]).rest()\nreturn v.first() * 10 + digits(v.xs)",
            45,
        ),
        (
            "s = Sum(0)\ns.add(n)\ns.add(2)\nreturn s.all * 10 + s.count  # ty: ignore[unsupported-operator]",
            72,
        ),
        (
            "s = Sum(0.5)\ns.add(1.5)\nreturn i32(s.all) * 10 + s.count",
            21,
        ),
        (
            "return Tagged[Literal[7]].tag() + Tagged[Literal[9]](n).n",
            12,
        ),
        (
            "x: Pair[i32, i32] | Item = Pair(1, n) if n > 3 else Item(3)\nmatch x:\n    case Pair(a, b):\n        return a * 10 + b\n    case Item(m):\n        return m",
            15,
        ),
        (
            "p: Pair[i32, bool] | None = Pair(n, True)\nreturn 0 if p is None else p.a",
            5,
        ),
    ];
    let mut source = head();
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
    let head = head();
    let wrong = sources
        .iter()
        .filter(|source| !is_marked_right(&head, source));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn bad_classes_are_refused() {
    check_all(&[
        "",
        "@dataclass\nclass A[T, T]:  # ERR `T` is declared twice\n    x: T",
        "class A[T](Enum):  # ERR an enum cannot be generic\n    X = 1",
        "@dataclass\nclass A[T]:\n    x: T\n    def f[T](self) -> None:  # ERR `T` is declared twice\n        pass",
        "class A[T]:\n    x: T\n    def __init__[U](self, x: T) -> None:  # ERR `__init__` cannot be generic\n        self.x = x",
        "@dataclass\nclass A[T: (i32, f64)]:\n    x: T = 0  # ERR a type parameter cannot be in what has a default yet",
        // It is Copy if its types are, so all else in it has to be.
        "@derive(Copy)  # ERR `A.y` is not Copy\n@dataclass\nclass A[T]:\n    x: T\n    y: Item",
        "def f[T](p: Pair[T, i32]) -> None:\n    a = p\n    b = p  # ERR `p` was already moved",
        "def f(p: Pair[Item, i32]) -> None:\n    a = p\n    b = p  # ERR `p` was moved to `a`",
        "def f[T: Copy](p: Pair[T, i32]) -> None:\n    a = p\n    b = p",
        // Those that have no end.
        "@dataclass\nclass A[T]:  # ERR `A` contains itself\n    x: A[T] | None",
        "@dataclass\nclass A:  # ERR `A` contains itself\n    x: Pair[A, i32] | None",
        "@dataclass\nclass A[T]:  # ERR `A` uses itself with ever larger types\n    x: A[tuple[T, T]] | None\ndef f(a: ref[A[i32]]) -> bool:\n    return a.x is None",
        "@dataclass\nclass A[T]:  # ERR `A` uses itself with ever larger types\n    x: Slice[A[tuple[T, T]]]\ndef f(a: A[i32]) -> A[i32]:\n    b = copy(a)\n    return b",
        "@dataclass\nclass A[T]:  # ERR `A` uses itself with ever larger types\n    x: Slice[B[Slice[T]]]\n@dataclass\nclass B[T]:  # ERR `B` uses itself with ever larger types\n    x: Slice[A[T]]",
        "def same(a: ref[Tree[i32]], b: ref[Tree[i32]]) -> bool:\n    return a == b",
        // A body can use only what the bounds promise.
        "@dataclass\nclass A[T]:\n    x: T\n    def f(self) -> bool:\n        return self.x == self.x  # ERR `T` values cannot be compared this way",
        "@dataclass\nclass A[T]:\n    x: T\n    def f(self) -> T:\n        return self.x  # ERR cannot move",
    ]);
}

#[test]
fn bad_uses_are_refused() {
    check_all(&[
        "def f(p: Pair) -> None:  # ERR `Pair` needs types, as in `Pair[A, B]`\n    pass",
        "def f(p: Pair[i32]) -> None:  # ERR `Pair[A, B]` has 2 type parameters, and this gives 1\n    pass",
        "def f(p: Pair[_, i32]) -> None:  # ERR write what this is; only a call can work it out\n    pass",
        "def f(p: Item[i32]) -> None:  # ERR `Item` has no type parameters\n    pass",
        "def f(p: Stack[i32, i32]) -> None:  # ERR this has to be a `u32`, as in `Literal[3]`\n    pass",
        // What they have to be, wherever they are written.
        "def f(s: Sum[bool]) -> None:  # ERR `Sum` works on `i32` or `f64`, not on `bool`\n    pass",
        "def f(s: Slice[Sum[bool] | None]) -> None:  # ERR `Sum` works on `i32` or `f64`, not on `bool`\n    pass",
        "def f() -> Ring[Item, Literal[2]]:  # ERR `Ring` needs a `T` that is Copy, and `Item` is not\n    return f()",
        "type A = Sum[bool]  # ERR `Sum` works on `i32` or `f64`, not on `bool`",
        "@dataclass\nclass A[T]:\n    s: Sum[T]  # ERR `Sum` works on `i32` or `f64`, not on `T`",
        "@dataclass\nclass A[T: (i32, f64)]:\n    s: Sum[T]",
        "def f(p: Pair[i32 | None, i32]) -> None:  # ERR `Pair` cannot have an optional for `A` yet\n    pass",
        "def f(x: bool) -> None:\n    y = Sum[bool](x)  # ERR `Sum` works on `i32` or `f64`, not on `bool`",
        "def f(x: bool) -> None:\n    s = Sum(x)  # ERR `Sum` works on `i32` or `f64`, not on `bool`\n    s.add(x)",
        // Two that a `case` could not tell apart.
        "def f(x: Pair[i32, i32] | Pair[f64, i32]) -> None:  # ERR `Pair[f64, i32]` appears twice\n    pass",
        // What nothing says.
        "def f() -> None:\n    s = Stack()  # ERR nothing here says what `N` is in `Stack`\n    s.push(1)",
        "def f() -> None:\n    t = Tagged(1)  # ERR nothing here says what `TAG` is in `Tagged`; write it, as in `Tagged[..](..)`\n    u = t.n",
        "def f() -> i32:\n    return Tagged.tag()  # ERR nothing here says what `TAG` is in `tag`",
        "def f() -> None:\n    p = Pair(1)  # ERR `b` is missing",
        "def f() -> None:\n    p = Pair[i32](1, 2)  # ERR `Pair[A, B]` has 2 type parameters, and this gives 1",
        "def f() -> None:\n    p = Pair[bool, _](1, 2)  # ERR expected `bool`, found an integer",
        "def f(p: Pair[i32, i32]) -> Pair[i32, bool]:\n    return p  # ERR expected `Pair[i32, bool]`, found `Pair[i32, i32]`",
        "def f(p: Pair[i32, Item]) -> None:\n    p.with_a[i32, i32](1)  # ERR `with_a[C]` has 1 type parameters, and this gives 2",
        "def f(p: ref[Pair[i32, i32]]) -> i32:\n    return p.c  # ERR `Pair[i32, i32]` has no `c`",
        "def f(a: ref[Pair[Item, i32]]) -> Item:\n    return a.a  # ERR cannot move",
    ]);
}

/// A `T` in a class can borrow, as one in a function can.
#[test]
fn loans_go_through_a_class() {
    check_all(&[
        "def f(a: mut[Array[i32, Literal[3]]]) -> i32:\n    v = View(a[:])\n    a[0] = 1  # ERR `v` still borrows `a`\n    return v.first()",
        "def f(a: mut[Array[i32, Literal[3]]]) -> i32:\n    v = View(a[:]).rest()\n    a[0] = 1  # ERR `v` still borrows `a`\n    return v.first()",
        "def f(a: mut[Array[i32, Literal[3]]]) -> i32:\n    x = View(a[:]).first()\n    a[0] = 1\n    return x",
        "def f(a: mut[Array[i32, Literal[3]]]) -> u32:\n    p = Pair(a[:], 1)\n    a[0] = 1  # ERR `p` still borrows `a`\n    return len(p.a)",
        "def f(a: mut[Array[i32, Literal[3]]]) -> u32:\n    p = Pair(1, a[:]).swapped()\n    a[0] = 1  # ERR `p` still borrows `a`\n    return len(p.a)",
        "def f(a: mut[Array[i32, Literal[3]]]) -> i32:\n    s: Stack[Slice[i32], Literal[2]] = Stack()\n    s.push(a[:])\n    a[0] = 1  # ERR `s` still borrows `a`\n    return i32(s.room())",
        "def f(a: mut[Array[i32, Literal[3]]]) -> i32:\n    s: Stack[i32, Literal[2]] = Stack()\n    s.push(a[0])\n    a[0] = 1\n    return i32(s.room())",
        "def f() -> Pair[Slice[i32], i32]:\n    a = [1, 2]\n    return Pair(a[:], 1)  # ERR `a` does not outlive this call",
        "def f(r: mut[Ring[i32, Literal[2]]]) -> u32:\n    v = r.all()\n    r.push(1)  # ERR `v` still borrows `r`\n    return len(v)",
        "def f(s: mut[Stack[Slice[i32], Literal[2]]], x: Slice[i32]) -> None:\n    s.push(x)  # ERR a caller could not know that `s` now borrows `x`",
        "class A[T]:\n    x: T\n    y: T\n    def __init__(self, x: T) -> None:\n        self.x = copy(x)\n        y = copy(self.y)  # ERR `self.y` is not set yet\n        self.y = x",
    ]);
}

#[test]
fn a_class_can_come_from_another_module() {
    let lib = "
class Mode(Enum):
    ADD = 1
    MUL = 2

class Fold[M: Mode, T: (i32, f64)]:
    _all: T

    def __init__(self, first: T) -> None:
        self._all = first

    def with_next(self: Self, x: T) -> Fold[M, T]:
        match M:
            case Mode.ADD:
                self._all += x
            case Mode.MUL:
                self._all *= x
        return self

    def all(self) -> T:
        return self._all
";
    let source = "
from lib import Fold, Mode as Kind

type Product = Fold[Literal[Kind.MUL], i32]

@export
def f(n: i32) -> i32:
    p: Product = Fold(n)
    s = Fold[Literal[Kind.ADD], _](n).with_next(1)
    return p.with_next(3).with_next(2).all() * 10 + s.all()
";
    let mut compiler = Compiler::default();
    compiler.set_file("lib", lib);
    compiler.set_file("test", source);
    let module = compiler.compile().expect("nothing is wrong");
    let mut host = Host::new(&module.wasm, None);
    let result = host.call("f", &[wasmi::Val::I32(5)]).expect("no trap");
    assert_eq!(result.and_then(|value| value.i32()), Some(306));

    compiler.set_file("test", format!("{source}    return p._all\n"));
    let errors = compiler.check();
    assert!(errors[0].message.contains("private to `lib`"), "{errors:?}");
}
