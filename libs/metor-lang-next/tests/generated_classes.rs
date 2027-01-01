//! Random programs that make, move, lend, change, and match classes. Each has to
//! be refused by both compilers or by neither, and do the same in WASM, in the
//! interpreter, and as metor-lang compiles it.
//!
//! `METOR_PROGRAMS` sets how many there are, and `METOR_SEED` where they start.

mod common;

use std::fmt::Write;

use common::{Host, Random, number, save, without};
use metor_lang_next::Compiler;
use metor_lang_next::verify::{self, Stop};
use wasmi::Val;

/// In these, `INDEX` is the type of an index. A parameter is `own[..]` where
/// metor-lang needs that, and `ref[..]` where it leaves that out.
const HEAD: &str = "from dataclasses import dataclass
from enum import Enum

@dataclass
class Box:
    n: i32
    small: u8

    def bump(self: mut[Self], by: i32 = 1) -> i32:
        self.n += by
        return self.n

    def total(self) -> i32:
        return self.n * 3 + i32(self.small)

    def finish(self: own[Self]) -> i32:
        self.n += 100
        return self.n

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32 = 9

    def move(self: mut[Self], by: i32) -> None:
        self.x += by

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
type Ints = Array[i32, Literal[3]]
type Points = Array[Point, Literal[2]]
type Boxes = Array[Box, Literal[2]]
type View = Slice[i32]
type BoxView = Slice[Box]

@dataclass
class Two:
    one: Box
    at: Point
    maybe: Point | None
    shape: Shape
    two: Box
    ints: Ints
    boxes: Boxes

class Made:
    n: i32
    box: Box

    def __init__(self, n: i32, box: own[Box]) -> None:
        self.n = n + box.n
        self.box = box

def consume(b: own[Box]) -> i32:
    return b.finish() + 1

def reset(b: mut[Box], n: i32) -> None:
    b.n = n

def both(a: mut[Box], b: ref[Box]) -> i32:
    a.n += b.n
    return a.n

def swap(p: Point) -> Point:
    return Point(p.y, p.x)

def x_of(p: ref[Point] | None) -> i32:
    return -1 if p is None else p.x

def maybe(n: i32) -> Point | None:
    return Point(n) if n > 2 else None

def shape(n: i32) -> Shape:
    if n < 2:
        return Point(n)
    if n < 5:
        return Line(Point(n), Point(1, n))
    return Empty()

def size(s: Shape) -> i32:
    match s:
        case Point(x=x):
            return x
        case Line(b=b):
            return b.x + b.y
        case Empty():
            return 77

def part(t: mut[Two], first: bool) -> mut[Box]:
    if first:
        return t.one
    return t.two

def pair(n: i32) -> tuple[Point, i32]:
    return Point(n), n * 2

def weigh(t: ref[Two]) -> i32:
    return t.one.total() * 7 + t.at.x * 5 + x_of(t.maybe) * 3 + size(t.shape) + t.two.total() + sum(t.ints) * 11 + t.boxes[0].n * 13 + t.boxes[1].n

def at(n: i32, len: i32) -> INDEX:
    return INDEX(n % len)

def sum[N: INT](xs: Array[i32, N]) -> i32:
    all: i32 = 0
    for x in xs:
        all = all * 3 + x
    return all

def ints(n: i32) -> Ints:
    xs: Ints = [n] * 3
    for i in range(3):
        xs[i] *= i32(i)
    return xs

def tail(xs: View, n: i32) -> View:
    return xs[at(n, i32(len(xs)) + 1):]

def count(xs: View) -> i32:
    n: i32 = 0
    for x in xs:
        n = n * 3 + x
    return n

def lent(t: ref[Two]) -> View:
    return t.ints[1:]

def one_of(xs: BoxView, n: i32) -> i32:
    return 5 if len(xs) == 0 else xs[at(n, i32(len(xs)))].total()

@dataclass
class Cursor:
    rest: View
    n: i32

    def take(self: mut[Self], n: i32) -> View:
        k = at(n, i32(len(self.rest)) + 1)
        first = self.rest[:k]
        self.rest = self.rest[k:]
        self.n += 1
        return first

    def left(self) -> View:
        return self.rest

def put(xs: mut[Ints], n: i32) -> i32:
    xs[at(n, 3)] = n
    return n

def same[T](x: own[T]) -> T:
    return x

def either[T](first: bool, a: ref[T], b: ref[T]) -> T:
    return copy(a) if first else same(copy(b))

def end[T](xs: Slice[T], n: i32, otherwise: ref[T]) -> T:
    if n < 4 or len(xs) == 0:
        return copy(otherwise)
    return copy(xs[at(n, i32(len(xs)))])

def rest[T](xs: Slice[T]) -> Slice[T]:
    return xs if len(xs) == 0 else xs[1:]

def turned[T, N: INT](xs: own[Array[T, N]], n: i32) -> Array[T, N]:
    xs[at(n, i32(len(xs)))] = copy(xs[0])
    return xs

def store[T, N: INT](to: mut[Array[T, N]], n: i32, x: own[T]) -> i32:
    to[at(n, i32(len(to)))] = x
    return n

";

