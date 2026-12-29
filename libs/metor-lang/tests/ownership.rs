//! Borrows, moves, and the types that need them.

mod common;

use common::{Host, compile, errors, sample};
use wasmi::Val;

const PRELUDE: &str = "
from dataclasses import dataclass
from typing import Literal

type Bytes = FixedList[u8, Literal[8]]

@dataclass
class Box:
    n: i32
    bytes: Bytes

    def view(self) -> Slice[u8]:
        return self.bytes

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

    def finish(self: own[Self]) -> i32:
        self.n = 100
        return self.n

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

def box(n: i32) -> Box:
    return Box(n, FixedList())

def consume(b: own[Box]) -> i32:
    return b.n

def reset(b: mut[Box]) -> None:
    b.n = 0

def both(a: mut[Box], b: Box) -> i32:
    return a.n + b.n
";

fn run(source: &str) -> Host {
    compile(&[("test", &format!("{PRELUDE}\n{source}"))], "test")
}

fn int(host: &mut Host, name: &str, args: &[i32]) -> Option<i32> {
    let args: Vec<_> = args.iter().map(|x| Val::I32(*x)).collect();
    host.call(name, &args).ok().flatten().and_then(|v| v.i32())
}

/// Runs `test`, which takes nothing and returns an `i32`.
fn test(body: &str) -> Option<i32> {
    int(
        &mut run(&format!("def test() -> i32:\n{body}")),
        "test",
        &[],
    )
}

/// The sample gives each error its line and the text it must contain.
#[test]
fn every_rejected_line_is_refused() {
    let source = sample("rejected");
    let mut compiler = common::compiler();
    for name in ["contracts", "ubx", "rejected"] {
        compiler.set_file(name, sample(name));
    }
    let errors = compiler.check();
    let mut found = errors.iter();
    let marked = source.lines().enumerate();
    let mut count = 0;
    for (line, text) in marked.filter_map(|(i, l)| Some((i + 1, l.split_once("# ERR: ")?.1))) {
        let error = found
            .next()
            .unwrap_or_else(|| panic!("no error for {line}: {text}"));
        assert_eq!(
            (error.file.as_str(), error.line as usize),
            ("rejected", line),
            "{error}"
        );
        assert!(error.message.starts_with(text), "{error}\n{text}");
        count += 1;
    }
    assert_eq!((found.next(), count), (None, 13));
}

