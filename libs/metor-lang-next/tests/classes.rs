//! Classes, optionals, unions, and `match`, and what borrows and moves them.
//!
//! Each program runs in WASM and, with the feature `verify`, in the
//! interpreter, which panics if the borrow checker let a mistake through.

mod common;

use common::{Host, Program, errors, is_marked_right};
use metor_lang_next::Compiler;

const HEAD: &str = "
@dataclass
class Box:
    n: i32
    m: i32

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

    def add(self: mut[Self], by: i32) -> i32:
        self.n += by
        return self.n

    def finish(self: Self) -> i32:
        self.n = 100
        return self.n

    def it(self: mut[Self]) -> mut[Box]:
        return self

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

@derive(Copy)
@dataclass
class Line:
    a: Point
    b: Point

@derive(Copy)
@dataclass
class Empty:
    pass

type Shape = Point | Line | Empty

@dataclass
class Two:
    one: Box
    two: Box
    at: Point

def box(n: i32) -> Box:
    return Box(n, 0)

def two() -> Two:
    return Two(box(1), box(2), Point(3, 4))

def first(t: mut[Two]) -> mut[Box]:
    return t.one

def consume(b: Box) -> i32:
    return b.n

def reset(b: mut[Box]) -> None:
    b.n = 0

def both(a: mut[Box], b: ref[Box]) -> i32:
    return a.n + b.n

";