/// What makes classes of [`HEAD`] generic, and functions generic over a protocol.
/// No line moves.
const GENERIC: &[(&str, &str)] = &[
    (
        "class Line:\n    a: Point\n    b: Point\n",
        "class LineOf[P]:\n    a: P\n    b: P\n",
    ),
    (
        "class Two:\n    one: Box\n    at: Point\n    maybe: Point | None\n",
        "class TwoOf[B, P, N: u32]:\n    one: B\n    at: P\n    maybe: P | None\n",
    ),
    (
        "    two: Box\n    ints: Ints\n    boxes: Boxes\n",
        "    two: B\n    ints: Array[i32, N]\n    boxes: Array[B, Literal[2]]\n",
    ),
    (
        "class Cursor:\n    rest: View\n",
        "class CursorOf[T]:\n    rest: Slice[T]\n",
    ),
    (
        "n: i32) -> View:\n        k = at",
        "n: i32) -> Slice[T]:\n        k = at",
    ),
    ("def left(self) -> View:", "def left(self) -> Slice[T]:"),
    (
        "class Box:\n",
        "class Box(Counted, Totalled):  # ty: ignore[unresolved-reference]\n",
    ),
    (
        "def consume(b: Box)",
        "def consume[C: Counted & Totalled](b: C)",
    ),
    (
        "def one_of(xs: BoxView,",
        "def one_of[C: Totalled](xs: Slice[C],",
    ),
    ("Line(", "LineOf("),
    ("Two(", "TwoOf("),
    ("Cursor(", "CursorOf("),
];

const ALIASES: &str = "
type Line = LineOf[Point]
type Two = TwoOf[Box, Point, Literal[3]]
type Cursor = CursorOf[i32]

class Counted(Protocol):
    def bump(self: mut[Self], by: i32) -> i32: ...
    def finish(self: Self) -> i32: ...

class Totalled(Protocol):
    def total(self) -> i32: ...
";

/// What ends a line that is only for one of the compilers.
const ONLY_OLD: &str = "  # only old";
const ONLY_NEW: &str = "  # only new";

/// The source with nothing on the lines that end in `mark`.
fn lines_but(source: &str, mark: &str) -> String {
    let lines = source.lines();
    let lines = lines.map(|line| if line.ends_with(mark) { "" } else { line });
    lines.collect::<Vec<_>>().join("\n") + "\n"
}

/// Whether the `else` of a loop always goes elsewhere.
fn has_leaving_else(source: &str) -> bool {
    let depth = |line: &str| line.len() - line.trim_start().len();
    let lines: Vec<_> = source.lines().collect();
    let starts = (0..lines.len()).filter(|i| lines[*i].ends_with(ONLY_NEW));
    let mut blocks = starts.map(|i| {
        // The line after it is for the old compiler.
        let inside = lines[i + 2..].iter();
        (depth(lines[i]), inside)
    });
    blocks.any(|(outer, inside)| {
        let mut inside = inside.take_while(|line| depth(line) > outer);
        inside.any(|line| {
            let end = line.trim_start();
            depth(line) == outer + 4
                && ["return", "break", "continue"]
                    .iter()
                    .any(|word| end.starts_with(word))
        })
    })
}

/// The source with [`GENERIC`] classes.
fn generic(source: &str) -> String {
    let mut text = source.to_string();
    for (from, to) in GENERIC {
        assert!(from.ends_with('(') || text.contains(from), "{from}");
        text = text.replace(from, to);
    }
    text + ALIASES
}

/// What the new compiler runs where [`HEAD`] uses these.
const PRELUDE: &str = "
def seen(t: ref[Two], first: bool) -> ref[Box]:
    if first:
        return t.one
    return t.boxes[1]

def seen_if(t: ref[Two], there: bool, whole: bool) -> ref[Point] | None:
    if not there:
        return None
    if whole:
        return t.maybe
    return t.at

def ints_same(a: View, b: View) -> bool:
    return a == b

def boxes_same(a: BoxView, b: BoxView) -> bool:
    return a == b

def spot(xs: BoxView, x: ref[Box]) -> i32:
    i = find(xs, x)
    return -1 if i is None else i32(i)
";

/// And the old one, which has neither `==` on slices, `find`, nor `-> ref[..]`.
const LOOPS: &str = "
def seen(t: Two, first: bool) -> Box:
    if first:
        return copy(t.one)
    return copy(t.boxes[1])

def seen_if(t: Two, there: bool, whole: bool) -> Point | None:
    if not there:
        return None
    if whole:
        return t.maybe
    return t.at

def ints_same(a: View, b: View) -> bool:
    if len(a) != len(b):
        return False
    for i, x in enumerate(a):
        if x != b[i]:
            return False
    return True

def boxes_same(a: BoxView, b: BoxView) -> bool:
    if len(a) != len(b):
        return False
    for i, x in enumerate(a):
        if x != b[i]:
            return False
    return True

def spot(xs: BoxView, x: Box) -> i32:
    for i, other in enumerate(xs):
        if other == x:
            return i32(i)
    return -1
";

const TYPES: [&str; 17] = [
    "i32",
    "bool",
    "Box",
    "Point",
    "Point | None",
    "Shape",
    "Two",
    "Made",
    "tuple[Point, i32]",
    "tuple[Box, i32]",
    "Ints",
    "Points",
    "Boxes",
    "View",
    "View",
    "BoxView",
    "Cursor",
];

struct Generator {
    random: Random,
    /// The names that there are, and whether each can be assigned.
    vars: Vec<(String, &'static str, bool)>,
    names: usize,
    /// The loops around this, each with the name of its flag if it has an `else`.
    loops: Vec<Option<String>>,
    /// The flag of the last loop that ended.
    done: Option<String>,
    text: String,
}

impl Generator {
    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }

    /// Something of this type that has a name, or a part of it.
    fn place(&mut self, ty: &str) -> Option<String> {
        let index = self.index();
        let mut all = Vec::new();
        for (name, of, _) in &self.vars {
            let parts: &[(&str, &str)] = match *of {
                "Box" => &[(".n", "i32")],
                "Point" => &[(".x", "i32"), (".y", "i32")],
                "Two" => &[
                    (".one", "Box"),
                    (".two", "Box"),
                    (".at", "Point"),
                    (".maybe", "Point | None"),
                    (".shape", "Shape"),
                    (".one.n", "i32"),
                    (".two.n", "i32"),
                    (".at.y", "i32"),
                    (".ints", "Ints"),
                    (".ints[I3]", "i32"),
                    (".boxes", "Boxes"),
                    (".boxes[I2]", "Box"),
                    (".boxes[1]", "Box"),
                    (".boxes[I2].n", "i32"),
                ],
                "Ints" => &[("[I3]", "i32"), ("[1]", "i32")],
                "BoxView" => &[("[I2]", "Box"), ("[0].n", "i32")],
                "Cursor" => &[(".rest", "View"), (".n", "i32")],
                "Points" => &[("[I2]", "Point"), ("[0]", "Point"), ("[I2].x", "i32")],
                "Boxes" => &[("[I2]", "Box"), ("[-1]", "Box"), ("[I2].n", "i32")],
                "Made" => &[(".box", "Box"), (".n", "i32"), (".box.n", "i32")],
                "tuple[Point, i32]" => &[("[0]", "Point"), ("[1]", "i32"), ("[0].x", "i32")],
                "tuple[Box, i32]" => &[("[0]", "Box"), ("[-1]", "i32"), ("[0].n", "i32")],
                _ => &[],
            };
            let parts = parts.iter().filter(|(_, part)| *part == ty);
            let parts = parts.map(|(part, _)| {
                let part = part.replace("I2", &format!("at({index}, 2)"));
                format!("{name}{}", part.replace("I3", &format!("at({index}, 3)")))
            });
            all.extend(parts);
            if *of == ty {
                all.push(name.clone());
            }
        }
        (!all.is_empty()).then(|| all.swap_remove(self.random.below(all.len())))
    }

    /// A number that an index is made of.
    fn index(&mut self) -> String {
        let numbers = self.vars.iter().filter(|(_, of, _)| *of == "i32");
        let mut all: Vec<_> = numbers.map(|(name, ..)| name.clone()).collect();
        match all.is_empty() || self.random.chance(20) {
            true => self.random.below(4).to_string(),
            false => all.swap_remove(self.random.below(all.len())),
        }
    }

    /// Like [`place`](Self::place), but mostly one that can be changed.
    fn changed(&mut self, ty: &str) -> Option<String> {
        let place = self.place(ty)?;
        // metor-lang does not change what is in a tuple, even in an object there.
        let name = place.split(['.', '[']).next().unwrap_or_default();
        let mut vars = self.vars.iter();
        if vars.any(|(of_name, of, _)| of_name == name && of.starts_with("tuple")) {
            return None;
        }
        let of_name =
            |(name, _, is_assigned): &(String, &str, bool)| *name == place && !is_assigned;
        // `b` and `d` are only read.
        let is_wrong = place.starts_with(['b', 'd']) || self.vars.iter().any(of_name);
        (!is_wrong || self.random.chance(5)).then_some(place)
    }

    fn changed_or(&mut self, ty: &str, depth: usize) -> String {
        match self.changed(ty) {
            Some(place) => place,
            None => self.expr(ty, depth),
        }
    }

    fn place_or(&mut self, ty: &str, depth: usize) -> String {
        match self.place(ty) {
            Some(place) => place,
            None => self.expr(ty, depth),
        }
    }

    /// Calls a generic function that gives a `ty`, if there is one.
    fn generic(&mut self, ty: &str, d: usize) -> Option<String> {
        // An optional cannot be a `T`, and `T` would be one class of a union.
        if matches!(ty, "Point | None" | "Shape") {
            return None;
        }
        if matches!(ty, "View" | "BoxView") {
            let view = format!("rest({})", self.place_or(ty, d));
            return Some(match self.random.below(3) {
                0 => view,
                1 => format!("same({view})"),
                _ => format!(
                    "either({}, {view}, rest({}))",
                    self.expr("bool", d),
                    self.place_or(ty, d)
                ),
            });
        }
        let many = match ty {
            "i32" => Some("View"),
            "Box" => Some("BoxView"),
            "Point" => Some("Points"),
            _ => None,
        };
        Some(match (self.random.below(3), many) {
            (0, Some(many)) => {
                let (many, n) = (self.place_or(many, d), self.expr("i32", d));
                format!("end({many}, {n}, {})", self.place_or(ty, d))
            }
            (0 | 1, _) => format!("same({})", self.expr(ty, d)),
            _ => {
                let (a, b) = (self.place_or(ty, d), self.place_or(ty, d));
                format!("either({}, {a}, {b})", self.expr("bool", d))
            }
        })
    }