/// Each has one error, on the line marked `# ERR`, that has the text after it.
#[test]
fn unsound_programs_are_refused() {
    let cases = [
        // Moves.
        "def f() -> i32:\n    a = box(1)\n    while True:\n        consume(a)  # ERR `consume` took ownership of `a`",
        "def f(c: bool) -> i32:\n    a = box(1)\n    if c:\n        consume(a)\n    return a.n  # ERR `consume` took ownership of `a`",
        "def f() -> i32:\n    a = box(1)\n    n = a.finish()\n    return a.n  # ERR `finish` took ownership of `a`",
        "def f() -> i32:\n    a = box(1)\n    b = a\n    a.n = 3  # ERR `a` was moved to `b`\n    return b.n",
        "def f(a: own[Box]) -> Bytes:\n    return a.bytes  # ERR cannot move a part out",
        "def f(a: Box) -> Box:\n    return a  # ERR cannot move out of a borrow",
        "def f(a: Box) -> i32:\n    return consume(a)  # ERR cannot move out of a borrow",
        "def f() -> i32:\n    a = box(1)\n    return both(a, a)  # ERR this call already borrows `a`",
        "def f(xs: FixedList[Box, Literal[2]]) -> Box:\n    return xs[0]  # ERR cannot move out of a borrow",
        // Writes.
        "def f(a: Box) -> i32:\n    return a.bump()  # ERR `bump` needs `mut[Box]`, but `a` is a read-only borrow",
        "def f(a: Box) -> bool:\n    return a.bytes.append(1)  # ERR `a` is a read-only borrow",
        "def f(xs: Slice[u8]) -> None:\n    xs[0] = 1  # ERR a `Slice` is read-only",
        "def f(xs: Slice[Box]) -> i32:\n    return xs[0].bump()  # ERR a `Slice` is read-only",
        "def f(n: mut[i32]) -> None:  # ERR holds fields or elements\n    pass",
        // Loans.
        "def f(a: mut[Box]) -> usize:\n    v = a.view()\n    a.n = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Box]) -> usize:\n    v = a.bytes[0:]\n    a.bytes.clear()  # ERR `v` still borrows `a.bytes`\n    return len(v)",
        "def f() -> usize:\n    a = box(1)\n    v = a.view()\n    a = box(2)  # ERR `v` still borrows `a`\n    return len(v)",
        "def f() -> usize:\n    a = box(1)\n    v = a.view()\n    consume(a)  # ERR `v` still borrows `a`\n    return len(v)",
        "def f() -> usize:\n    a = box(1)\n    v = a.view()\n    w = v[0:]\n    a.bump()  # ERR `w` still borrows `a`\n    return len(w)",
        // Borrowing from an element of a view borrows what the view looks at.
        "def f(a: mut[FixedList[Box, Literal[2]]]) -> usize:\n    v: Slice[Box] = a\n    w = v[0].view()\n    a.clear()  # ERR `w` still borrows `a`\n    return len(w)",
        "def f(a: mut[FixedList[Box, Literal[2]]]) -> usize:\n    v: Slice[Box] = a\n    w = v[0].bytes[1:]\n    a.clear()  # ERR `w` still borrows `a`\n    return len(w)",
        "def f() -> Slice[u8]:\n    a: FixedList[Box, Literal[2]] = FixedList()\n    v: Slice[Box] = a\n    return v[0].view()  # ERR `a` does not outlive this call",
        "def f(c: bool, p: Slice[u8]) -> usize:\n    a = box(1)\n    v = a.view() if c else p\n    a.bump()  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Box]) -> bool:\n    return a.bytes.extend(a.bytes)  # ERR this call already borrows `a.bytes`",
        "def f(a: mut[Box]) -> usize:\n    v: Slice[u8] = a.bytes\n    n: usize = 0\n    while n < 3:\n        n += len(v)\n        a.bump()  # ERR `v` still borrows `a.bytes`\n    return n",
        "def f(p: Slice[u8]) -> usize:\n    v = p\n    n: usize = 0\n    while n < 3:\n        a = box(1)  # ERR `v` still borrows `a`\n        n += len(v) + 1\n        v = a.view()\n    return n",
        "def f(p: Slice[u8]) -> usize:\n    v = p\n    n: usize = 0\n    while n < 3:\n        w = v\n        v = box(1).view()  # ERR `w` still borrows a value built here\n        n += len(w) + 1\n    return n",
        "def f(b: mut[Bytes]) -> None:\n    for x in b:\n        if x == 3:\n            b.clear()  # ERR the loop borrows `b`",
        // Views that outlive what they look at.
        "def f() -> Slice[u8]:\n    a = box(1)\n    return a.view()  # ERR `a` does not outlive this call",
        "def f() -> Slice[u8]:\n    return box(1).view()  # ERR does not outlive the call",
        "def f(a: own[Box]) -> Slice[u8]:\n    return a.bytes  # ERR `a` does not outlive this call",
        "def f(a: Array[u8, Literal[4]]) -> Slice[u8]:\n    return a[1:]  # ERR `a` does not outlive this call",
        "def f(a: mut[Slice[u8]]) -> None:  # ERR a `Slice[u8]` is always a read-only borrow\n    pass",
        // Classes.
        "class C:\n    n: i32\ndef f() -> None:\n    C()  # ERR `C` has neither `@dataclass` nor an `__init__`",
        "class C:\n    n: i32\n    m: i32\n    def __init__(self) -> None:  # ERR `self.m` is not set yet\n        self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = self.n + 1  # ERR `self.n` is not set yet",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n += 1  # ERR `self.n` is not set yet\n        self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.go()  # ERR `self.n` is not set yet\n        self.n = 0\n    def go(self) -> None:\n        pass",
        "class C:\n    n: i32\n    def __init__(self, c: bool) -> None:  # ERR `self.n` is not set yet\n        if c:\n            self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> i32:  # ERR `__init__` returns nothing\n        self.n = 0\n        return 1",
        "def f(a: Box) -> None:\n    v = copy(a.view())  # ERR a view cannot be copied",
        "type Size = Literal[4]\ndef f(x: Size) -> None:  # ERR `Size` is a size, not a type\n    pass",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    def go() -> None:  # ERR a method's first parameter is `self`\n        pass",
        "def f(b: Box) -> None:\n    b.nope()  # ERR `Box` has no `nope`",
        "@mut  # ERR write `self: mut[Self]`\ndef f() -> None:\n    pass",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    @own  # ERR write `self: own[Self]`\n    def go(self) -> None:\n        pass",
        "class C:\n    n: i32\n    def __init__(self: mut[Self]) -> None:  # ERR leave its type out\n        self.n = 0",
        "class C:\n    n: i32\n    def __init__(self) -> None:\n        self.n = 0\n    def go(self: mut[C]) -> None:  # ERR or has no type\n        self.n = 1",
        // Types.
        "type A = B  # ERR `A` names itself\ntype B = Point | A  # ERR `B` names itself",
        "type A = Point | i32  # ERR a union holds classes",
        "type A = Point | Point  # ERR `Point` appears twice",
        // Patterns.
        "def f(s: Shape) -> i32:\n    match s:  # ERR needs a `case Empty()`\n        case Point():\n            return 1\n        case Line():\n            return 2",
        "def f(s: Shape) -> i32:\n    match s:  # ERR needs a `case Point()`\n        case Point(x=1):\n            return 1\n        case Line() | Empty():\n            return 2",
        "def f(s: Point | None) -> i32:\n    match s:  # ERR needs a `case None`\n        case Point(x):\n            return x",
        "def f(s: Shape) -> i32:\n    match s:\n        case Box():  # ERR is never a `Box`\n            return 1",
        "def f(s: Point) -> i32:\n    match s:\n        case _:\n            return 1\n        case Point():  # ERR an earlier case takes everything\n            return 2",
        "def f(s: Point) -> i32:\n    match s:\n        case Point(z=1):  # ERR `Point` has no `z`\n            return 1\n        case _:\n            return 2",
        "def f(a: mut[Box], s: Point) -> i32:\n    match s:\n        case Point() if a.bump() > 1:  # ERR a guard cannot change anything\n            return 1\n        case _:\n            return 2",
        // Sequences.
        "def f(b: mut[Box], xs: mut[Array[i32, Literal[2]]]) -> None:\n    xs[usize(b.n)] += b.bump()  # ERR work out this index first",
        "def f(xs: Array[u8, Literal[4]]) -> usize:\n    return len(xs[3:2])  # ERR out of order or past the end",
        "def f(xs: Array[u8, Literal[4]]) -> usize:\n    return len(xs[0:5])  # ERR out of order or past the end",
        "def f(xs: Array[u8, Literal[4]]) -> u16:\n    return u16.from_le_bytes(xs)  # ERR a `u16` is 2 bytes",
        "def f(t: tuple[i32, i32]) -> i32:\n    return t[2]  # ERR this one has 2 parts",
        "def f() -> i32:\n    a, b = Point(1, 2)  # ERR does not unpack into 2 parts\n    return 0",
        "def f(b: mut[Box], xs: mut[Array[i32, Literal[2]]]) -> None:\n    xs[usize(b.bump())] += 1  # ERR call this first",
    ];
    let offset = PRELUDE.lines().count() + 2;
    for source in cases {
        let whole = format!("{PRELUDE}\n{source}");
        let marked = source.lines().enumerate();
        let expected: Vec<_> = marked
            .filter_map(|(i, l)| Some((offset + i, l.split_once("# ERR ")?.1)))
            .collect();
        let found = errors(&whole);
        assert_eq!(found.len(), expected.len(), "{source}\n{found:#?}");
        for (error, (line, text)) in found.iter().zip(expected) {
            let ok = error.contains(text) && error.starts_with(&format!("{line}: "));
            assert!(ok, "expected {line}: {text}\n{source}\n{found:#?}");
        }
    }
}