#[test]
fn bad_programs_are_refused() {
    let cases = [
        "def f() -> i32:\n    a = box(1)\n    while True:\n        consume(a)  # ERR `consume` took ownership of `a`",
        "def f(c: bool) -> i32:\n    a = box(1)\n    if c:\n        consume(a)\n    return a.n  # ERR `consume` took ownership of `a`",
        "def f() -> i32:\n    a = box(1)\n    n = a.finish()\n    return a.n  # ERR `finish` took ownership of `a`",
        "def f() -> i32:\n    a = box(1)\n    b = a\n    a.n = 3  # ERR `a` was moved to `b`\n    return b.n",
        "def f(a: ref[Box]) -> Box:\n    return a  # ERR cannot move out of a borrow",
        "def f(a: ref[Box]) -> i32:\n    return consume(a)  # ERR cannot move out of a borrow",
        "def f() -> i32:\n    a = box(1)\n    return both(a, a)  # ERR `a` is already borrowed",
        "def f(a: ref[Box]) -> i32:\n    return a.bump()  # ERR `bump` needs `mut[Box]`, but `a` is a read-only borrow",
        "@export\ndef f(n: mut[i32] = 1) -> None:  # ERR this cannot have a default yet\n    pass",
        "class C:\n    n: i32\ndef f() -> None:\n    C()  # ERR `C` has neither `@dataclass` nor an `__init__`",
        "class C:\n    n: i32\n    m: i32\n    def __init__(self) -> None:  # ERR `self.m` is not set yet\n        self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = self.n + 1  # ERR `self.n` is not set yet",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n += 1  # ERR `self.n` is not set yet\n        self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.go()  # ERR `self.n` is not set yet\n        self.n = 0\n    def go(self) -> None:\n        pass",
        "class C:\n    n: i32\n    def __init__(self, c: bool) -> None:  # ERR `self.n` is not set yet\n        if c:\n            self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> i32:  # ERR `__init__` returns nothing\n        self.n = 0\n        return 1",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    def go() -> None:  # ERR a method's first parameter is `self`\n        pass",
        "def f(b: ref[Box]) -> None:\n    b.nope()  # ERR `Box` has no `nope`",
        "@mut  # ERR write `self: mut[Self]`\ndef f() -> None:\n    pass",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    @own  # ERR unknown decorator\n    def go(self) -> None:\n        pass",
        "class C:\n    n: i32\n    def __init__(self: mut[Self]) -> None:  # ERR leave its type out\n        self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    def go(self: mut[C]) -> None:  # ERR or has no type\n        self.n = 1",
        "type A = B  # ERR `A` names itself\ntype B = Point | A  # ERR `B` names itself",
        "type A = Point | i32  # ERR a union holds classes",
        "type A = Point | Point  # ERR `Point` appears twice",
        "def f(s: Shape) -> i32:\n    match s:  # ERR needs a `case Empty()`\n        case Point():\n            return 1\n        case Line():\n            return 2",
        "def f(s: Shape) -> i32:\n    match s:  # ERR needs a `case Point()`\n        case Point(x=1):\n            return 1\n        case Line() | Empty():\n            return 2",
        "def f(s: Point | None) -> i32:\n    match s:  # ERR needs a `case None`\n        case Point(x):\n            return x",
        "def f(s: Shape) -> i32:\n    match s:\n        case Box():  # ERR is never a `Box`\n            return 1",
        "def f(s: Point) -> i32:\n    match s:\n        case _:\n            return 1\n        case Point():  # ERR an earlier case takes everything\n            return 2",
        "def f(s: Point) -> i32:\n    match s:\n        case Point(z=1):  # ERR `Point` has no `z`\n            return 1\n        case _:\n            return 2",
        "def f(a: mut[Box], s: Point) -> i32:\n    match s:\n        case Point() if a.bump() > 1:  # ERR a guard cannot change anything\n            return 1\n        case _:\n            return 2",
        "def f() -> i32:\n    a = box(1)\n    v = borrow_mut(a.it())\n    a.n = 1  # ERR `v` still borrows `a`\n    return v.n",
        "def f() -> i32:\n    a = box(1)\n    v = borrow_mut(a.it())\n    a = box(2)  # ERR `v` still borrows `a`\n    return v.n",
        "def f() -> i32:\n    a = box(1)\n    v = borrow_mut(a.it())\n    consume(a)  # ERR `v` still borrows `a`\n    return v.n",
        "def f(t: mut[Two]) -> i32:\n    v = borrow_mut(first(t))\n    w = borrow_mut(v.it())\n    t.at.x = 1  # ERR `w` still borrows `t`\n    return w.n",
        "def f() -> mut[Box]:\n    a = box(1)\n    return a.it()  # ERR `a` does not outlive this call",
        "def f() -> mut[Box]:\n    return box(1).it()  # ERR does not outlive the call",
        "def f(a: Box) -> mut[Box]:\n    return a  # ERR `a` does not outlive this call",
        "def f(t: mut[Two]) -> bool:\n    v = borrow_mut(first(t))\n    return t.at == Point(v.n, 1)  # ERR `v` still borrows `t`",
        "def f(a: ref[Box]) -> mut[Box]:\n    return a  # ERR `a` is a read-only borrow",
        "def f() -> mut[Box]:\n    m = two()\n    b = borrow_mut(m.one)\n    return b  # ERR `m` does not outlive this call",
        // What is read before something is lent is no matter by then.
        "class Made:\n    n: i32\n    p: Point\n    def __init__(self, n: i32, p: Point) -> None:\n        self.n = n\n        self.p = p\ndef f(t: mut[Two]) -> None:\n    v = borrow_mut(first(t))\n    m = Made(v.n, t.at)\n    w = borrow_mut(first(t))\n    m = Made(w.n, copy(t.at))",
        "def f(a: mut[Box]) -> i32:\n    n: i32 = 0\n    v = borrow_mut(a.it())\n    while n < 3:\n        n += v.n\n        a.bump()  # ERR `v` still borrows `a`\n    return n",
        "def f(t: mut[Two]) -> mut[Box]:  # ERR not every path returns a `Box`\n    if t.at.x > 0:\n        return t.one",
        "def f(t: ref[Two]) -> i32:\n    b = t.one  # ERR cannot move out of a borrow\n    return 0",
        "def f() -> i32:\n    t = two()\n    b = t.one  # ERR cannot move a part out\n    return 0",
        "def f(t: mut[Two]) -> None:\n    first(t).n = 1  # ERR call this first, as in `x = borrow_mut(..)`",
        "def f() -> None:\n    box(1).n = 1  # ERR this cannot be assigned",
        "def f(p: Point | None) -> i32:\n    return p.x  # ERR this is a `Point | None`; check that it is not `None` first",
        "def f(p: Point) -> bool:\n    return p is None  # ERR a `Point` is never `None`",
        "def f(p: Shape) -> bool:\n    return p == p  # ERR values cannot be compared this way",
        "def f(p: Point) -> bool:\n    return p < p  # ERR `Point` values cannot be compared this way",
        "class E(Enum):\n    A = 1\n    A = 2  # ERR `A` is declared twice",
        "class E(Enum):\n    A = 1\n    B = 1  # ERR two members have this value",
        "class E(Enum):  # ERR an enum needs a member\n    pass",
        "class E(Enum):\n    A = auto()\ndef f(b: bool) -> bool:\n    return E(b) is None  # ERR `E` takes an integer, not a `bool`",
        "@derive(Copy)  # ERR `C.b` is not Copy\n@dataclass\nclass C:\n    b: Box",
        "@dataclass\nclass C:  # ERR `C` contains itself\n    c: C | None",
        "@dataclass\nclass C:\n    n: i32\n    def __init__(self) -> None:  # ERR this class already has an `__init__`\n        self.n = 1",
        "def f() -> i32:\n    return box(1).__init__()  # ERR `Box` has no `__init__`",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 1\ndef f() -> None:\n    C().__init__()  # ERR only making a value calls `__init__`",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 1\n    @staticmethod\n    def go() -> i32:\n        return 1\ndef f() -> i32:\n    return C().go()  # ERR this has no `self`; write `C.go(..)`",
        "def f(b: mut[Box]) -> i32:\n    return Box.bump(b)  # ERR call a method on a value, not on its class",
        "@export\ndef f(b: Box) -> i32:  # ERR each call would use this up; write `ref[Box]`\n    return 0",
        "def f() -> None:\n    a: Point = Point(1)  # ERR `y` is missing",
        "def f(n: i32) -> i32:\n    match n:  # ERR needs a `case _`\n        case x if x > 1:\n            return x\n        case 1:\n            return 1",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

/// What the borrow checker must not refuse.
#[test]
fn sound_programs_are_accepted() {
    let cases = [
        // A loan ends with its last use.
        (
            "a = box(1)\nv = borrow_mut(a.it())\nn = v.n\na.bump()\nreturn a.n",
            2,
        ),
        // One that is replaced holds nothing from before.
        (
            "a = box(1)\nb = box(5)\nv = borrow_mut(a)\nv = borrow_mut(b)\na.bump()\nreturn a.n + v.n",
            7,
        ),
        (
            "a = box(1)\nv = borrow_mut(a.it())\nn: i32 = 0\nwhile n < 6:\n    n += v.n + 1\n    a.bump()\n    v = borrow_mut(a.it())\nreturn a.n",
            4,
        ),
        // Different fields do not conflict.
        (
            "t = two()\nv = borrow_mut(t.one)\nt.two.n = 7\nv.n = 3\nreturn t.two.n * 10 + t.one.n",
            73,
        ),
        // Assigning again after a move is fine, in a loop too.
        (
            "a = box(1)\nn: i32 = 0\nwhile n < 6:\n    n += consume(a)\n    a = box(n + 1)\nreturn a.n",
            8,
        ),
        // A move on a path that leaves.
        (
            "a = box(1)\nif a.n == 2:\n    return consume(a)\nreturn a.n",
            1,
        ),
        ("a = box(1)\nb = copy(a)\nb.n = 9\nreturn a.n", 1),
        // The receiver is lent after the arguments are read.
        ("a = box(4)\na.add(a.n)\na.add(a.bump())\nreturn a.n", 18),
        ("a = box(1)\nreset(a)\nreset(box(2))\nreturn a.n", 0),
        // Only one side runs.
        (
            "a = box(1)\nc = a.n == 1\nv = borrow_mut(a)\nreturn a.n if c else v.n",
            1,
        ),
        // What a value is made of can come from what it replaces.
        (
            "p = Point(1, 2)\np = Point(p.y, p.x)\nreturn p.x * 10 + p.y",
            21,
        ),
        ("a = box(1)\na = a\nreturn a.n", 1),
        (
            "a = box(1)\nb = borrow_mut(a)\na = Box(b.n + 4, 0)\nreturn a.n",
            5,
        ),
        (
            "t = two()\nt.at = Point(t.at.y, t.at.x)\nreturn t.at.x * 10 + t.at.y",
            43,
        ),
        (
            "t = two()\nb = borrow_mut(first(t).it())\nb.n = 6\nreturn t.one.n",
            6,
        ),
    ];
    for (body, expected) in cases {
        let body: String = body.lines().map(|line| format!("    {line}\n")).collect();
        let source = format!("{HEAD}def test() -> i32:\n{body}");
        assert_eq!(Program::new(&source).int("test", &[]), expected, "{body}");
    }
}

/// Everything happens in the order it is written.
#[test]
fn calls_change_things_in_order() {
    let source = "
def tick(p: mut[Point]) -> i32:
    p.x += 1
    return p.x

def sums() -> i32:
    p = Point(1, 0)
    return p.x * 100 + tick(p) * 10 + p.x

def compared() -> bool:
    p = Point(1, 0)
    return p.x == tick(p)

def three(a: i32, b: i32, c: i32) -> i32:
    return a * 100 + b * 10 + c

def args() -> i32:
    p = Point(1, 0)
    return three(p.x, tick(p), p.x)

def watch(before: Point, p: mut[Point]) -> i32:
    p.x = 50
    return before.x

def copies() -> i32:
    p = Point(1, 0)
    return watch(p, p)

def later(before: Point, n: i32) -> i32:
    return before.x * 10 + n

def copies_before() -> i32:
    p = Point(1, 0)
    return later(p, tick(p))

@dataclass
class Once:
    x: i32

def finish(p: Once) -> i32:
    p.x += 1
    return p.x

def read_then_moved() -> i32:
    p = Once(1)
    return p.x * 100 + finish(p) * 10

def passed_then_moved() -> i32:
    p = Once(1)
    return three(p.x, finish(p), 0)

def whole() -> bool:
    p = Point(1, 0)
    return p == Point(tick(p), 0)

@dataclass
class Moving:
    n: i32

def grow(m: mut[Moving]) -> i32:
    m.n += 1
    return m.n

def whole_moving() -> bool:
    m = Moving(1)
    return m == Moving(grow(m))

def shorts() -> i32:
    p = Point(1, 0)
    if p.x == 2 and tick(p) > 0:
        return 0
    if p.x == 1 or tick(p) > 0:
        return p.x
    return -1

def owned(p: Point) -> i32:
    p = Point(9, p.y)
    return p.x

def own_copies() -> i32:
    p = Point(1, 0)
    return owned(p) * 10 + p.x
";
    let mut program = Program::new(&format!("{HEAD}{source}"));
    for (name, expected) in [
        ("sums", 122),
        ("compared", 0),
        ("args", 122),
        ("copies", 1),
        ("copies_before", 12),
        ("read_then_moved", 120),
        ("passed_then_moved", 120),
        ("whole", 0),
        ("whole_moving", 0),
        ("shorts", 1),
        ("own_copies", 91),
    ] {
        assert_eq!(program.int(name, &[]), expected, "{name}");
    }
}

#[test]
fn matching() {
    let source = "
def shape(kind: i32, n: i32) -> Shape:
    if kind == 0:
        return Point(n, n + 1)
    if kind == 1:
        return Line(a=Point(n, 0), b=Point(0, n * 2))
    return Empty()

def maybe(kind: i32, n: i32) -> Shape | None:
    if kind == 3:
        return None
    return shape(kind, n)

def total(kind: i32, n: i32) -> i32:
    match shape(kind, n):
        case Point(x, y):
            return x * 10 + y
        case Line(a=Point(x=x), b=b) if x > 5:
            return b.y
        case Line() as line:
            return -line.a.x
        case Empty():
            return 0

def optional(kind: i32, n: i32) -> i32:
    s = maybe(kind, n)
    result: i32 = 7
    match s:
        case None:
            result = -1
        case Point(3, _):
            result = 33
        case Point() | Line():
            result = 44
        case _:
            pass
    return result

def passed(p: Point | None) -> i32:
    match p:
        case Point(x=x):
            return x
        case None:
            return -1

def passes(kind: i32) -> i32:
    return passed(Point(5, 6)) if kind == 0 else passed(None)

def number(n: i32) -> i32:
    match n:
        case 0 | 1:
            return 10
        case -3:
            return 20
        case other if other > 100:
            return other
        case _:
            return 30

def flag(n: i32) -> i32:
    match n > 0:
        case True:
            return 1
        case False:
            return 0

class Color(Enum):
    RED = 2
    BLUE = 900

def color(n: i32) -> i32:
    match Color.RED if n == 0 else Color.BLUE:
        case Color.RED:
            return 1
        case Color.BLUE:
            return 2

def same(n: i32) -> bool:
    return Line(Point(1, 2), Point(3, n)) == Line(Point(1, 2), Point(3, 4))
";
    let mut program = Program::new(&format!("{HEAD}{source}"));
    for (name, args, expected) in [
        ("total", &[0, 3][..], 34),
        ("total", &[1, 6], 12),
        ("total", &[1, 5], -5),
        ("total", &[2, 0], 0),
        ("optional", &[3, 0], -1),
        ("optional", &[0, 3], 33),
        ("optional", &[0, 4], 44),
        ("optional", &[1, 3], 44),
        ("optional", &[2, 0], 7),
        ("number", &[0], 10),
        ("number", &[1], 10),
        ("number", &[-3], 20),
        ("number", &[5], 30),
        ("number", &[101], 101),
        ("passes", &[0], 5),
        ("passes", &[1], -1),
        ("flag", &[0], 0),
        ("flag", &[1], 1),
        ("color", &[0], 1),
        ("color", &[1], 2),
        ("same", &[4], 1),
        ("same", &[5], 0),
    ] {
        assert_eq!(program.int(name, args), expected, "{name}{args:?}");
    }
}

/// As in Python, a guard that does not hold leaves its names set.
#[test]
fn a_guard_leaves_its_names() {
    let mut program = Program::new(
        "def f(n: i32) -> i32:
    x: i32 = 7
    match n:
        case x if x > 5:
            return x * 10
        case 3:
            return x
        case _:
            pass
    return x + 100
",
    );
    let found = [9, 3, 4].map(|n| program.int("f", &[n]));
    assert_eq!(found, [90, 3, 104]);
}

#[test]
fn classes_with_methods() {
    let mut program = Program::new(
        "
class Counter:
    n: i32
    step: i32

    def __init__(self, step: i32, start: i32 = 5) -> None:
        self.step = step
        if start > 10:
            self.n = 10
        else:
            self.n = start

    def next(self: mut[Self]) -> i32:
        self.n += self.step
        return self.n

    def peek(self) -> i32:
        return self.n

class Pair:
    left: Counter
    right: Counter | None

    def __init__(self) -> None:
        self.left = Counter(1)
        self.right = Counter(2, start=99)

def counted() -> i32:
    p = Pair()
    p.left.next()
    p.left.next()
    return p.left.peek()

def started() -> i32:
    return Counter(3, 50).next()
",
    );
    assert_eq!(program.int("counted", &[]), 7);
    assert_eq!(program.int("started", &[]), 13);
}

#[test]
fn enums() {
    let mut program = Program::new(
        "
class Mode(Enum):
    IDLE = auto()
    RUN = 5
    BIG = 300

@dataclass
class S:
    mode: Mode = Mode.RUN
    last: Mode | None = None

def number(n: i32) -> i32:
    mode = Mode(n)
    if mode is None:
        return -1
    return i32(mode)

def narrow(n: u8) -> i32:
    mode = Mode(n)
    return -1 if mode is None else i32(mode)

def stored(n: i32) -> i32:
    s = S()
    s.last = s.mode
    s.mode = Mode.BIG
    last = s.last
    if last is None or last != Mode.RUN:
        return 0
    return i32(s.mode) + i32(last)
",
    );
    let found = [0, 1, 5, 300, 301].map(|n| program.int("number", &[n]));
    assert_eq!(found, [-1, 1, 5, 300, -1]);
    assert_eq!([5, 44].map(|n| program.int("narrow", &[n])), [5, -1]);
    assert_eq!(program.int("stored", &[0]), 305);
}

#[test]
fn a_name_for_a_whole_and_its_part() {
    let mut program = Program::new(
        "
@derive(Copy)
@dataclass
class Inner:
    a: i32

@derive(Copy)
@dataclass
class Outer:
    inner: Inner

@derive(Copy)
@dataclass
class Other:
    b: i32

def test_as() -> i32:
    x: Outer | Other = Outer(Inner(10))
    match x:
        case Outer(inner=i) as o:
            j = copy(i)
            j.a = 50
            return o.inner.a * 100 + j.a
        case Other(_):
            return 0
",
    );
    assert_eq!(program.int("test_as", &[]), 1050);
    let source = "
class Inner:
    a: i32

    def __init__(self, a: i32) -> None:
        self.a = a

class Outer:
    inner: Inner

    def __init__(self) -> None:
        self.inner = Inner(1)

class Other:
    b: i32

    def __init__(self) -> None:
        self.b = 2

def f() -> i32:
    x: Outer | Other = Outer()
    match x:
        case Outer(inner=i) as o:
            return i.a + o.inner.a
        case Other(_):
            return 0
";
    let found = errors(source);
    let moved = |error: &String| error.contains("is not Copy, and a case cannot move it yet");
    assert!(found.len() == 2 && found.iter().all(moved), "{found:#?}");
    // Nothing else has this one, but the names still overlap.
    let found = errors(&source.replace("match x", "match copy(x)"));
    let both = |error: &String| error.contains("cannot bind `o` together with inner captures");
    assert!(found.len() == 1 && found.iter().all(both), "{found:#?}");
}

/// Passing an `A` to an `A | B` that is only read does not move it.
#[test]
fn a_union_is_read() {
    let mut program = Program::new(
        "
@dataclass
class A:
    n: i32

@dataclass
class B:
    n: i32

def read_union(u: ref[A | B]) -> i32:
    match u:
        case A(n=n):
            return n
        case B(n=n):
            return n

def test_union_borrow() -> i32:
    a = A(7)
    first = read_union(a)
    return first * 10 + a.n
",
    );
    assert_eq!(program.int("test_union_borrow", &[]), 77);
}

#[test]
fn optionals() {
    let mut program = Program::new(
        "
def half(x: i32) -> i32 | None:
    if x % 2 == 0:
        return x // 2
    return None

def or_zero(x: i32 | None) -> i32:
    return 0 if x is None else x

def quarter(x: i32) -> i32:
    h = half(x)
    if h is None:
        return -1
    q = half(h)
    if q is None:
        q = 100
    return q

def passed(x: i32) -> i32:
    return or_zero(half(x)) + or_zero(None) + or_zero(7)

@dataclass
class Holder:
    at: Point | None
    n: i32 | None

@dataclass
class Point:
    x: i32

def x_of(p: ref[Point] | None) -> i32:
    return -1 if p is None else p.x

def kept(p: ref[Point] | None, n: i32 | None) -> i32:
    h = Holder(copy(p), n)
    return x_of(h.at) * 100 + or_zero(h.n) * 10 + x_of(p)

def held(x: i32) -> i32:
    p = Point(x)
    return kept(p, half(x)) + kept(None, 3)
",
    );
    assert_eq!(
        [12, 6, 5].map(|x| program.int("quarter", &[x])),
        [3, 100, -1]
    );
    assert_eq!([12, 5].map(|x| program.int("passed", &[x])), [13, 7]);
    assert_eq!(
        [4, 5].map(|x| program.int("held", &[x])),
        [424 - 71, 505 - 71]
    );
}

/// An optional can be used as a value only where it cannot be `None`. A
/// mistake here would read memory that nothing set.
#[test]
fn an_optional_is_used_only_where_it_is_there() {
    let body = |lines: &str| format!("def f(x: i32 | None, c: bool) -> i32:\n{lines}\n");
    let present = [
        "    if x is not None:\n        return x\n    return 0",
        "    if x is None:\n        return 0\n    return x",
        "    if x is None or c:\n        return 0\n    return x",
        "    if x is not None and c:\n        return x\n    return 0",
        "    if not (x is None or c):\n        return x\n    return 0",
        "    if not (x is None):\n        return x\n    return 0",
        "    return 0 if x is None else x",
        "    y: i32 | None = 1 if c else 2\n    return y",
        "    y: i32 | None = None\n    y = 1\n    return y",
        "    y: i32 | None = None\n    if c:\n        y = 1\n    else:\n        y = 2\n    return y",
    ];
    for lines in present {
        assert_eq!(errors(&body(lines)), [""; 0], "{lines}");
    }
    let absent = [
        "    return x",
        "    if x is None:\n        return x\n    return 0",
        "    if x is not None:\n        return 0\n    return x",
        "    if x is not None or c:\n        return x\n    return 0",
        "    if c or x is not None:\n        return x\n    return 0",
        "    if x is None and c:\n        return 0\n    return x",
        "    if c and x is None:\n        return 0\n    return x",
        "    if not (x is None and c):\n        return x\n    return 0",
        "    if not (x is not None or c):\n        return x\n    return 0",
        "    if not (x is not None):\n        return x\n    return 0",
        "    if x is not None and c:\n        return 0\n    return x",
        "    if x is None or c:\n        return x\n    return 0",
        "    return x if x is None else 0",
        "    if x is not None:\n        pass\n    return x",
        "    y: i32 | None = 1 if c else None\n    return y",
        "    y: i32 | None = None if c else 1\n    return y",
        "    y: i32 | None = (1 if c else 2) if c else None\n    return y",
        "    y: i32 | None = (None if c else 2) if c else 1\n    return y",
        "    y: i32 | None = x if c else 1\n    return y",
        "    y: i32 | None = 1\n    if c:\n        y = None\n    return y",
        "    y: i32 | None = 1\n    while c:\n        y = None\n    return y",
    ];
    for lines in absent {
        let errors = errors(&body(lines));
        assert!(
            errors.iter().any(|e| e.contains("None")),
            "{lines}: {errors:?}"
        );
    }
}

/// In Python, a name in a `case` stands for what was matched, so a change to it
/// changes that. Here it is a copy, so such a change is refused.
#[test]
fn a_case_does_not_change_a_copy() {
    const HEAD: &str = "
@derive(Copy)
@dataclass
class Idle:
    n: i32

    def bump(self: mut[Self]) -> None:
        self.n += 1

@derive(Copy)
@dataclass
class Spot:
    at: Idle
    m: i32

@dataclass
class S:
    mode: Idle | Spot

def bump(a: mut[Idle]) -> None:
    a.n += 1

def make() -> Idle | Spot:
    return Idle(1)

";
    let program = |body: &str| {
        let body = body.replace('\n', "\n    ");
        format!("{HEAD}def f(s: mut[S]) -> i32:\n    {body}\n    return 0\n")
    };
    let copy = |name: &str| {
        format!(
            "`{name}` is a copy that a `case` or a `for` made, so this would not change the original"
        )
    };
    for (body, name) in [
        (
            "match s.mode:\n    case Idle() as a:\n        a.n += 1\n    case _:\n        pass",
            "a",
        ),
        (
            "match s.mode:\n    case Idle() as a:\n        a.n = 1\n    case _:\n        pass",
            "a",
        ),
        (
            "match s.mode:\n    case Idle() as a:\n        a.bump()\n    case _:\n        pass",
            "a",
        ),
        (
            "match s.mode:\n    case Idle() as a:\n        bump(a)\n    case _:\n        pass",
            "a",
        ),
        (
            "match s.mode:\n    case Spot(at=a):\n        a.n = 1\n    case _:\n        pass",
            "a",
        ),
        (
            "match s.mode:\n    case Spot() as p:\n        p.at.n = 1\n    case _:\n        pass",
            "p",
        ),
        // One of these is a part of the other.
        (
            "match make():\n    case Spot(at=a) as p:\n        a.n = 1\n    case _:\n        pass",
            "a",
        ),
        (
            "match make():\n    case Spot(at=a) as p:\n        p.at.n = 1\n    case _:\n        pass",
            "p",
        ),
        // It may still be the copy.
        (
            "a = Idle(0)\nmatch s.mode:\n    case Idle() as a:\n        pass\n    case _:\n        pass\na.n = 1",
            "a",
        ),
    ] {
        let source = program(body);
        let found = errors(&source);
        let wanted = copy(name);
        assert!(
            found.len() == 1 && found[0].contains(&wanted),
            "{body}\n{found:#?}"
        );
    }
    for (body, wanted) in [
        // A new value for the name changes nothing else in Python either.
        (
            "match s.mode:\n    case Idle(n=n):\n        n += 1\n        return n\n    case _:\n        pass",
            6,
        ),
        (
            "match s.mode:\n    case Idle() as a:\n        a = Idle(8)\n        a.n += 1\n        return a.n\n    case _:\n        pass",
            9,
        ),
        (
            "match s.mode:\n    case Idle() as a:\n        b = copy(a)\n        b.n += 1\n        return b.n\n    case _:\n        pass",
            6,
        ),
        (
            "match s.mode:\n    case Idle() as a:\n        s.mode = Idle(a.n * 2)\n        return a.n\n    case _:\n        pass",
            5,
        ),
        // Nothing else has this one.
        (
            "match make():\n    case Idle() as a:\n        a.n += 1\n        return a.n\n    case _:\n        pass",
            2,
        ),
    ] {
        let source = program(body) + "\ndef g() -> i32:\n    s = S(Idle(5))\n    return f(s)\n";
        assert_eq!(Program::new(&source).int("g", &[]), wanted, "{body}");
    }
}

const BORROWED: &str = "
@derive(Copy)
@dataclass
class Point:
    x: i64
    y: i64

@dataclass
class Filter:
    gain: i64
    at: Point

    def bump(self: mut[Self], by: i64) -> i64:
        self.gain += by
        return self.gain

@dataclass
class Nav:
    one: Filter
    two: Filter
    count: i64
    maybe: Point | None

def filter(gain: i64) -> Filter:
    return Filter(gain, Point(gain, 2))

def nav() -> Nav:
    return Nav(filter(1), filter(2), 0, None)

def double(f: mut[Filter]) -> None:
    f.gain *= 2

";

#[test]
fn changes_reach_the_original() {
    for (body, wanted) in [
        (
            "f = borrow_mut(n.one)\n    f.gain = 7\n    return n.one.gain",
            7,
        ),
        (
            "f = borrow_mut(n.one)\n    f.gain += 7\n    f.gain *= 2\n    return n.one.gain",
            16,
        ),
        (
            "f = borrow_mut(n.one)\n    a = f.bump(4)\n    double(f)\n    return a * 100 + n.one.gain",
            510,
        ),
        (
            "f = borrow_mut(n.one)\n    p = borrow_mut(f.at)\n    p.y = 5\n    f.gain = p.y\n    return n.one.at.y * 10 + n.one.gain",
            55,
        ),
        (
            "f = borrow_mut(n.one)\n    f.gain = 3\n    n.one = filter(8)\n    return n.one.gain",
            8,
        ),
        (
            "f = borrow_mut(n.one)\n    p = f.at\n    g = copy(f)\n    f.at.x = 40\n    f.gain = 40\n    return p.x * 10 + g.gain",
            11,
        ),
        (
            "f: Filter = borrow_mut(n.one)\n    f.gain = 2\n    return n.one.gain",
            2,
        ),
        (
            "if c:\n        f = borrow_mut(n.one)\n    else:\n        f = borrow_mut(n.two)\n    f.gain = 70\n    return n.one.gain * 100 + n.two.gain",
            7002,
        ),
        (
            "f = borrow_mut(n.one)\n    f.gain = 3\n    f = borrow_mut(n.two)\n    f.gain = 4\n    return n.one.gain * 10 + n.two.gain",
            34,
        ),
    ] {
        let source = format!("{BORROWED}def test(c: bool) -> i64:\n    n = nav()\n    {body}\n");
        assert_eq!(Program::new(&source).int("test", &[1]), wanted, "{body}");
    }
}

#[test]
fn the_original_stays_lent() {
    let lent = "`f` still borrows `n.one`";
    for (body, line, wanted) in [
        (
            "f = borrow_mut(n.one)\n    x = n.one.gain\n    f.gain = x",
            4,
            lent,
        ),
        (
            "f = borrow_mut(n.one)\n    n.one.gain = 2\n    f.gain = 3",
            4,
            lent,
        ),
        (
            "f = borrow_mut(n.one)\n    n.one = filter(1)\n    return f.gain",
            4,
            lent,
        ),
        (
            "f = borrow_mut(n.one)\n    m = n\n    return f.gain",
            4,
            lent,
        ),
        (
            "f = borrow_mut(n.one)\n    g = borrow_mut(n.one)\n    f.gain = g.gain",
            4,
            lent,
        ),
        (
            "f = borrow_mut(n.one)\n    g = borrow_mut(n.one.at)\n    f.gain = g.x",
            4,
            lent,
        ),
        (
            "f = borrow_mut(n.one)\n    p = borrow_mut(f.at)\n    f.at.x = 1\n    p.x = 2",
            5,
            "`p` still borrows `f.at`",
        ),
        (
            "f = borrow_mut(n.one)\n    p = borrow_mut(f.at)\n    n.one.at.x = 1\n    p.x = 2",
            5,
            "still borrows",
        ),
    ] {
        let source = format!("def test(c: bool) -> i64:\n    n = nav()\n    {body}\n    return 0");
        let above = BORROWED.lines().count();
        let found = errors(&format!("{BORROWED}{source}"));
        let line = format!("{}: ", above + line);
        let ok = |error: &String| error.starts_with(&line) && error.contains(wanted);
        assert!(found.iter().any(ok), "{body}\n{line}\n{found:#?}");
    }
}

#[test]
fn some_things_cannot_be_borrowed() {
    for (body, wanted) in [
        (
            "f = borrow_mut(filter(1))",
            "`borrow_mut` needs something that has a name",
        ),
        (
            "f = borrow_mut(filter(1).at)",
            "`borrow_mut` needs something that has a name",
        ),
        (
            "f = borrow_mut(p)",
            "`p` is a read-only borrow; declare it `mut[Filter]`",
        ),
        (
            "f = borrow_mut(p.at)",
            "`p` is a read-only borrow; declare it `mut[Filter]`",
        ),
        ("f = borrow_mut()", ""),
        ("f = borrow_mut(n.one, n.one)", ""),
        (
            "double(borrow_mut(n.one))",
            "`borrow_mut` only works as in `name = borrow_mut(x)`",
        ),
        (
            "borrow_mut(n.one).gain = 1",
            "`borrow_mut` only works as in `name = borrow_mut(x)`",
        ),
        (
            "f = borrow_mut(n.one)\n    g = f",
            "cannot move out of a borrow",
        ),
        (
            "f: Point = borrow_mut(n.one)",
            "expected `Point`, found `Filter`",
        ),
        (
            "f = filter(1)\n    f = borrow_mut(n.one)",
            "`f` is already a `Filter`; use another name",
        ),
    ] {
        let source = format!(
            "{BORROWED}def test(c: bool, p: ref[Filter]) -> None:\n    n = nav()\n    {body}"
        );
        let found = errors(&source);
        let ok = found.len() == 1 && found[0].contains(wanted);
        assert!(ok, "{body}\n{found:#?}");
    }
    // A function of this name is still the one that is called.
    let source = "def borrow_mut(x: i64) -> i64:\n    return x\ndef f() -> i64:\n    y = borrow_mut(3)\n    return y";
    assert_eq!(errors(source), [""; 0]);
}

const VAULT: &str = "from dataclasses import dataclass

@dataclass
class Vault:
    open: i64
    _secret: i64 = 7

    def _peek(self) -> i64:
        return self._secret

    def look(self) -> i64:
        return self._peek() + self.open

    @staticmethod
    def _make() -> Vault:
        return Vault(1, _secret=2)

def make() -> Vault:
    v = Vault._make()
    v._secret += 1
    return v
";

#[test]
fn an_underscore_makes_a_name_private() {
    let beside_vault = |body: &str| {
        let source = format!("from vault import Vault, make\n\n@export\ndef f() -> i64:\n{body}");
        let mut compiler = Compiler::default();
        compiler.set_file("vault", VAULT);
        compiler.set_file("test", source);
        compiler
    };
    let compiler = beside_vault("    return Vault(3).look() * 100 + make().look()\n");
    let module = compiler.compile().expect("no errors");
    let mut host = Host::new(&module.wasm, None);
    let result = host.call("f", &[]).expect("no trap");
    assert_eq!(result.and_then(|value| value.i64()), Some(1004));
    for body in [
        "    return make()._secret\n",
        "    v = make()\n    v._secret = 1\n    return 0\n",
        "    return make()._peek()\n",
        "    return Vault._make().open\n",
        "    return Vault(1, _secret=2).open\n",
        "    return Vault(1, 2).open\n",
        "    match make():\n        case Vault(open=a, _secret=b):\n            return b\n",
    ] {
        let found = beside_vault(body).check();
        assert_eq!(found.len(), 1, "{body}: {found:#?}");
        let is_private = found[0].message.contains("is private to `vault`");
        assert!(is_private, "{body}: {found:#?}");
    }
}

#[test]
fn a_default_that_needs_itself_is_refused() {
    let found = errors(
        "@dataclass
class A:
    x: i32 = size(A())

def size(a: ref[A]) -> i32:
    return a.x

def f() -> i32:
    return A().x
",
    );
    assert!(found[0].contains("`x` needs its own value"), "{found:#?}");
}

/// One that cannot fit would trap on every call.
#[test]
fn values_too_large_for_the_stack_are_refused() {
    let source = |doublings: usize| {
        let mut text = String::from(
            "@derive(Copy)\n@dataclass\nclass C0:\n    n: i64\ndef c0() -> C0:\n    return C0(3)\n",
        );
        for i in 1..=doublings {
            let half = i - 1;
            text += &format!(
                "@derive(Copy)\n@dataclass\nclass C{i}:\n    a: C{half}\n    b: C{half}\n\
                 def c{i}() -> C{i}:\n    return C{i}(c{half}(), c{half}())\n"
            );
        }
        let path = ".b".repeat(doublings);
        text + &format!(
            "def f() -> i64:\n    c = c{doublings}()\n    c{path}.n += 1\n    return c{path}.n\n"
        )
    };
    assert_eq!(Program::new(&source(10)).int("f", &[]), 4);
    let found = errors(&source(13));
    let too_large = |error: &String| error.contains("KiB of stack");
    assert!(
        found.len() == 1 && found.iter().all(too_large),
        "{found:#?}"
    );
}

/// Only a field that is not set yet is made in place.
#[test]
fn making_a_field_again_can_read_the_old_one() {
    let source = "@derive(Copy)
@dataclass
class Pair:
    a: i32
    b: i32

class Holder:
    ab: Pair

    def __init__(self) -> None:
        self.ab = Pair(1, 2)
        self.ab = Pair(self.ab.b, self.ab.a)

    def swap(self: mut[Self]) -> None:
        self.ab = Pair(self.ab.b, self.ab.a)

def f() -> i32:
    p = Holder()
    once = p.ab.a * 10 + p.ab.b
    p.swap()
    return once * 100 + p.ab.a * 10 + p.ab.b
";
    assert_eq!(Program::new(source).int("f", &[]), 2112);
    let early = source.replacen("Pair(1, 2)", "Pair(1, self.ab.a)", 1);
    let found = errors(&early);
    assert!(
        found.len() == 1 && found[0].contains("is not set yet"),
        "{found:#?}"
    );
}

#[test]
fn tuples() {
    let source = "
from dataclasses import dataclass

@dataclass
class Box:
    n: i32

type Pair = tuple[i32, f64]

LIMITS: tuple[i32, i32] = (3, 40)

def halves(n: i32) -> tuple[i32, bool]:
    return n // 2, n % 2 == 1

def both(n: i32) -> tuple[Box, Box]:
    return Box(n), Box(n + 1)

def eat(b: Box) -> i32:
    return b.n

def bump(b: mut[Box]) -> i32:
    b.n += 1
    return b.n

def first(p: tuple[Box, i32] | None) -> i32:
    return -1 if p is None else p[0].n + p[1]

def swapped(a: i32, b: i32) -> i32:
    a2, b2 = a, b
    a2, b2 = b2, a2 + b2
    return a2 * 100 + b2

def parts(n: i32) -> i32:
    half, odd = halves(n)
    p: Pair = (half, 2)
    return p[0] * 10 + i32(p[-1]) + (100 if odd else 0) + LIMITS[1]

def moved(n: i32) -> i32:
    a, b = both(n)
    a, b = b, a
    return eat(a) * 10 + eat(b)

def nested(n: i32) -> i32:
    t = ((n, 2), (3.5, n > 0))
    (a, b), (c, d) = t
    u = (copy(t), 1)
    return a + b + i32(c * 2.0) + i32(d) + (1000 if u[0] == t else 0)

def in_place(n: i32) -> i32:
    t = both(n)
    bump(t[1])
    t[0].n += 5
    return t[0].n * 100 + t[1].n

def guarded(n: i32) -> i32:
    t = both(n)
    b = borrow_mut(t[0])
    match b.n:
        case 1 if t[0].n == 1:
            return 10
        case x:
            return x

def in_order(n: i32) -> i32:
    b = Box(n)
    x, y, z = b.n, bump(b), b.n
    return x * 100 + y * 10 + z

def fields(n: i32) -> i32:
    b, c = Box(n), Box(1)
    b.n, c.n = c.n, b.n
    return b.n * 10 + c.n

def optional(n: i32) -> i32:
    t: tuple[i32 | None, i32] = (None, 1) if n > 0 else (4, 5)
    missing = t[0] is None
    p: tuple[Box, i32] | None = (Box(n), 3)
    return first(p) * 10 + first(None) + (100 if missing else 0)

def settled(n: u8) -> u8:
    t = (250, 0.5)
    x, _ = t
    return x + n
";
    let mut program = Program::new(source);
    assert_eq!(program.int("swapped", &[3, 4]), 407);
    assert_eq!(program.int("parts", &[7]), 172);
    assert_eq!(program.int("moved", &[1]), 21);
    assert_eq!(program.int("nested", &[4]), 1014);
    assert_eq!(program.int("in_place", &[1]), 603);
    assert_eq!(program.int("in_order", &[1]), 122);
    assert_eq!(program.int("guarded", &[1]), 10);
    assert_eq!(program.int("guarded", &[2]), 2);
    assert_eq!(program.int("fields", &[5]), 15);
    assert_eq!(program.int("optional", &[2]), 149);
    assert_eq!(program.int("settled", &[7]), 1);
}

#[test]
fn bad_tuples_are_refused() {
    let head = "from dataclasses import dataclass\n@dataclass\nclass Box:\n    n: i32\n";
    let cases = [
        "def f(t: tuple[i32, i32]) -> i32:\n    return t[2]  # ERR this one has 2 parts",
        "def f(t: tuple[i32, i32]) -> i32:\n    return t[-3]  # ERR this one has 2 parts",
        "def f(t: tuple[i32, i32], n: i32) -> i32:\n    return t[n]  # ERR a tuple's index is a literal",
        "def f(n: i32) -> i32:\n    return n[0]  # ERR a `i32` cannot be indexed",
        "def f() -> None:\n    a, b = Box(1)  # ERR a `Box` does not unpack into 2 parts",
        "def f(t: tuple[i32, i32]) -> None:\n    a, b, c = t  # ERR a `tuple[i32, i32]` does not unpack into 3 parts",
        "def f() -> None:\n    t = (1, 2)\n    t[0] = 3  # ERR a tuple cannot be changed",
        "def f() -> None:\n    t = (1, 2)\n    t[0] += 3  # ERR a tuple cannot be changed",
        "def f() -> None:\n    t = (1, None)  # ERR a tuple cannot hold `None`",
        "def f() -> None:\n    t = (1,)  # ERR at least two parts",
        "def f(t: tuple[i32]) -> None:  # ERR at least two parts\n    pass",
        "def f(t: tuple[i32, None]) -> None:  # ERR cannot hold `None`\n    pass",
        "def f() -> tuple[i32, f64]:\n    return 1, True  # ERR expected `f64`, found `bool`",
        "def f(n: i64) -> tuple[i32, f64]:\n    t = (n, 0.5)\n    return t  # ERR expected `tuple[i32, f64]`, found `tuple[i64, f64]`",
        "def f() -> tuple[u8, i32]:\n    t = (300, 1)  # ERR 300 does not fit `u8`\n    return t",
        "def f(t: ref[tuple[Box, i32]]) -> None:\n    a, b = t  # ERR cannot move out of a borrow",
        "def f() -> None:\n    t = (Box(1), 2)\n    b = t[0]  # ERR cannot move a part out",
        "def f() -> None:\n    t = (Box(1), 2)\n    a, b = t\n    c = t[1]  # ERR `t` was already moved",
        "def f() -> bool:\n    return (1, 2) < (3, 4)  # ERR cannot be compared this way",
    ];
    let right = cases.iter().filter(|source| is_marked_right(head, source));
    assert_eq!(right.count(), cases.len());
}
