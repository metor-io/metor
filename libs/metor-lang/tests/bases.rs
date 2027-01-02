//! Classes that extend another, and type parameters that say which.

mod common;

use common::{Host, compile, errors};
use metor_lang::manifest::Type;
use wasmi::Val;

const SHAPES: &str = "from dataclasses import dataclass
from typing import Literal, dataclass_transform

@dataclass_transform(kw_only_default=True)
class Record:
    id: i64 = 5
    flag: bool = False

    def tag(self) -> i64:
        return self.id * 10

    def rename(self: mut[Self], id: i64) -> None:
        self.id = id
        self.flag = True

    @staticmethod
    def first() -> i64:
        return 1

class Point(Record):
    x: i64
    tiny: u8 = 9

    def total(self) -> i64:
        return self.id + self.x + self.tag()

class Named(Point):
    z: i64 = 2

@dataclass
class Reading[T]:
    value: T
    count: i64 = 3

    def read(self) -> T:
        return copy(self.value)

@dataclass
class Temp(Reading[i64]):
    room: i64 = 4

@dataclass
class Tagged[A, B](Reading[B]):
    tag: A

class Counter(Record):
    n: i64

    def __init__(self, n: i64) -> None:
        self.id = 100
        self.flag = False
        self.n = n

def newest[T: Record](a: T, b: T) -> T:
    if a.id < b.id:
        return copy(b)
    return copy(a)

class Shelf[T: Record, N: int = Literal[2]]:
    items: FixedList[T, N]

    def __init__(self) -> None:
        self.items = FixedList()

    def put(self: mut[Self], item: T) -> i64:
        self.items.append(copy(item))
        return item.tag()
";

fn run(body: &str) -> i64 {
    let source = format!("{SHAPES}\n@export\ndef test() -> i64:\n    {body}\n");
    let mut host: Host = compile(&[("test", &source)], "test");
    match host.call("test", &[]).expect("no trap") {
        Some(Val::I64(n)) => n,
        other => panic!("{other:?}"),
    }
}

/// What is wrong with `source` after the classes above, by its own lines.
fn refused(source: &str) -> Vec<String> {
    let before = SHAPES.lines().count();
    let found = errors(&format!("{SHAPES}{source}"));
    let found = found.iter().map(|error| {
        let (line, message) = error.split_once(": ").expect("a line");
        let line: usize = line.parse().expect("a number");
        format!("{}: {message}", line - before)
    });
    found.collect()
}

#[test]
fn fields_and_methods_come_from_the_base() {
    for (body, want) in [
        ("return Point(x=1).id", 5),
        ("return Point(x=1, id=7).total()", 78),
        ("return Named(x=1).total()", 56),
        ("return Named(x=1, z=8).z", 8),
        ("return Point.first() + Named.first()", 2),
        ("p = Named(x=1)\n    p.rename(3)\n    return p.total()", 34),
        // What changes the base leaves the rest alone.
        (
            "p = Point(x=1)\n    p.rename(3)\n    return i64(p.tiny) + p.x",
            10,
        ),
        ("return Counter(4).tag() + Counter(4).n", 1004),
        ("return Temp(8).read() + Temp(8).count", 11),
        ("return Temp(8, 1, 2).room", 2),
        ("t = Tagged(6, 1, 2.5)\n    return t.value + t.count", 7),
        ("t = Tagged(6, 1, 2.5)\n    return i64(t.tag * 2.0)", 5),
        ("return newest(Point(x=1, id=2), Point(x=8, id=3)).x", 8),
        (
            "s: Shelf[Point] = Shelf()\n    s.put(Point(x=1))\n    return s.put(Point(x=4, id=2)) + s.items[1].x",
            24,
        ),
        (
            "match Point(x=3):\n        case Point(id=i, x=x):\n            return i + x\n    return 0",
            8,
        ),
        (
            "if Point(x=1) == Point(x=1):\n        return 1\n    return 0",
            1,
        ),
        (
            "if Point(x=1) == Point(x=1, id=6):\n        return 1\n    return 0",
            0,
        ),
    ] {
        assert_eq!(run(body), want, "{body}");
    }
}