/// What the borrow checker must not refuse.
#[test]
fn sound_programs_are_accepted() {
    let cases = [
        // A view's loan ends with its last use.
        (
            "a = box(1)\nv = a.view()\nn = len(v)\na.bump()\nreturn a.n",
            2,
        ),
        // One that is replaced holds nothing from before.
        (
            "a = box(1)\nb = box(5)\nv = a.view()\nv = b.view()\na.bump()\nreturn a.n + i32(len(v))",
            2,
        ),
        // It is replaced here before what it looked at changes.
        (
            "a = box(1)\nv = a.view()\nn: i32 = 0\nwhile n < 3:\n    n += i32(len(v)) + 1\n    a.bump()\n    v = a.view()\nreturn a.n",
            4,
        ),
        // Different fields do not conflict.
        (
            "a = box(1)\nv: Slice[u8] = a.bytes\na.n = 7\nreturn a.n + i32(len(v))",
            7,
        ),
        // Assigning again after a move is fine, in a loop too.
        (
            "a = box(1)\nn: i32 = 0\nwhile n < 6:\n    n += consume(a)\n    a = box(n + 1)\nreturn a.n",
            8,
        ),
        (
            "a = box(1)\nb = box(2)\nv: Slice[u8] = a.bytes if a.n > 1 else b.bytes\nn = len(v)\na.bump()\nreturn a.n",
            2,
        ),
        // A move on a path that leaves.
        (
            "a = box(1)\nif a.n == 2:\n    return consume(a)\nreturn a.n",
            1,
        ),
        ("a = box(1)\nb = copy(a)\nb.n = 9\nreturn a.n", 1),
        // A loop's loan ends if the loop does.
        (
            "a = box(3)\na.bytes.append(1)\na.bytes.append(2)\nfor x in a.bytes:\n    a.n = 5\n    if x == 1:\n        a.bytes.clear()\n        break\nreturn a.n + i32(len(a.bytes))",
            5,
        ),
        // The receiver is lent after the arguments are read.
        (
            "a = box(1)\na.bytes.append(7)\na.bytes.remove_prefix(len(a.bytes))\nreturn i32(len(a.bytes))",
            0,
        ),
        ("a = box(1)\nreset(a)\nreset(box(2))\nreturn a.n", 0),
    ];
    for (body, expected) in cases {
        let body: String = body.lines().map(|line| format!("    {line}\n")).collect();
        assert_eq!(test(&body), Some(expected), "{body}");
    }
}