    fn expr(&mut self, ty: &str, depth: usize) -> String {
        if self.random.chance(40)
            && let Some(place) = self.place(ty)
        {
            // Without this, most of these would be refused.
            let is_moved = !matches!(
                ty,
                "i32"
                    | "bool"
                    | "Point"
                    | "Point | None"
                    | "Shape"
                    | "tuple[Point, i32]"
                    | "Ints"
                    | "Points"
                    | "View"
                    | "BoxView"
            );
            return match is_moved && self.random.chance(70) {
                true => format!("copy({place})"),
                false => place,
            };
        }
        if depth > 0
            && self.random.chance(12)
            && let Some(call) = self.generic(ty, depth - 1)
        {
            return call;
        }
        let d = depth.saturating_sub(1);
        if depth > 0 && self.random.chance(8) {
            let (a, test, b) = (self.expr(ty, d), self.expr("bool", d), self.expr(ty, d));
            return format!("({a} if {test} else {b})");
        }
        let choice = if depth == 0 { 0 } else { self.random.below(18) };
        match ty {
            "i32" => match choice {
                13 => {
                    let boxes = self.changed_or("Boxes", d);
                    format!(
                        "store({boxes}, {}, {})",
                        self.expr(ty, d),
                        self.expr("Box", d)
                    )
                }
                14 => {
                    let points = self.changed_or("Points", d);
                    format!("store({points}, 1, {})", self.expr("Point", d))
                }
                15 | 16 => {
                    let name = self.random.of(&["min", "max"]);
                    format!("{name}({}, {})", self.expr(ty, d), self.expr(ty, d))
                }
                17 => {
                    let (xs, x) = (self.place_or("BoxView", d), self.place_or("Box", d));
                    format!("spot({xs}, {x})")
                }
                11 => format!("count({})", self.place_or("View", d)),
                12 => {
                    let views = self.place_or("BoxView", d);
                    format!("one_of({views}, {})", self.expr(ty, d))
                }
                9 => format!("sum({})", self.place_or("Ints", d)),
                10 => {
                    let xs = self.changed_or("Ints", d);
                    format!("put({xs}, {})", self.expr(ty, d))
                }
                0 => format!("{}", self.random.below(9)),
                1 => format!("consume({})", self.expr("Box", d)),
                2 => {
                    let by = self.expr("i32", d);
                    format!("{}.bump({by})", self.changed_or("Box", d))
                }
                3 => format!("size({})", self.expr("Shape", d)),
                4 if self.random.chance(50) => {
                    let (there, whole) = (self.expr("bool", d), self.expr("bool", d));
                    format!(
                        "x_of(seen_if({}, {there}, {whole}))",
                        self.place_or("Two", d)
                    )
                }
                4 => format!("x_of({})", self.expr("Point | None", d)),
                5 => {
                    let (a, b) = (self.changed_or("Box", d), self.place_or("Box", d));
                    format!("both({a}, {b})")
                }
                6 => format!("weigh({})", self.place_or("Two", d)),
                7 if self.random.chance(50) => {
                    let (two, first) = (self.place_or("Two", d), self.expr("bool", d));
                    format!("seen({two}, {first}).total()")
                }
                7 => format!("{}.total()", self.place_or("Box", d)),
                _ => {
                    let op = self.random.of(&["+", "-", "*"]);
                    format!("({} {op} {})", self.expr(ty, d), self.expr(ty, d))
                }
            },
            "bool" => match choice {
                13 | 14 => {
                    let (a, b) = (self.place_or("View", d), self.place_or("View", d));
                    format!("ints_same({a}, {b})")
                }
                15 => {
                    let (a, b) = (self.place_or("BoxView", d), self.place_or("BoxView", d));
                    format!("boxes_same({a}, {b})")
                }
                0 | 1 => self.random.of(&["True", "False"]).into(),
                2 | 3 => {
                    let ty = self.random.of(&["Point", "Point", "tuple[Point, i32]"]);
                    format!("({} == {})", self.expr(ty, d), self.expr(ty, d))
                }
                4 => match self.place("Point | None") {
                    Some(place) => format!("({place} is not None)"),
                    None => "False".into(),
                },
                5 => format!("({} and {})", self.expr(ty, d), self.expr(ty, d)),
                _ => {
                    let op = self.random.of(&["<", ">=", "!="]);
                    format!("({} {op} {})", self.expr("i32", d), self.expr("i32", d))
                }
            },
            "Box" => format!("Box({}, {})", self.expr("i32", d), self.random.below(200)),
            "Point" => match choice {
                0..4 => format!("Point({})", self.expr("i32", d)),
                4 | 5 => format!("swap({})", self.expr(ty, d)),
                _ => format!("Point({}, y={})", self.expr("i32", d), self.expr("i32", d)),
            },
            "Point | None" => match choice {
                0 | 1 => "None".into(),
                2..5 => self.expr("Point", d),
                _ => format!("maybe({})", self.expr("i32", d)),
            },
            "Shape" => match choice {
                0 | 1 => "Empty()".into(),
                2 | 3 => self.expr("Point", d),
                4 | 5 => format!("Line({}, {})", self.expr("Point", d), self.expr("Point", d)),
                _ => format!("shape({})", self.expr("i32", d)),
            },
            "Two" => {
                let (one, at) = (self.expr("Box", d), self.expr("Point", d));
                let (maybe, shape) = (self.expr("Point | None", d), self.expr("Shape", d));
                let (two, ints) = (self.expr("Box", d), self.expr("Ints", d));
                let boxes = self.expr("Boxes", d);
                format!("Two({one}, {at}, {maybe}, {shape}, {two}, {ints}, {boxes})")
            }
            "Made" => format!("Made({}, {})", self.expr("i32", d), self.expr("Box", d)),
            "tuple[Point, i32]" => match choice {
                0..5 => format!("({}, {})", self.expr("Point", d), self.expr("i32", d)),
                _ => format!("pair({})", self.expr("i32", d)),
            },
            "Ints" => match choice {
                14 => format!("turned({}, {})", self.expr(ty, d), self.expr("i32", d)),
                0..5 => {
                    let all = [0; 3].map(|_| self.expr("i32", d));
                    format!("[{}]", all.join(", "))
                }
                5 | 6 => format!("([{}] * 3)", self.expr("i32", d)),
                _ => format!("ints({})", self.expr("i32", d)),
            },
            "Points" => match choice {
                0..3 => format!("([{}] * 2)", self.expr("Point", d)),
                _ => format!("[{}, {}]", self.expr("Point", d), self.expr("Point", d)),
            },
            "View" => match choice {
                0..3 => match self.place("Ints") {
                    Some(ints) => format!("{ints}[at({}, 3):]", self.index()),
                    None => self.expr("Ints", d),
                },
                3 | 4 => self.place_or("Ints", d),
                5 => format!("lent({})", self.place_or("Two", d)),
                6 | 7 => format!("tail({}, {})", self.place_or(ty, d), self.expr("i32", d)),
                8 | 9 => {
                    let cursor = self.changed_or("Cursor", d);
                    format!("{cursor}.take({})", self.expr("i32", d))
                }
                _ => format!("{}.left()", self.place_or("Cursor", d)),
            },
            "BoxView" => self.place_or("Boxes", d),
            "Cursor" => format!("Cursor({}, {})", self.expr("View", d), self.expr("i32", d)),
            "Boxes" if choice > 11 => {
                format!("turned({}, {})", self.expr(ty, d), self.expr("i32", d))
            }
            "Boxes" => format!("[{}, {}]", self.expr("Box", d), self.expr("Box", d)),
            _ => format!("({}, {})", self.expr("Box", d), self.expr("i32", d)),
        }
    }