#[test]
fn the_manifest_names_every_base() {
    let source = format!("{SHAPES}\n@export\ndef f(a: Named, b: Temp) -> None:\n    pass\n");
    let host = compile(&[("test", &source)], "test");
    let mut params = host.manifest.functions[0].params.iter();
    let mut class = || match params.next().map(|param| &param.ty) {
        Some(Type::Class(class)) => class,
        other => panic!("{other:?}"),
    };
    let (named, temp) = (class(), class());
    assert_eq!(named.bases, ["test.Point", "test.Record"]);
    let fields: Vec<_> = named.fields.iter().map(|f| (&*f.name, f.offset)).collect();
    // `Record` keeps the padding at its end, and so does `Point`.
    let want = [("id", 0), ("flag", 8), ("x", 16), ("tiny", 24), ("z", 32)];
    assert_eq!(fields, want);
    assert_eq!(temp.bases, ["test.Reading[i64]"]);
}

#[test]
fn bad_bases_are_refused() {
    for (source, wanted) in [
        (
            "class A(Record, Point):\n    pass",
            "1: a class has at most one base",
        ),
        ("class A(i32):\n    pass", "1: only a class can be extended"),
        ("class A(Nope):\n    pass", "1: no type is named `Nope`"),
        ("class A(Reading):\n    pass", "1: say what `Reading` is of"),
        (
            "class A(Counter):\n    pass",
            "1: `Counter` has its own `__init__`",
        ),
        (
            "class A(Record):\n    id: i64 = 1",
            "2: `Record` already has a `id`",
        ),
        (
            "class A(Point):\n    id: i64 = 1",
            "2: `Record` already has a `id`",
        ),
        (
            "class A(Point):\n    def tag(self) -> i64:\n        return 1",
            "2: `Record` already has a `tag`",
        ),
        ("class A(A):\n    pass", "1: `A` extends itself"),
        (
            "def f(p: Point) -> i64:\n    return newest(p, Named(x=1)).id",
            "2: ",
        ),
        (
            "def g(r: Record) -> None:\n    pass\ndef f(p: Point) -> None:\n    g(p)",
            "4: expected `Record`",
        ),
        (
            "def f(n: i64) -> i64:\n    return newest(n, n)",
            "2: `newest` works on what extends `Record`, and `i64` does not",
        ),
        (
            "def f(s: Shelf[Reading[i64]]) -> None:\n    pass",
            "1: `Shelf` works on what extends `Record`, and `Reading[i64]` does not",
        ),
        (
            "def f[T: Record](a: T) -> i64:\n    return a.x",
            "2: `Record` has no `x`",
        ),
        (
            "def f() -> i64:\n    return Point(1, x=2).x",
            "2: write `id=`",
        ),
        ("def f() -> i64:\n    return Point().x", "2: `x` is missing"),
        (
            "@dataclass_transform(frozen_default=True)\nclass A:\n    pass",
            "1: this only takes `kw_only_default=True` or `False`",
        ),
    ] {
        let found = refused(source);
        assert!(
            found.len() == 1 && found[0].starts_with(wanted),
            "{source}\n{found:#?}"
        );
    }
    // Both report the circle, and nothing hangs.
    let circle =
        refused("class A(B):\n    pass\nclass B(A):\n    pass\ndef f() -> i64:\n    return A.go()");
    assert!(
        circle.iter().any(|e| e == "1: `A` extends itself"),
        "{circle:#?}"
    );
    assert!(
        circle.iter().any(|e| e == "3: `B` extends itself"),
        "{circle:#?}"
    );
}

/// Reading a class must not need that class to be read already.
#[test]
fn classes_can_name_themselves_in_bounds() {
    for (source, wanted) in [
        (
            "class A(Record):\n    x: Shelf[A]",
            vec!["1: `A` contains itself"],
        ),
        (
            "class A(Record):\n    x: Shelf[B]\nclass B(Record):\n    y: Shelf[A]",
            vec!["1: `A` contains itself", "3: `B` contains itself"],
        ),
        (
            "class Of[T: Record](Record):\n    n: i64\nclass A(Of[A]):\n    x: i64",
            vec![],
        ),
        (
            "class Of[T: Record]:\n    n: i64\nclass A(Record):\n    x: FixedList[Of[A], Literal[2]]",
            vec![],
        ),
        (
            "class Of[T: Record]:\n    n: i64\nclass A:\n    x: FixedList[Of[A], Literal[2]]",
            vec!["4: `Of` works on what extends `Record`, and `A` does not"],
        ),
    ] {
        assert_eq!(refused(source), wanted, "{source}");
    }
}