/// Everything happens in the order it is written.
#[test]
fn calls_change_things_in_order() {
    let mut host = run("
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

def tuples() -> i32:
    p = Point(1, 0)
    a, b, c = p.x, tick(p), p.x
    return three(a, b, c)

@dataclass
class Once:
    x: i32

def finish(p: own[Once]) -> i32:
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

def bump_v(v: mut[Vec3]) -> f64:
    v[0] = 100.0
    return 1.0

def vectors() -> f64:
    v = vec3(1.0, 2.0, 3.0)
    w = v * bump_v(v)
    return w[0]

def owned(p: own[Point]) -> i32:
    p.x = 9
    return p.x

def own_copies() -> i32:
    p = Point(1, 0)
    return owned(p) * 10 + p.x
");
    for (name, expected) in [
        ("sums", 122),
        ("compared", 0),
        ("args", 122),
        ("copies", 1),
        ("copies_before", 12),
        ("tuples", 122),
        ("read_then_moved", 120),
        ("passed_then_moved", 120),
        ("whole", 0),
        ("whole_moving", 0),
        ("shorts", 1),
        ("own_copies", 91),
    ] {
        assert_eq!(int(&mut host, name, &[]), Some(expected), "{name}");
    }
    assert_eq!(host.f64("vectors", &[]), 1.0);
}

#[test]
fn matching() {
    let mut host = run("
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
");
    let mut two = |name, a, b| int(&mut host, name, &[a, b]);
    assert_eq!(
        [(0, 3), (1, 6), (1, 5), (2, 0)].map(|(k, n)| two("total", k, n)),
        [34, 12, -5, 0].map(Some)
    );
    let cases = [(3, 0), (0, 3), (0, 4), (1, 3), (2, 0)];
    assert_eq!(
        cases.map(|(k, n)| two("optional", k, n)),
        [-1, 33, 44, 44, 7].map(Some)
    );
    let mut one = |name, a| int(&mut host, name, &[a]);
    assert_eq!(
        [0, 1, -3, 5, 101].map(|n| one("number", n)),
        [10, 10, 20, 30, 101].map(Some)
    );
    assert_eq!([0, 1].map(|n| one("passes", n)), [5, -1].map(Some));
    assert_eq!([0, 1].map(|n| one("flag", n)), [0, 1].map(Some));
    assert_eq!([0, 1].map(|n| one("color", n)), [1, 2].map(Some));
    assert_eq!([4, 5].map(|n| one("same", n)), [1, 0].map(Some));
}

#[test]
fn sequences() {
    let mut host = run("
type Four = FixedList[i32, Literal[4]]

def filled(n: i32) -> Four:
    xs: Four = FixedList()
    i: i32 = 0
    while i < n:
        xs.append(i * i + 1)
        i += 1
    return xs

def length(n: i32) -> i32:
    return i32(len(filled(n)))

def sum(xs: Slice[i32]) -> i32:
    total: i32 = 0
    for x in xs:
        if x == 5:
            continue
        total += x
    return total

def ranged(xs: Slice[i32]) -> i32:
    total: i32 = 0
    for i in range(len(xs)):
        total = total * 10 + xs[i]
        i = 7
    return total

def part(n: i32, a: usize, b: usize) -> i32:
    xs = filled(n)
    return ranged(xs[a:b])

def tail(n: i32) -> i32:
    xs = filled(n)
    rest: Slice[i32] = xs
    total: i32 = 0
    while len(rest) > 0:
        total = total * 100 + rest[0]
        rest = rest[1:]
    return total

def summed(n: i32) -> i32:
    return sum(filled(n))

def removed(n: i32, k: usize) -> i32:
    xs = filled(n)
    xs.remove_prefix(k)
    return ranged(xs)

def extended(n: i32) -> i32:
    xs = filled(n)
    ys = filled(2)
    fits = xs.extend(ys)
    return ranged(xs) if fits else -i32(len(xs))

def past(n: i32, i: usize) -> i32:
    xs = filled(n)
    return xs[i]

def set(i: usize) -> i32:
    xs = filled(3)
    xs[i] = 7
    return ranged(xs)

def bytes(xs: Slice[u8]) -> i32:
    return i32(i16.from_le_bytes(xs[1:3]))
");
    let mut call = |name, args: &[i32]| int(&mut host, name, args);
    assert_eq!([0, 4, 5].map(|n| call("length", &[n])), [0, 4, 4].map(Some));
    // 1, 2, 5, 10, without the 5.
    assert_eq!(call("summed", &[4]), Some(13));
    let parts = [
        [3, 0, 3],
        [3, 1, 2],
        [3, 3, 3],
        [3, 2, 4],
        [3, 2, 1],
        [3, 0, -1],
    ];
    let found = parts.map(|args| call("part", &args));
    assert_eq!(found, [Some(125), Some(2), Some(0), None, None, None]);
    assert_eq!(call("tail", &[4]), Some(1_02_05_10));
    assert_eq!(
        [0, 1, 3, 4].map(|k| call("removed", &[3, k])),
        [Some(125), Some(25), Some(0), None]
    );
    assert_eq!(
        [0, 2, 3].map(|n| call("extended", &[n])),
        [12, 1212, -3].map(Some)
    );
    assert_eq!(
        [2, 3, -1].map(|i| call("past", &[3, i])),
        [Some(5), None, None]
    );
    assert_eq!(
        [0, 2, 3].map(|i| call("set", &[i])),
        [Some(725), Some(127), None]
    );
    let at = host.put(&[9, 0xFE, 0xFF, 9]) as i32;
    assert_eq!(
        [4, 2].map(|len| int(&mut host, "bytes", &[at, len])),
        [Some(-2), None]
    );
}

#[test]
fn classes_with_methods() {
    let mut host = run("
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

class Kept(State):
    counter: Counter = Counter(4)

class Out(Frame):
    n: i32

@system
def keeps(state: mut[Kept], now: Timestamp) -> Out:
    return Out(n=state.counter.next())
");
    assert_eq!(int(&mut host, "counted", &[]), Some(7));
    assert_eq!(int(&mut host, "started", &[]), Some(13));
    let system = common::Running::new(&mut host, "keeps");
    for n in [9_i32, 13] {
        let common::Step::Wrote(bytes) = system.step(&mut host, 0, &[]) else {
            panic!("no output");
        };
        assert_eq!(bytes[8..12], n.to_le_bytes());
    }
}

#[test]
fn ownership_and_borrow_regressions() {
    // `case O(inner=i) as o:` with Copy inner must not alias `o` when mutating a
    // copy of `i`.
    let copy_as = "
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
";
    let mut host = run(copy_as);
    assert_eq!(int(&mut host, "test_as", &[]), Some(1050));

    // Passing `A` to a read-only `A | B` parameter must not move `a`.
    let union_borrow = "
@dataclass
class A:
    n: i32

@dataclass
class B:
    n: i32

def read_union(u: A | B) -> i32:
    match u:
        case A(n=n):
            return n
        case B(n=n):
            return n

def test_union_borrow() -> i32:
    a = A(7)
    first = read_union(a)
    return first * 10 + a.n
";
    let mut host = run(union_borrow);
    assert_eq!(int(&mut host, "test_union_borrow", &[]), Some(77));

    // Partial move out of a list element must be refused.
    let partial_move = "
class Owned:
    n: i32

    def __init__(self, n: i32) -> None:
        self.n = n

def f() -> i32:
    xs: FixedList[Owned, Literal[2]] = FixedList()
    xs.append(Owned(1))
    a = xs[0]
    return a.n
";
    assert!(
        !errors(partial_move).is_empty(),
        "partial move from list must fail"
    );

    // Overlapping `as` capture of a non-Copy class must be refused.
    let non_copy_as = "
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
    assert!(
        !errors(non_copy_as).is_empty(),
        "overlapping non-Copy `as` capture must fail"
    );

    // Loop-carried slice borrowing a fresh temporary must be refused.
    let loop_temp = "
def make_arr(s: Slice[i32]) -> FixedList[i32, Literal[2]]:
    out: FixedList[i32, Literal[2]] = FixedList()
    out.append(s[0])
    return out

def f() -> i32:
    base: FixedList[i32, Literal[2]] = FixedList()
    base.append(1)
    s: Slice[i32] = base[:]
    for _ in range(3):
        s = make_arr(s)[:]
    return s[0]
";
    assert!(
        !errors(loop_temp).is_empty(),
        "loop-carried temp borrow must fail"
    );

    // Borrow checker scaling: 250 sequential `if`s must finish well under a second.
    let mut many_ifs = String::from("def f(c: bool, x: i32) -> i32:\n    n: i32 = x\n");
    for _ in 0..250 {
        many_ifs.push_str("    if c:\n        n += 1\n");
    }
    many_ifs.push_str("    return n\n");
    assert_eq!(errors(&many_ifs), Vec::<String>::new());
}

/// A list takes its type from the other side, which still runs after it.
#[test]
fn a_list_runs_before_what_gives_its_type() {
    let source = "
@dataclass
class S:
    n: i32
    v: Array[i32, Literal[2]]

def bump(s: mut[S]) -> Array[i32, Literal[2]]:
    s.n += 10
    s.v[0] += 10
    return s.v

def next(s: mut[S]) -> i32:
    s.n += 1
    return s.n

def reads() -> i32:
    s = S(1, [0, 0])
    r = [s.n, 1] + bump(s)
    return r[0]

def calls() -> i32:
    s = S(1, [0, 0])
    r = [next(s), 1] - bump(s)
    return r[0]

def later() -> i32:
    s = S(1, [5, 5])
    r = [bump(s)[0], 1] + s.v
    return r[0]

def same() -> i32:
    s = S(15, [5, 5])
    return 1 if [s.n, 5] == bump(s) else 0
";
    let mut host = compile(&[("test", source)], "test");
    for (name, want) in [("reads", 11), ("calls", -8), ("later", 30), ("same", 1)] {
        let result = host.call(name, &[]).expect("no trap");
        assert_eq!(result.and_then(|v| v.i32()), Some(want), "{name}");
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
    xs: Vec3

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
        format!("`{name}` is a copy that a `case` made, so this would not change the original")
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
            "match s.mode:\n    case Spot(xs=v):\n        v[0] = 1.0\n    case _:\n        pass",
            "v",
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
        let mut host = run(&source);
        assert_eq!(int(&mut host, "g", &[]), Some(wanted), "{body}");
    }
}