    fn line(&mut self, indent: usize, text: &str) {
        let _ = writeln!(self.text, "{:1$}{text}", "", indent * 4);
    }

    fn block(&mut self, indent: usize) {
        let known = self.vars.len();
        for _ in 0..=self.random.below(3) {
            self.stmt(indent);
        }
        self.vars.truncate(known);
    }

    /// Before a loop that may have an `else`. The old compiler has none, so there a
    /// variable says whether a `break` ended the loop.
    fn start_loop(&mut self, indent: usize) {
        let flag = self.random.chance(40).then(|| self.name());
        if let Some(flag) = &flag {
            self.line(indent, &format!("{flag}: bool = False{ONLY_OLD}"));
        }
        self.loops.push(flag);
    }

    /// Adds the body of a loop after its first lines.
    fn end_loop(&mut self, indent: usize) {
        self.block(indent + 1);
        self.done = self.loops.pop().expect("it was started");
    }

    fn loop_else(&mut self, indent: usize) {
        if let Some(flag) = self.done.take() {
            self.line(indent, &format!("else:{ONLY_NEW}"));
            self.line(indent, &format!("if not {flag}:{ONLY_OLD}"));
            self.block(indent + 1);
        }
    }

    fn stmt(&mut self, indent: usize) {
        let nested = indent < 3;
        match self.random.below(30) {
            0..2 if nested => {
                let test = self.expr("bool", 2);
                self.line(indent, &format!("if {test}:"));
                self.block(indent + 1);
                if self.random.below(2) == 0 {
                    self.line(indent, "else:");
                    self.block(indent + 1);
                }
            }
            2 if nested => {
                let count = self.name();
                self.line(indent, &format!("{count}: i32 = 0"));
                let most = self.random.below(5);
                self.start_loop(indent);
                self.line(indent, &format!("while {count} < {most}:"));
                self.line(indent + 1, &format!("{count} += 1"));
                self.end_loop(indent);
                self.loop_else(indent);
            }
            3..6 if nested => self.stmt_match(indent),
            6 if !self.loops.is_empty() => {
                let end = self.random.of(&["break", "continue"]);
                if end == "break"
                    && let Some(flag) = self.loops.last().cloned().flatten()
                {
                    self.line(indent, &format!("{flag} = True{ONLY_OLD}"));
                }
                self.line(indent, end);
            }
            7 if self.random.below(3) == 0 => {
                let value = self.expr("i32", 2);
                self.line(indent, &format!("return {value}"));
            }
            8..10 => {
                let ty = self.random.of(&["Box", "Point", "Two", "Shape", "Two"]);
                if let Some(place) = self.changed(ty) {
                    let name = self.name();
                    self.line(indent, &format!("{name} = borrow({place})"));
                    self.vars.push((name, ty, false));
                }
            }
            10 => {
                if let Some(two) = self.place("Two") {
                    let (name, first) = (self.name(), self.expr("bool", 1));
                    self.line(indent, &format!("{name} = borrow(part({two}, {first}))"));
                    self.vars.push((name, "Box", false));
                }
            }
            11 if self.random.chance(50) => {
                if let Some(to) = self.changed("Ints") {
                    let from = self.place_or("Ints", 1);
                    // The new compiler does not take a part of what is assigned to.
                    let from = match from == to || self.random.chance(40) {
                        true => format!("copy({to})"),
                        false => from,
                    };
                    let k = self.index();
                    let (first, second) = match self.random.below(4) {
                        0 => (format!("at({k}, 3):"), format!("at({k}, 3):")),
                        1 => (format!(":3 - at({k}, 3)"), format!("at({k}, 3):")),
                        2 => (format!("at({k}, 3):"), format!(":3 - at({k}, 3)")),
                        _ => (format!(":at({k}, 3)"), format!("at({k}, 3):")),
                    };
                    self.line(indent, &format!("{to}[{first}] = {from}[{second}]"));
                }
            }
            11 => {
                let boxed = self.changed_or("Box", 1);
                let n = self.expr("i32", 1);
                self.line(indent, &format!("reset({boxed}, {n})"));
            }
            12 => {
                if let Some(point) = self.changed("Point") {
                    let n = self.expr("i32", 1);
                    self.line(indent, &format!("{point}.move({n})"));
                }
            }
            13..18 => {
                let ty = self.random.of(&TYPES);
                if let Some(place) = self.changed(ty) {
                    let op = match ty {
                        "i32" => self.random.of(&["", "+", "*"]),
                        _ => "",
                    };
                    let value = self.expr(ty, 2);
                    self.line(indent, &format!("{place} {op}= {value}"));
                }
            }
            24 => {
                let ty = self.random.of(&["tuple[Point, i32]", "tuple[Box, i32]"]);
                let (first, second, value) = (self.name(), self.name(), self.expr(ty, 2));
                self.line(indent, &format!("{first}, {second} = {value}"));
                let of = if ty == "tuple[Box, i32]" {
                    "Box"
                } else {
                    "Point"
                };
                self.vars.push((first, of, true));
                self.vars.push((second, "i32", true));
            }
            26..28 if nested => {
                let (array, of) = self.random.of(&[
                    ("Ints", "i32"),
                    ("Points", "Point"),
                    ("Boxes", "Box"),
                    ("View", "i32"),
                    ("BoxView", "Box"),
                ]);
                let (all, name) = (self.place_or(array, 1), self.name());
                let second = self.place_or("View", 1);
                let known = self.vars.len();
                self.start_loop(indent);
                let (mut names, mut all) = (name.clone(), all);
                self.vars.push((name, of, of == "i32"));
                if self.random.chance(30) {
                    let other = self.name();
                    (names, all) = (format!("{names}, {other}"), format!("zip({all}, {second})"));
                    self.vars.push((other, "i32", true));
                    self.line(indent, &format!("for {names} in {all}:"));
                } else if self.random.chance(50) {
                    let count = self.name();
                    self.line(
                        indent,
                        &format!("for {count}, {names} in enumerate({all}):"),
                    );
                    self.line(indent + 1, &format!("{count}n = i32({count})"));
                    self.vars.push((format!("{count}n"), "i32", true));
                } else {
                    self.line(indent, &format!("for {names} in {all}:"));
                }
                self.end_loop(indent);
                self.vars.truncate(known);
                self.loop_else(indent);
            }
            28 if nested => {
                let (name, start) = (self.name(), self.expr("i32", 1));
                let step = 1 + self.random.below(5);
                let range = match self.random.below(4) {
                    0 => format!("{start} % 3, 4"),
                    1 => format!("{start} % 3, 9, {step}"),
                    2 => format!("9, {start} % 5, -{step}"),
                    // The one after that would not fit.
                    _ => format!("{start} % 7, 2147483647, 1{step}00000000"),
                };
                self.start_loop(indent);
                self.line(indent, &format!("for {name} in range({range}):"));
                self.vars.push((name, "i32", true));
                self.end_loop(indent);
                self.vars.pop();
                self.loop_else(indent);
            }
            25 => {
                let ty = self.random.of(&["i32", "Point", "Box"]);
                if let (Some(a), Some(b)) = (self.changed(ty), self.changed(ty)) {
                    self.line(indent, &format!("{a}, {b} = {b}, {a}"));
                }
            }
            _ => {
                let (name, ty) = (self.name(), self.random.of(&TYPES));
                let value = self.expr(ty, 2);
                self.line(indent, &format!("{name}: {ty} = {value}"));
                self.vars.push((name, ty, true));
            }
        }
    }

    fn case(&mut self, indent: usize, pattern: &str, names: &[(&str, &'static str)]) {
        let known = self.vars.len();
        let mut pattern = pattern.to_string();
        for (i, (name, ty)) in names.iter().enumerate() {
            let new = self.name();
            pattern = pattern.replace(name, &format!("{new}_{i}"));
            self.vars.push((format!("{new}_{i}"), ty, true));
        }
        // One without a guard is after it, so that none is missing.
        if self.random.below(4) == 0 {
            let guard = self.expr("bool", 1);
            self.line(indent, &format!("case {pattern} if {guard}:"));
            self.block(indent + 1);
        }
        self.line(indent, &format!("case {pattern}:"));
        self.block(indent + 1);
        self.vars.truncate(known);
    }

    fn stmt_match(&mut self, indent: usize) {
        let ty = self.random.of(&["Shape", "Shape", "Point | None", "i32"]);
        let subject = self.expr(ty, 2);
        self.line(indent, &format!("match {subject}:"));
        let inside = indent + 1;
        match ty {
            "Shape" => {
                match self.random.below(3) {
                    0 => self.case(inside, "Point(A, B)", &[("A", "i32"), ("B", "i32")]),
                    1 => self.case(inside, "Point() as A", &[("A", "Point")]),
                    _ => self.case(inside, "Point(y=A)", &[("A", "i32")]),
                }
                match self.random.below(3) {
                    0 => self.case(inside, "Line(a=A)", &[("A", "Point")]),
                    1 => self.case(
                        inside,
                        "Line(b=Point(x=A)) as B",
                        &[("A", "i32"), ("B", "Line")],
                    ),
                    _ => {}
                }
                self.case(inside, "_", &[]);
            }
            "i32" => {
                self.case(inside, "1 | 2", &[]);
                self.case(inside, "A", &[("A", "i32")]);
            }
            _ => {
                self.case(inside, "None", &[]);
                self.case(inside, "Point(x=A)", &[("A", "i32")]);
            }
        }
    }
}

fn program(seed: u64) -> String {
    let mut generator = Generator {
        random: Random(seed),
        vars: Vec::new(),
        names: 0,
        loops: Vec::new(),
        done: None,
        text: HEAD.into(),
    };
    generator.line(
        0,
        "def inner(a: mut[Two], b: ref[Box], c: own[Made], d: ref[Point] | None, n: i32) -> i32:",
    );
    for (name, ty) in [
        ("a", "Two"),
        ("b", "Box"),
        ("c", "Made"),
        ("d", "Point | None"),
        ("n", "i32"),
    ] {
        generator.vars.push((name.into(), ty, false));
    }
    for _ in 0..4 {
        generator.stmt(1);
    }
    let value = generator.expr("i32", 2);
    generator.line(1, &format!("return {value}"));
    generator.vars.clear();
    generator.line(0, "");
    generator.line(0, "@export");
    generator.line(0, "def test(n: i32) -> i32:");
    generator.line(
        1,
        "t = Two(Box(n, 3), Point(n), maybe(n), shape(n), Box(4, 5), ints(n), [Box(1, 6), Box(n, 7)])",
    );
    generator.line(
        1,
        "r = inner(t, Box(n, 1), Made(n, Box(2, 2)), maybe(n), n)",
    );
    generator.line(1, "return r * 31 + weigh(t)");
    generator.text
}

/// Whether metor-lang gave a literal its default type, and that was wrong.
fn is_about_literal(error: &metor_lang::Diagnostic) -> bool {
    error.message.contains("i64") || error.message.contains("usize")
}

/// Runs a program in WASM and in the interpreter, and as metor-lang compiled it if
/// it did. All of them have to do the same.
fn run(compiler: &Compiler, old: Option<&[u8]>, source: &str, seed: u64, limits: &mut u32) {
    let module = compiler.compile().expect("nothing is wrong").wasm;
    #[cfg(feature = "native")]
    let natives = common::native::Native::both(compiler);
    for n in [0_i32, 3, 6] {
        let context = format!("seed {seed}, test({n})\n{source}");
        let result = match verify::call(compiler, "test", &[n as u64], 50_000) {
            Ok(result) => Some(result.expect("it has a result") as i32),
            Err(Stop::Limit) => {
                *limits += 1;
                continue;
            }
            // A slice can be shorter than what an index was made for.
            Err(Stop::Trap) => None,
        };
        #[cfg(feature = "native")]
        for native in &natives {
            let found = native.scalar("test", &[n as u64]).ok();
            let found = found.map(|value| value.expect("it has a result") as i32);
            assert_eq!(found, result, "{context}");
        }
        for wasm in std::iter::once(&*module).chain(old) {
            let mut host = Host::new(wasm, Some(20_000_000));
            let found = match host.call("test", &[Val::I32(n)]) {
                Ok(value) => value.and_then(|value| value.i32()),
                Err(_) => None,
            };
            assert_eq!(found, result, "{context}");
        }
    }
}

#[test]
fn everything_agrees() {
    let start = number("METOR_SEED", 0);
    let (mut correct, mut wrong, mut looser, mut stricter, mut limits) = (0, 0, 0, 0, 0);
    let mut differ = Vec::new();
    for seed in start..start + number("METOR_PROGRAMS", 1_000) {
        let source = program(seed);
        let mut compiler = Compiler::default();
        let text = without(&lines_but(&source, ONLY_OLD), "own").replace("INDEX", "u32");
        let mut whole = text.replace("INT", "u32").replace("borrow(", "borrow_mut(") + PRELUDE;
        if seed % 2 == 1 {
            whole = generic(&whole);
        }
        compiler.set_file("test", &*whole);
        let mut old = metor_lang::Compiler::default();
        let text = without(&lines_but(&source, ONLY_NEW), "ref").replace("INDEX", "usize");
        old.set_file("test", text.replace("INT", "int") + LOOPS);
        let (found, expected) = (compiler.check(), old.check());
        if found.is_empty() {
            save(&whole);
        }
        // metor-lang wants both sides of an `if` to have one type, even where any
        // of the types that they have would do.
        let about_literals = expected.iter().any(is_about_literal);
        let is_about_borrows = |error: &metor_lang::Diagnostic| {
            error.message.starts_with("a type parameter cannot be ")
        };
        let about_borrows = expected.iter().any(is_about_borrows);
        let has_leaving_else = has_leaving_else(&source);
        let is_stricter = |error: &metor_lang::Diagnostic| {
            let line = source.lines().nth(error.line as usize - 1);
            // Nor does it let the use of a name say what the 8 in `match 8:` is.
            // Nothing else here is an `i64`. In `range(4)`, it is a `usize`.
            is_about_literal(error)
                // A name that such a mistake kept from being there.
                || error.message.starts_with("nothing is named ") && about_literals
                // Nor does `[v] * 2` have a type then.
                || error.message.starts_with("a list needs a type here") && about_literals
                // It reads `a.n` in `Made(a.n, copy(v))` only after it copied `v`.
                || error.message.contains(" still borrows ")
                    && (about_borrows || line.is_some_and(|line| line.contains("Made(")))
                // Here a `T` can be something that borrows.
                || error.message.starts_with("expected `T`, found `Slice[")
                || error.message.ends_with(", which borrows")
                || error.message.ends_with(", found a list")
                // Here that replaces what a `mut` parameter or a borrow stands for.
                || ["a", "c", "n"].iter().any(|name| {
                    let refusal = format!("`{name}` is a parameter; assign to a new name");
                    // So `c = same(c)` leaves it moved there.
                    let is_moved = error.message.ends_with(&format!(" took ownership of `{name}`"))
                        || error.message.starts_with(&format!("`{name}` was moved to "));
                    let is_left_moved = is_moved
                        && expected.iter().any(|other| other.message == refusal);
                    error.message == refusal || is_left_moved
                })
                // Here a function that takes a value of its own changes nothing.
                // It cannot tell that nothing gets past a loop whose `else` returns.
                || has_leaving_else
                    && [" borrows `", " still borrows ", " was already moved", " was moved to "]
                        .iter()
                        .any(|text| error.message.contains(text))
                || error.message == "a guard cannot change anything"
                || error.message.contains("is a borrow; change its parts")
                // Here a method can change an object that is in a tuple.
                || error.message.contains("cannot be assigned")
                    && line.is_some_and(|line| line.contains("[0]"))
                || error.message.starts_with("expected `")
                    && line.is_some_and(|line| line.contains(" if "))
        };
        if found.is_empty() && !expected.is_empty() && expected.iter().all(is_stricter) {
            looser += 1;
            run(&compiler, None, &source, seed, &mut limits);
            continue;
        }
        // It also lets `a.n += v.n` read `a` while `v` borrows it, though not
        // `a.n = a.n + v.n`, which is the same.
        let is_update = |error: &metor_lang_next::Diagnostic| {
            let line = source.lines().nth(error.line as usize - 1);
            let is_update = line.is_some_and(|l| l.contains(" += ") || l.contains(" *= "));
            // It also moves the parts of a tuple only after it read all of them,
            // and so takes `(b, b.n)`.
            let in_tuple = line.is_some_and(|l| l.contains("tuple[") || l.contains(" = ("));
            // Nor does it mind if a part of a tuple is moved out.
            let of_tuple = line.is_some_and(|l| l.contains("[0]"));
            // It misses that `Cursor(xs, put(xs, 1))` changes what the cursor has a
            // slice of already.
            let changes_lent = line.is_some_and(|l| {
                l.contains("Cursor(")
                    && ["put(", "store(", "both(", ".bump("]
                        .iter()
                        .any(|call| l.contains(call))
            });
            // Nor does it mind `either(first, v, a.at)`, or `Cursor(v.ints[:], a.n)`,
            // where `v` can change all of `a`.
            let reads_lent = line.is_some_and(|l| l.contains("either(") || l.contains("Cursor("));
            // Nor does `w = v` use `v` there, if nothing uses `w`.
            let name = error.message.split('`').nth(1).unwrap_or_default();
            let is_moved = source
                .lines()
                .any(|line| line.ends_with(&format!(" = {name}")));
            // And it lets a `for` change its copy of an element, which does
            // nothing to the array.
            error.message.contains(" a `for` made")
                || (is_update || changes_lent || is_moved)
                    && error.message.contains(" still borrows ")
                || (changes_lent || reads_lent) && error.message.contains(" is already borrowed")
                || of_tuple && error.message.starts_with("cannot move a part out")
                || in_tuple && error.message.contains(" was already moved")
        };
        if expected.is_empty() && !found.is_empty() && found.iter().all(is_update) {
            stricter += 1;
            continue;
        }
        if found.is_empty() != expected.is_empty() {
            let lines = source.lines().skip(HEAD.lines().count());
            let lines: Vec<_> = lines.collect();
            differ.push(format!(
                "seed {seed}, after {} lines\n{}\nfound {found:#?}\nand metor-lang {expected:#?}",
                HEAD.lines().count(),
                lines.join("\n")
            ));
            continue;
        }
        if !found.is_empty() {
            wrong += 1;
            continue;
        }
        correct += 1;
        let old = old.compile("test").expect("nothing is wrong");
        run(&compiler, Some(old.wasm), &source, seed, &mut limits);
    }
    println!(
        "{correct} correct, {wrong} wrong, {looser} looser, {stricter} stricter, {} differ, {limits} too long",
        differ.len()
    );
    let shown = differ.iter().take(3).cloned().collect::<Vec<_>>();
    assert!(differ.is_empty(), "{}", shown.join("\n\n"));
    // Or this would show little.
    assert!(
        correct > wrong / 20,
        "{correct} are correct, and {wrong} are not"
    );
}

/// Links many programs at once with one in C, for each machine that can run here.
#[cfg(feature = "native")]
#[test]
fn every_machine_agrees() {
    const CASES: [i32; 3] = [0, 3, 6];
    let runners = common::machines::runners();
    let start = number("METOR_SEED", 0);
    let mut objects = vec![Vec::new(); runners.len()];
    let (mut declared, mut called, mut wanted) = (String::new(), String::new(), String::new());
    for seed in start..start + number("METOR_PROGRAMS", 1_000) / 5 {
        let source = without(&lines_but(&program(seed), ONLY_OLD), "own").replace("INDEX", "u32");
        let source = source
            .replace("INT", "u32")
            .replace("borrow(", "borrow_mut(")
            + PRELUDE;
        let mut compiler = Compiler::default();
        compiler.set_file(
            "test",
            source.replace("def test(", &format!("def test{seed}(")),
        );
        if !compiler.check().is_empty() {
            continue;
        }
        for (runner, objects) in runners.iter().zip(&mut objects) {
            let object = compiler.compile_native(&runner.machine);
            objects.push(object.expect("LLVM compiles it").bytes);
        }
        let name = format!("test{seed}");
        writeln!(declared, "int {name}(Context *, int *out, int);").expect("it is text");
        for n in CASES {
            let want = match verify::call(&compiler, &name, &[n as u64], 50_000) {
                Ok(result) => result.expect("it has a result") as i32,
                Err(Stop::Trap) => -1,
                Err(Stop::Limit) => continue,
            };
            writeln!(called, "    show({seed}, {n}, {name});").expect("it is text");
            writeln!(wanted, "{seed} {n} {want}").expect("it is text");
        }
    }
    let main = format!(
        "#include <stdint.h>
#include <stdio.h>
typedef struct {{ uintptr_t stack_limit; }} Context;
{declared}
static void show(int seed, int n, int (*run)(Context *, int *, int)) {{
    char here;
    Context cx = {{ (uintptr_t)&here - 262144 }};
    int out;
    if (run(&cx, &out, n) != 0) out = -1;
    printf(\"%d %d %d\\n\", seed, n, out);
}}
int main(void) {{
{called}    return 0;
}}
"
    );
    for (runner, objects) in runners.iter().zip(&objects) {
        assert!(objects.len() > 10, "nearly all of them are wrong");
        let triple = &runner.machine.triple;
        assert_eq!(runner.run(objects, &main), wanted, "{triple}, from {start}");
    }
}
