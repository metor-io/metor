//! Random programs, which must do the same everywhere and break no rule.
//!
//! The generator knows types but nothing of borrows. What the borrow checker
//! refuses is dropped a statement at a time, which leaves programs at the edge
//! of what it accepts. `METOR_PROGRAMS` sets how many there are, and
//! `METOR_SEED` where they start.

#![cfg(feature = "verify")]

mod common;

use std::fmt::Write;

use common::{compile, oracle};
use metor_lang::Compiler;
use metor_lang::verify::{Program, Stop};
use serde_json::json;
use wasmi::Val;

const PRELUDE: &str = "
from dataclasses import dataclass
from math import ceil, copysign, floor, sqrt
from typing import Literal

type Items = FixedList[i32, Literal[6]]
type Trio = Array[i32, Literal[3]]

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: f64

@derive(Copy)
@dataclass
class Tick:
    n: u8

type Event = Point | Tick

@dataclass
class Box:
    n: i32
    items: Items
    at: Point | None

    def view(self) -> Slice[i32]:
        return self.items

    def rest(self, n: usize) -> Slice[i32]:
        return self.items[n:]

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        self.items.append(self.n)
        return self.n

    def drop_first(self: mut[Self]) -> bool:
        if len(self.items) == 0:
            return False
        self.items.remove_prefix(1)
        return True

    def finish(self: own[Self]) -> i32:
        self.n *= 3
        return self.n + total(self.items)

    def __enter__(self: mut[Self]) -> Slice[i32]:
        self.n += 1
        return self.items

    def __exit__(self: mut[Self], *_: object) -> None:
        if not self.items.append(self.n):
            self.items.clear()

@dataclass
class Desk:
    count: i32
    last: i32
    boxes: Array[Box, Literal[2]]

    def drawer(self: mut[Self], i: i32) -> mut[Box]:
        self.last += 1
        if i == 7:
            return self.boxes[0]
        one = borrow(self.boxes[usize(i & 1)])
        return one

    def __enter__(self: mut[Self]) -> new[Box]:
        return self.boxes[usize(self.count & 1)]

    def __exit__(self: mut[Self], *_: object) -> None:
        self.last = self.last * 3 + self.boxes[usize(self.count & 1)].n
        self.count += 1

type Boxes = FixedList[Box, Literal[3]]

def box(n: i32) -> Box:
    b = Box(n, FixedList(), None)
    b.items.append(n)
    b.items.append(n + 1)
    return b

def desk(n: i32) -> Desk:
    return Desk(n, 0, [box(n), box(n + 1)])

def fill(d: mut[Desk], n: i32) -> i32:
    with d as b:
        b.items = [n, n]
        b.at = None
        if n > 3:
            b.n = n
            return b.n + total(b.items)
        b.n = 1
        with b as v:
            return total(v)

def trio(a: i32, b: i32, c: i32) -> Trio:
    return [a, b, c]

def turn(t: mut[Trio], by: i32) -> i32:
    t[0] += by
    return t[1]

def total(xs: Slice[i32]) -> i32:
    n: i32 = 0
    for x in xs:
        n = n * 3 + x
    return n

def pick(c: bool, a: Slice[i32], b: Slice[i32]) -> Slice[i32]:
    if c:
        return a
    return b[0:]

def longest(a: Box, b: Box) -> Slice[i32]:
    return a.items if len(a.items) > len(b.items) else b.view()

def both(a: mut[Box], b: Box) -> i32:
    a.n -= b.n
    a.items.extend(b.items)
    return a.n + b.n

def merge(a: mut[Box], b: own[Box]) -> i32:
    b.n += 1
    a.at = b.at
    a.n = b.n
    return b.finish()

def swap(a: mut[Box], b: mut[Box]) -> None:
    n = a.n
    a.n = b.n
    b.n = n

def watch(p: Point, b: mut[Box]) -> i32:
    b.at = Point(p.x + 1, p.y)
    return p.x

def move_on(p: mut[Point], q: Point) -> f64:
    p.x += q.x
    p.y = q.y - p.y
    return p.y + q.y

def size(e: Event) -> i32:
    match e:
        case Point(x=3):
            return 0
        case Point(x, y):
            return x + i32(y)
        case Tick(n):
            return i32(n)

def look(p: Point | None) -> i32:
    if p is None:
        return -1
    return p.x

def apart(a: i32, b: i32) -> i32:
    return a * 7 - b

def scale[T: (i32, f64)](x: T, k: T = 3) -> T:
    return x * k

def grow(b: mut[Box], by: i32) -> None:
    b.n += by
    b.items.append(by)

type Views = FixedList[Slice[i32], Literal[3]]

@dataclass
class Reader:
    rest: Slice[i32]
    last: Slice[i32] | None = None

    def take(self: mut[Self]) -> i32:
        if len(self.rest) == 0:
            return -1
        self.last = self.rest[:1]
        self.rest = self.rest[1:]
        return measure(self.last)

    def back(self) -> Slice[i32]:
        last = self.last
        return self.rest if last is None else last

def measure(o: Slice[i32] | None) -> i32:
    if o is None:
        return -7
    return total(o)

def reader(a: Slice[i32], b: Slice[i32]) -> Reader:
    return Reader(a, b)

def over(r: own[Reader]) -> i32:
    r.rest = r.back()
    return r.take() * 5 + total(r.rest)

def first(all: Slice[Slice[i32]], other: Slice[i32]) -> Slice[i32]:
    for one in all:
        if len(one) > 0:
            return one
    return other

def halves(xs: Slice[i32]) -> tuple[Slice[i32], Slice[i32]]:
    return xs[:len(xs) // 2], xs[len(xs) // 2:]

def turned(all: mut[Views]) -> i32:
    if len(all) < 2:
        return 0
    one = all[0]
    all[0] = all[1]
    all[1] = one
    all.append(one)
    return total(one)

def every(all: Slice[Slice[i32]]) -> i32:
    n: i32 = 0
    for one in all:
        n = n * 5 + total(one)
    return n
";

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Type {
    Int,
    Byte,
    Float,
    Bool,
    Point,
    Maybe,
    Event,
    Box,
    Boxes,
    View,
    Trio,
    MaybeView,
    Views,
    Reader,
    Desk,
}

use Type::{
    Bool, Boxes, Byte, Desk, Event, Float, Int, Maybe, MaybeView, Point, Reader, Trio, View, Views,
};

impl Type {
    /// How a declaration writes it, if it has to.
    fn name(self) -> &'static str {
        match self {
            Int => "i32",
            Byte => "u8",
            Float => "f64",
            Bool => "bool",
            Point => "Point",
            Maybe => "Point | None",
            Event => "Event",
            Type::Box => "Box",
            Boxes => "Boxes",
            View => "Slice[i32]",
            Trio => "Trio",
            MaybeView => "Slice[i32] | None",
            Views => "Views",
            Reader => "Reader",
            Desk => "Desk",
        }
    }
}

struct Generator {
    random: Random,
    vars: Vec<(String, Type)>,
    names: usize,
    text: String,
    /// Counter for generating unique loop variable names.
    loops: usize,
}

impl Generator {
    fn var(&mut self, ty: Type) -> Option<String> {
        let all: Vec<_> = self.vars.iter().filter(|(_, other)| *other == ty).collect();
        // Recent ones, so that what happens to one variable adds up.
        let newest = all.len().checked_sub(1)?;
        let back = self
            .random
            .below(all.len())
            .min(self.random.below(all.len()));
        Some(all[newest - back].0.clone())
    }

    fn known(&mut self, ty: Type, percent: usize) -> Option<String> {
        self.random.chance(percent).then(|| self.var(ty)).flatten()
    }

    /// A box that has a name, or one in a list.
    fn place(&mut self) -> Option<String> {
        if self.random.chance(20)
            && let Some(boxes) = self.var(Boxes)
        {
            let at = self.random.below(2);
            if let Some(place) = self.var(Type::Box)
                && self.random.chance(30)
            {
                let what = self.random.of(&["n", "bump()"]);
                return Some(format!("{boxes}[usize({place}.{what} & 1)]"));
            }
            return Some(format!("{boxes}[{at}]"));
        }
        if self.random.chance(30)
            && let Some(desk) = self.var(Desk)
        {
            let at = self.random.below(2);
            let index = self.known(Int, 50).unwrap_or_else(|| "7".into());
            return Some(match self.random.below(3) {
                0 => format!("{desk}.boxes[{at}]"),
                1 => format!("{desk}.drawer({index})"),
                _ => format!("{desk}.drawer({at})"),
            });
        }
        self.var(Type::Box)
    }

    fn expr(&mut self, ty: Type, depth: usize) -> String {
        if let Some(var) = self.known(ty, if depth == 0 { 90 } else { 35 }) {
            return var;
        }
        let n = self.random.below(9);
        if depth == 0 {
            return match ty {
                Int => format!("i32({})", n as i32 - 3),
                Byte => format!("u8({n})"),
                Float => format!("{n}.5"),
                Bool => self.random.of(&["True", "False"]).into(),
                Point => format!("Point({n}, 1.5)"),
                Maybe => format!("Point({n}, 2.5)"),
                Event => format!("Tick({n})"),
                Type::Box => format!("box({n})"),
                View => format!("box({n}).view()"),
                Boxes => "FixedList()".into(),
                Trio => format!("trio({n}, 1, -2)"),
                MaybeView => "None".into(),
                Views => "FixedList()".into(),
                Reader => format!("Reader(box({n}).view())"),
                Desk => format!("desk({n})"),
            };
        }
        let d = depth - 1;
        macro_rules! e {
            ($ty:expr) => {
                self.expr($ty, d)
            };
        }
        if self.random.chance(match ty {
            View => 40,
            Int => 12,
            _ => 0,
        }) {
            let (reader, views) = (self.var(Reader), self.var(Views));
            let at = self.random.below(2);
            match (ty, self.random.below(6), reader, views) {
                (View, 0, Some(reader), _) => return format!("{reader}.rest"),
                (View, 1, Some(reader), _) => return format!("{reader}.rest[{at}:]"),
                (View, 2, Some(reader), _) => return format!("{reader}.back()"),
                (View, 3, _, Some(views)) => return format!("{views}[{at}]"),
                (View, 4, _, Some(views)) => {
                    return format!("first({views}[{at}:], {})", e!(View));
                }
                (View, 5, ..) => return format!("halves({})[{at}]", e!(View)),
                (Int, 0 | 1, Some(reader), _) => return format!("{reader}.take()"),
                (Int, 2, ..) => return format!("over({})", e!(Reader)),
                (Int, 3, _, Some(views)) => return format!("turned({views})"),
                (Int, 4, _, Some(views)) => return format!("every({views}[{at}:])"),
                (Int, 5, ..) => return format!("measure({})", e!(MaybeView)),
                _ => {}
            }
        }
        let place = self.place();
        match (ty, n, place) {
            (MaybeView, 0..2, _) => "None".into(),
            (MaybeView, 2..5, _) => match self.var(Reader) {
                Some(reader) => format!("{reader}.last"),
                None => e!(View),
            },
            (MaybeView, 5, _) => format!("({} if {} else None)", e!(View), e!(Bool)),
            (MaybeView, _, _) => e!(View),
            (Desk, 0..3, _) => match self.var(Desk) {
                Some(desk) => format!("copy({desk})"),
                None => format!("desk({})", e!(Int)),
            },
            (Desk, _, _) => format!("desk({})", e!(Int)),
            (Int, 1, _)
                if self.random.chance(50) && self.vars.iter().any(|(_, ty)| *ty == Desk) =>
            {
                let desk = self.var(Desk).expect("there is one");
                match self.random.below(3) {
                    0 => format!("{desk}.last"),
                    1 => format!("{desk}.count"),
                    _ => format!("fill({desk}, {})", e!(Int)),
                }
            }
            (Views, 0..3, _) => format!("[{}, {}]", e!(View), e!(View)),
            (Views, 3, _) => format!("[{}] * 2", e!(View)),
            (Views, 4..6, _) => match self.var(Views) {
                Some(views) => format!("copy({views})"),
                None => format!("[{}]", e!(View)),
            },
            (Views, _, _) => "FixedList()".into(),
            (Reader, 0..3, _) => format!("Reader({})", e!(View)),
            (Reader, 3..5, _) => format!("Reader({}, {})", e!(View), e!(MaybeView)),
            (Reader, 5, _) => format!("reader({}, {})", e!(View), e!(View)),
            (Reader, 6, _) => format!("({} if {} else {})", e!(Reader), e!(Bool), e!(Reader)),
            (Reader, _, _) => match self.var(Reader) {
                Some(reader) => format!("copy({reader})"),
                None => format!("Reader({})", e!(View)),
            },
            (Int, 0, _) if self.random.chance(30) => match self.random.below(4) {
                0 => format!("(~{})", e!(Int)),
                1 => format!("({} ** {})", e!(Int), self.random.below(5)),
                _ => {
                    let op = self.random.of(&["<<", ">>"]);
                    format!("({} {op} ({} & 15))", e!(Int), e!(Int))
                }
            },
            (Int, 0, _) => {
                let op = self.random.of(&["+", "-", "*", "^", "|", "&"]);
                format!("({} {op} {})", e!(Int), e!(Int))
            }
            (Int, 1, _) => {
                let op = self.random.of(&["//", "%"]);
                format!("({} {op} ({} | 1))", e!(Int), e!(Int))
            }
            (Int, 2, Some(place)) => format!("{place}.{}", self.random.of(&["n", "bump()"])),
            (Int, 3, Some(place)) => format!("both({place}, {})", e!(Type::Box)),
            (Int, 4, _) => format!("total({})", e!(View)),
            (Int, 5, Some(place)) => match self.random.below(4) {
                0 => format!("{place}.finish()"),
                1 => format!("merge({place}, {})", e!(Type::Box)),
                2 => format!("watch({}, {place})", e!(Point)),
                _ => format!("look({place}.at)"),
            },
            (Int, 6, _) => format!("size({})", e!(Event)),
            (Int, 7, _) => match self.random.below(4) {
                0 => format!("{}.x", e!(Point)),
                1 => {
                    // A literal has to fit.
                    let value = e!(Float);
                    let literal = value.starts_with(|c: char| c.is_ascii_digit());
                    format!("i32({})", if literal { "b" } else { &value })
                }
                2 => format!("i32(len({}))", e!(View)),
                _ => format!("look({})", e!(Maybe)),
            },
            (Int, 8, Some(place)) if self.random.chance(40) => {
                format!("{place}.items[usize({} & 3)]", e!(Int))
            }
            (Int, _, _) => match self.random.below(11) {
                6 => format!("abs({})", e!(Int)),
                7 => format!("clamp({}, {}, {})", e!(Int), e!(Int), e!(Int)),
                8 => match self.random.below(2) {
                    0 => format!("min({}, {}, {})", e!(Int), e!(Int), e!(Int)),
                    _ => format!("max({}, {})", e!(Int), e!(Int)),
                },
                9 => format!("{}[usize({} & 1)]", e!(Trio), e!(Int)),
                10 => match self.var(Trio) {
                    Some(trio) => format!("turn({trio}, {})", e!(Int)),
                    None => format!("total({})", e!(Trio)),
                },
                // The order that they are written in, not of the parameters.
                3 => format!("apart(b={}, a={})", e!(Int), e!(Int)),
                4 => format!("scale({})", e!(Int)),
                5 => format!("scale(k={}, x={})", e!(Int), e!(Int)),
                0 => format!("({} if {} else {})", e!(Int), e!(Bool), e!(Int)),
                1 => format!("{}[{}]", e!(View), self.random.below(2)),
                _ => format!("i32({})", e!(Byte)),
            },
            (Byte, 0..5, _) => format!("u8({})", e!(Int)),
            (Byte, 5, _) => {
                let op = self.random.of(&["<<", ">>"]);
                format!("({} {op} ({} & 7))", e!(Byte), e!(Byte))
            }
            (Byte, _, _) => format!("({} {} {})", e!(Byte), ["+", "*", "-"][n % 3], e!(Byte)),
            (Float, 0..3, _) => {
                let op = self.random.of(&["+", "-", "*", "/", "//", "%"]);
                format!("({} {op} {})", e!(Float), e!(Float))
            }
            (Float, 3, _) => format!("{}.y", e!(Point)),
            (Float, 4, _) => match self.var(Point) {
                Some(p) => format!("move_on({p}, {})", e!(Point)),
                None => format!("sqrt({})", e!(Float)),
            },
            (Float, 5, _) => format!("scale({})", self.typed_float(d)),
            (Float, 6, _) => {
                // The sign of a NaN is up to the machine, so this takes none.
                if self.random.chance(30) {
                    return format!("copysign({}, f64({}))", e!(Float), e!(Int));
                }
                let name = self.random.of(&["min", "max"]);
                format!("{name}({}, {})", e!(Float), e!(Float))
            }
            (Float, 7, _) => {
                let name = self.random.of(&["abs", "floor", "ceil", "round"]);
                format!("{name}({})", e!(Float))
            }
            (Float, _, _) => format!("f64({})", e!(Int)),
            (Bool, 0, _) => {
                let ops = ["<", "<=", ">", ">=", "==", "!="];
                let (a, b) = (self.random.of(&ops), self.random.of(&ops));
                let ty = [Int, Byte, Float][self.random.below(3)];
                format!("({} {a} {} {b} {})", e!(ty), e!(ty), e!(ty))
            }
            (Bool, 1..3, _) => {
                let op = self.random.of(&["<", "<=", ">", ">=", "==", "!="]);
                let ty = [Int, Byte, Float][self.random.below(3)];
                format!("({} {op} {})", e!(ty), e!(ty))
            }
            (Bool, 3, Some(place)) => format!("{place}.items.append({})", e!(Int)),
            (Bool, 4, Some(place)) => format!("{place}.items.extend({})", e!(View)),
            (Bool, 5, Some(place)) => format!("{place}.drop_first()"),
            (Bool, 7, _) => format!("({} == {})", e!(Trio), e!(Trio)),
            (Bool, 6, _) => match self.var(Maybe) {
                Some(maybe) => format!("({maybe} is not None)"),
                None => format!("(not {})", e!(Bool)),
            },
            (Bool, _, _) => {
                let op = self.random.of(&["and", "or", "^"]);
                format!("({} {op} {})", e!(Bool), e!(Bool))
            }
            (Point, 0..6, _) => format!("Point({}, {})", e!(Int), e!(Float)),
            (Point, _, _) => format!("({} if {} else {})", e!(Point), e!(Bool), e!(Point)),
            (Maybe, 0..2, _) => "None".into(),
            (Maybe, 2..5, Some(place)) => format!("{place}.at"),
            (Maybe, _, _) => e!(Point),
            (Event, 0..4, _) => format!("Tick({})", e!(Byte)),
            (Event, _, _) => e!(Point),
            (Type::Box, 0..3, Some(place)) => format!("copy({place})"),
            (Type::Box, 3..5, Some(place)) => {
                format!("Box({}, copy({place}.items), {})", e!(Int), e!(Maybe))
            }
            (Type::Box, 5, _) => {
                format!("Box({}, [{}, {}], None)", e!(Int), e!(Int), e!(Int))
            }
            (Type::Box, 6, _) => format!("Box({}, [{}] * 5, None)", e!(Int), e!(Int)),
            (Type::Box, _, _) => format!("box({})", e!(Int)),
            (Boxes, _, _) => "FixedList()".into(),
            (View, 0, Some(place)) => format!("{place}.view()"),
            (View, 1, Some(place)) => format!("{place}.items"),
            (View, 2, Some(place)) => format!("{place}.rest({})", self.random.below(3)),
            (View, 3, Some(place)) => match self.random.below(3) {
                0 => format!("{place}.items[usize({} & 3):]", e!(Int)),
                1 => format!("{place}.items[:usize({} & 3)]", e!(Int)),
                _ => format!("{place}.items[{}:]", self.random.below(2)),
            },
            (View, 4, Some(place)) => format!("longest({place}, {})", e!(Type::Box)),
            (View, 5, _) => format!("pick({}, {}, {})", e!(Bool), e!(View), e!(View)),
            (View, 6, _) => format!("{}[{}:]", e!(View), self.random.below(2)),
            (Trio, 0..3, _) => {
                let op = self.random.of(&["+", "-", "*"]);
                format!("({} {op} {})", e!(Trio), e!(Trio))
            }
            (Trio, 3, _) => {
                let op = self.random.of(&["+", "-", "*"]);
                format!("({} {op} {})", e!(Trio), e!(Int))
            }
            (Trio, 4, _) => format!("({} - {})", e!(Int), e!(Trio)),
            (Trio, 5, _) => format!("abs(-{})", e!(Trio)),
            (Trio, 6, _) => format!("min({}, {}, {})", e!(Trio), e!(Int), e!(Trio)),
            (Trio, _, _) => format!("trio({}, {}, {})", e!(Int), e!(Int), e!(Int)),
            (View, 7, _) => match self.var(Trio) {
                Some(trio) => format!("{trio}[{}:]", self.random.below(3)),
                None => format!("{}.view()", e!(Type::Box)),
            },
            (View, _, _) => match self.var(View) {
                Some(view) => view,
                None => format!("{}.view()", e!(Type::Box)),
            },
        }
    }

    /// A float that is not a literal, which could be any type.
    fn typed_float(&mut self, depth: usize) -> String {
        format!("f64({})", self.expr(Float, depth))
    }

    fn line(&mut self, indent: usize, line: &str) {
        writeln!(self.text, "{}{line}", "    ".repeat(indent)).expect("to a string");
    }

    fn block(&mut self, indent: usize, depth: usize, most: usize) {
        let vars = self.vars.len();
        for _ in 0..=self.random.below(most) {
            self.stmt(indent, depth);
        }
        self.vars.truncate(vars);
    }

    /// Lends a part of something to a new name, which then stands for it.
    fn borrow(&mut self, indent: usize) {
        let place = self.place();
        let (reader, views) = (self.var(Reader), self.var(Views));
        let (ty, of) = match (self.random.below(8), place, reader, views) {
            (0..3, Some(place), ..) => (Type::Box, place),
            (3, _, Some(reader), _) => (Reader, reader),
            (4, _, _, Some(views)) => (Views, views),
            (5, ..) if let Some(boxes) = self.var(Boxes) => (Boxes, boxes),
            (6, ..) if let Some(trio) = self.var(Trio) => (Trio, trio),
            (_, Some(place), ..) => (Type::Box, place),
            _ => return,
        };
        let name = format!("v{}", self.names);
        self.names += 1;
        self.line(indent, &format!("{name} = borrow({of})"));
        self.vars.push((name, ty));
    }

    /// Enters a desk, and fills in the box that it gives, or enters a box,
    /// which gives a view of what leaving it changes.
    fn with(&mut self, indent: usize, depth: usize) {
        let name = format!("v{}", self.names);
        self.names += 1;
        let desk = self.known(Desk, 65);
        let inner = indent + 1;
        let Some(of) = desk.clone().or_else(|| self.place()) else {
            return;
        };
        let vars = self.vars.len();
        self.line(indent, &format!("with {of} as {name}:"));
        if desk.is_some() {
            if self.random.chance(30) {
                self.block(inner, 0, 1);
            }
            let first = self.random.below(3);
            for i in 0..3 {
                let (field, ty) = [("n", Int), ("items", View), ("at", Maybe)][(first + i) % 3];
                let value = |l: &mut Self| match ty {
                    View => format!("copy({}.items)", l.expr(Type::Box, 0)),
                    _ => l.expr(ty, 1),
                };
                let mut set = format!("{name}.{field} = {}", value(self));
                if self.random.chance(25) {
                    let test = self.expr(Bool, 1);
                    self.line(inner, &format!("if {test}:"));
                    self.line(inner + 1, &set);
                    self.leave(inner + 1);
                    self.line(inner, "else:");
                    set = format!("    {name}.{field} = {}", value(self));
                }
                self.line(inner, &set);
            }
            self.vars.push((name.clone(), Type::Box));
        } else {
            self.vars.push((name.clone(), View));
        }
        self.block(inner, depth.saturating_sub(1), 3);
        self.leave(inner);
        self.line(inner, "h += 1");
        self.vars.truncate(vars);
        // The borrow checker refuses most uses of it from here on.
        if desk.is_none() && self.random.chance(30) {
            self.vars.push((name, View));
        }
    }

    /// Perhaps leaves a loop, or the function.
    fn leave(&mut self, indent: usize) {
        if self.random.chance(25) {
            let test = self.expr(Bool, 1);
            self.line(indent, &format!("if {test}:"));
            let how = match self.loops {
                0 => 0,
                _ => self.random.below(3),
            };
            let value = self.expr(Int, 1);
            let how = ["return h + ", "break", "continue"][how];
            let value = if how.ends_with(' ') { &value } else { "" };
            self.line(indent + 1, &format!("{how}{value}"));
        }
    }

    fn stmt(&mut self, indent: usize, depth: usize) {
        if self.random.chance(6) {
            return self.borrow(indent);
        }
        if depth > 0 && self.random.chance(9) {
            return self.with(indent, depth);
        }
        let types = [
            Int,
            Byte,
            Float,
            Bool,
            Point,
            Maybe,
            Event,
            Type::Box,
            Type::Box,
            Boxes,
            View,
            View,
            Trio,
            Trio,
            MaybeView,
            Views,
            Views,
            Reader,
            Reader,
            Desk,
            Desk,
        ];
        let ty = types[self.random.below(types.len())];
        match self.random.below(if depth == 0 { 14 } else { 19 }) {
            0..4 => {
                let value = self.expr(ty, 2);
                let name = format!("v{}", self.names);
                self.names += 1;
                self.line(indent, &format!("{name}: {} = {value}", ty.name()));
                self.vars.push((name, ty));
            }
            4..6 => {
                if let Some(var) = self.var(ty) {
                    let value = self.expr(ty, 2);
                    self.line(indent, &format!("{var} = {value}"));
                }
            }
            6 | 7 => {
                let value = self.expr(Int, 3);
                self.line(indent, &format!("h = h * 31 + {value}"));
            }
            8 => {
                if let Some(place) = self.place() {
                    let line = match self.random.below(11) {
                        10 => {
                            // Over itself, either way.
                            let n = self.random.below(3);
                            let (from, to) =
                                (format!("{n}:"), format!(":len({place}.items) - {n}"));
                            let (to, from) = if self.random.chance(50) {
                                (to, from)
                            } else {
                                (from, to)
                            };
                            format!("{place}.items[{to}] = {place}.items[{from}]")
                        }
                        6 => {
                            let index = self.expr(Int, 1);
                            format!("{place}.items[usize({index} & 3)] = {}", self.expr(Int, 1))
                        }
                        7 => {
                            let index = self.expr(Int, 1);
                            format!("{place}.items[usize({index} & 3)] += {}", self.expr(Int, 1))
                        }
                        8 => format!(
                            "{place}.items.remove_prefix(usize({} & 1))",
                            self.expr(Int, 1)
                        ),
                        9 => {
                            let other = self.place().unwrap_or_else(|| place.clone());
                            let (a, b) = (self.expr(Int, 1), self.expr(Int, 1));
                            let test = self.expr(Bool, 1);
                            format!("grow({place}, {a}) if {test} else grow({other}, {b})")
                        }
                        0 => format!("{place}.n = {}", self.expr(Int, 2)),
                        1 => format!("{place}.at = {}", self.expr(Maybe, 2)),
                        2 => format!("{place}.items = copy({}.items)", self.expr(Type::Box, 0)),
                        3 => format!("{place}.items.clear()"),
                        4 => format!("{place}.items[0] += {}", self.expr(Int, 1)),
                        _ => format!("swap({place}, {})", self.expr(Type::Box, 0)),
                    };
                    self.line(indent, &line);
                }
            }
            9 => {
                if let Some(boxes) = self.var(Boxes) {
                    let line = match self.random.below(4) {
                        0 => format!("{boxes}.clear()"),
                        1 => format!("{boxes}[0] = {}", self.expr(Type::Box, 1)),
                        _ => format!("{boxes}.append({})", self.expr(Type::Box, 1)),
                    };
                    self.line(indent, &line);
                }
            }
            10 if self.random.chance(50) => {
                if let Some(trio) = self.var(Trio) {
                    let line = match self.random.below(8) {
                        4 => format!("{trio}[1:] = {trio}[:2]"),
                        5 => format!("{trio}[:] = {}", self.expr(Trio, 1)),
                        6 => format!("{trio}[:2] = [{}, {trio}[2]]", self.expr(Int, 1)),
                        7 => match self.var(View) {
                            Some(view) => format!("{trio}[:len({view}[:1])] = {view}[:1]"),
                            None => format!("{trio}[:2] = {trio}[1:]"),
                        },
                        0 => format!("{trio}[{}] = {}", self.random.below(3), self.expr(Int, 1)),
                        1 => format!("{trio} += {}", self.expr(Trio, 1)),
                        2 => format!("{trio} = [{}, 4, {trio}[0]]", self.expr(Int, 1)),
                        _ => format!("{trio} = [{}] * 3", self.expr(Int, 1)),
                    };
                    self.line(indent, &line);
                }
            }
            10 => {
                if let Some(view) = self.var(View) {
                    self.line(indent, &format!("h += total({view})"));
                }
            }
            11 => {
                let value = self.expr(Bool, 2);
                self.line(indent, &format!("h += 1 if {value} else 2"));
            }
            12 => {
                if let Some(views) = self.var(Views) {
                    let line = match self.random.below(6) {
                        0 => format!("{views}.clear()"),
                        1 => format!("{views}[0] = {}", self.expr(View, 1)),
                        2 => format!("{views}.extend({})", self.expr(Views, 0)),
                        3 | 4 => {
                            // What it gives can stay for longer than the list.
                            let keep = format!("v{}", self.names);
                            let name = format!("v{}", self.names + 1);
                            self.names += 2;
                            let start = self.expr(View, 0);
                            self.line(indent, &format!("{keep}: Slice[i32] = {start}"));
                            self.vars.push((keep.clone(), View));
                            let from = self.random.of(&["", "[1:]"]);
                            self.line(indent, &format!("for {name} in {views}{from}:"));
                            self.line(indent + 1, &format!("h = h * 3 + total({name})"));
                            format!("    {keep} = {name}")
                        }
                        _ => format!("{views}.append({})", self.expr(View, 1)),
                    };
                    self.line(indent, &line);
                }
            }
            13 => {
                if let Some(reader) = self.var(Reader) {
                    let line = match self.random.below(4) {
                        0 => format!("{reader}.last = {}", self.expr(MaybeView, 1)),
                        1 => {
                            let names = [self.names, self.names + 1].map(|n| format!("v{n}"));
                            self.names += 2;
                            let line =
                                format!("{}, {} = halves({reader}.rest)", names[0], names[1]);
                            self.vars.extend(names.map(|name| (name, View)));
                            line
                        }
                        _ => format!("{reader}.rest = {}", self.expr(View, 1)),
                    };
                    self.line(indent, &line);
                }
            }
            14 => {
                let test = self.expr(Bool, 2);
                self.line(indent, &format!("if {test}:"));
                self.block(indent + 1, depth - 1, 4);
                self.line(indent + 1, "pass");
                if self.random.chance(50) {
                    self.line(indent, "else:");
                    self.block(indent + 1, depth - 1, 4);
                    self.line(indent + 1, "pass");
                }
            }
            15 => {
                let name = format!("v{}", self.names);
                self.names += 1;
                let (over, ty) = if self.random.chance(60) {
                    (self.expr(View, 1), Int)
                } else {
                    (format!("range({})", self.random.below(4)), Type::Boxes)
                };
                self.line(indent, &format!("for {name} in {over}:"));
                if ty == Int {
                    self.vars.push((name.clone(), ty));
                }
                self.looped(indent, depth);
                if ty == Int {
                    self.vars.retain(|(var, _)| *var != name);
                }
            }
            16 => {
                let name = format!("v{}", self.names);
                self.names += 1;
                self.line(indent, &format!("{name}: i32 = 0"));
                let test = self.expr(Bool, 1);
                self.line(indent, &format!("while {name} < 4 and {test}:"));
                self.line(indent + 1, &format!("{name} += 1"));
                self.looped(indent, depth);
            }
            17 => {
                if let Some(event) = self.var(Event) {
                    self.line(indent, &format!("match {event}:"));
                    self.line(indent + 1, "case Point(x, y) if y > 1.0:");
                    self.line(indent + 2, "h += x");
                    self.block(indent + 2, depth - 1, 2);
                    // What a case names is a copy, whatever then happens to it.
                    self.line(indent + 1, "case Point(x=q) as p:");
                    if self.random.chance(50) {
                        self.line(indent + 2, &format!("{event} = Point(q + 1, 0.5)"));
                    }
                    self.line(indent + 2, "h -= p.x * 5 + q");
                    self.line(indent + 1, "case Tick(n):");
                    self.line(indent + 2, "h += i32(n)");
                    self.block(indent + 2, depth - 1, 2);
                }
            }
            _ => {
                let value = self.expr(Int, 1);
                if self.random.chance(30) {
                    let test = self.expr(Bool, 1);
                    self.line(indent, &format!("if {test}:"));
                    self.line(indent + 1, &format!("return h + {value}"));
                }
            }
        }
    }

    fn looped(&mut self, indent: usize, depth: usize) {
        self.loops += 1;
        self.block(indent + 1, depth - 1, 4);
        if self.random.chance(30) {
            let test = self.expr(Bool, 1);
            self.line(indent + 1, &format!("if {test}:"));
            let how = self.random.of(&["break", "continue"]);
            self.line(indent + 2, how);
        }
        self.line(indent + 1, "h += 1");
        self.loops -= 1;
    }
}

/// Makes a function `test(a: i32, b: f64, c: bool) -> i32`.
fn generate(seed: u64) -> String {
    let mut generator = Generator {
        random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        vars: vec![("a".into(), Int), ("b".into(), Float), ("c".into(), Bool)],
        names: 0,
        text: "def test(a: i32, b: f64, c: bool) -> i32:\n    h: i32 = 1\n".into(),
        loops: 0,
    };
    for _ in 0..50 {
        generator.random.below(2);
    }
    for _ in 0..12 {
        generator.stmt(1, 2);
    }
    for (name, ty) in generator.vars.clone() {
        // Once these are not used, only what was read from them borrows.
        if matches!(ty, Views | Reader | Trio) && generator.random.chance(50) {
            continue;
        }
        let value = match ty {
            Int => name,
            Type::Box => format!("{name}.n + total({name}.items) + look({name}.at)"),
            View | Trio => format!("total({name})"),
            MaybeView => format!("measure({name})"),
            Views => format!("every({name})"),
            Reader => format!("{name}.take() + over({name})"),
            Point => format!("{name}.x + i32({name}.y)"),
            Event => format!("size({name})"),
            Maybe => format!("look({name})"),
            Boxes => format!("i32(len({name}))"),
            Desk => format!("{name}.last + {name}.boxes[0].n + total({name}.boxes[1].items)"),
            Bool => format!("(1 if {name} else 2)"),
            _ => format!("i32({name})"),
        };
        // Whatever cannot be used any more is dropped, a variable at a time.
        generator.line(1, &format!("h = h * 31 + {value}"));
    }
    generator.line(1, "return h");
    generator.text
}

/// What the borrow checker says, rather than the type checker.
fn is_about_borrows(message: &str) -> bool {
    let parts = [
        "borrow",
        "was moved to",
        "took ownership of",
        "was already moved",
        "cannot move",
        "does not outlive",
        "`Slice` is read-only",
        "is a parameter",
        "call this first",
        "work out this index first",
        "this cannot be assigned",
        // The compiler works out what it can, and refuses these.
        "does not fit",
        "divides by zero",
        // Dropping a declaration leaves a variable to be declared by what is
        // next assigned to it.
        "needs a type, as in",
        "an earlier case takes everything",
        // Dropping what declares a borrow can leave another to do so.
        "use another name",
        "expected `Point`, found `Tick`",
        "expected `Tick`, found `Point`",
        "a `Point` is never a `Tick`",
        "a `Tick` is never a `Point`",
    ];
    parts.iter().any(|part| message.contains(part))
}

/// Drops the statements that the borrow checker refuses, until it takes the
/// rest. Panics if anything else is wrong.
fn repair(source: &str) -> String {
    let above = PRELUDE.lines().count();
    let mut lines: Vec<String> = source.lines().map(Into::into).collect();
    loop {
        let mut compiler = Compiler::default();
        let source = lines.join("\n");
        compiler.set_file("test", format!("{PRELUDE}{source}\n"));
        let errors = compiler.check();
        if errors.is_empty() {
            return source;
        }
        let mut dropped = None;
        for error in &errors {
            let line = error.line as usize - 1 - above;
            // What used a variable goes with its declaration.
            let about_name = error.message.contains("nothing is named `v")
                || error.message.contains("is not defined")
                || error.message.contains("may not have a value")
                || error.message.contains("is not set yet")
                // A constant index into a view of an array.
                || error.message.contains("is past the end");
            assert!(
                is_about_borrows(&error.message) || about_name,
                "{error}\n{source}"
            );
            // From the last, so that one mistake does not hide another.
            dropped = dropped.max(Some(line));
        }
        let line = dropped.expect("there is an error");
        let text = &lines[line];
        let indent = text.len() - text.trim_start().len();
        assert!(line > 0, "the function itself is refused\n{source}");
        // A block goes with what starts it.
        let inside = |text: &String| text.len() - text.trim_start().len() > indent;
        let block = lines[line + 1..].iter().take_while(|text| inside(text));
        let mut end = line + 1 + block.count();
        let starts_if = text.trim_start().starts_with("if ");
        if starts_if && lines.get(end).is_some_and(|text| text.trim() == "else:") {
            let block = lines[end + 1..].iter().take_while(|text| inside(text));
            end += 1 + block.count();
        }
        // Only cases can be in a `match`.
        let pass = format!("{}pass", " ".repeat(indent));
        let is_case = text.trim_start().starts_with("case ");
        // Assigning to what is no longer declared would declare it, perhaps
        // as another type.
        let declared = text.trim_start().split_once(": ");
        let assigns = declared.map(|(name, _)| format!("{name} = "));
        lines.splice(line..end, (!is_case).then_some(pass));
        let Some(assigns) = assigns else { continue };
        for text in &mut lines[line..] {
            let indent = text.len() - text.trim_start().len();
            if text[indent..].starts_with(&assigns) {
                text.replace_range(indent.., "pass");
            }
        }
    }
}

fn number(name: &str, default: u64) -> u64 {
    let value = std::env::var(name).ok();
    value.map_or(default, |value| value.parse().expect("a number"))
}

const ARGS: [(i32, f64, i32); 3] = [(0, 0.5, 0), (3, -2.25, 1), (-7, 1e300, 1)];

/// Runs `check` for each seed, on as many threads as there are.
fn each(count: u64, check: impl Fn(u64) + Sync) {
    let first = number("METOR_SEED", 1);
    let count = number("METOR_PROGRAMS", count);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8) as u64);
    let next = std::sync::atomic::AtomicU64::new(first);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= first + count {
                        break;
                    }
                    check(seed);
                }
            });
        }
    });
}

#[test]
fn accepted_programs_break_no_rule_and_agree() {
    let ran = std::sync::Mutex::new(Vec::new());
    each(400, |seed| {
        let source = format!("{PRELUDE}{}\n", repair(&generate(seed)));
        let run = || {
            let mut host = compile(&[("test", &source)], "test");
            ARGS.map(|(a, b, c)| {
                let args = [Val::I32(a), Val::F64(b.into()), Val::I32(c)];
                // The host compares them all.
                let result = host.call("test", &args).ok();
                assert!(host.is_interpreted(), "the interpreter gave up");
                result.map(|value| value.and_then(|value| value.i32()).expect("an i32"))
            })
        };
        match std::panic::catch_unwind(run) {
            Ok(results) => {
                let mut ran = ran.lock().expect("no panic");
                ran.push((seed, source, results.to_vec()));
            }
            Err(panic) => {
                eprintln!("seed {seed}:\n{source}");
                std::panic::resume_unwind(panic);
            }
        }
    });
    let ran = ran.into_inner().expect("no panic");
    // All of the above share lowering, so could all be wrong. CPython is not.
    let calls = ARGS.map(|(a, b, c)| json!([a, b, c != 0]));
    let programs = ran.iter().map(|(_, source, _)| oracle::Program {
        source,
        name: "test",
        calls: calls.to_vec(),
    });
    let programs: Vec<_> = programs.collect();
    let mut finished = 0;
    let mut wrong = Vec::new();
    for ((seed, source, ours), theirs) in ran.iter().zip(oracle::run(&programs)) {
        for ((args, ours), theirs) in ARGS.iter().zip(ours).zip(theirs) {
            let theirs = theirs.map(|value| value.as_i64().expect("an integer"));
            if ours.map(i64::from) != theirs {
                wrong.push((source.len(), seed, args, ours, theirs, source));
            }
            finished += u32::from(ours.is_some());
        }
    }
    // The shortest is the easiest to read.
    wrong.sort_by_key(|(len, ..)| *len);
    if let Some((_, seed, args, ours, theirs, source)) = wrong.first() {
        let count = wrong.len();
        let test = &source[PRELUDE.len()..];
        panic!(
            "{count} calls differ, as seed {seed} with {args:?}: {ours:?}, not {theirs:?}\n{test}"
        );
    }
    eprintln!(
        "{finished} of {} calls finish, as in CPython",
        3 * ran.len()
    );
    assert!(
        finished as usize * 4 > 3 * ran.len(),
        "too few calls finish"
    );
}

/// Without the borrow checker, the same programs often break a rule. So if it
/// had a hole, these would find it.
#[test]
fn refused_programs_often_break_one() {
    let counts = std::sync::Mutex::new((0_u32, 0_u32));
    each(400, |seed| {
        let source = generate(seed);
        let mut compiler = Compiler::default();
        compiler.set_file("test", common::exported(&(format!("{PRELUDE}{source}\n"))));
        if compiler.check().is_empty() {
            return;
        }
        let mut faults = false;
        for (a, b, c) in ARGS {
            let mut program = Program::new(&compiler, "test", 0).expect("it is there");
            let args = [u64::from(a.cast_unsigned()), b.to_bits(), c as u64];
            faults |= matches!(program.call("test", &args), Err(Stop::Fault(_)));
        }
        let mut counts = counts.lock().expect("no panic");
        counts.0 += 1;
        counts.1 += u32::from(faults);
    });
    let (refused, faults) = *counts.lock().expect("no panic");
    eprintln!("{refused} refused, of which {faults} break a rule");
    assert!(refused > 0 && faults * 10 > refused);
}

/// A compiler that lives through edits gives what a new one does, for
/// programs with errors too. Each edit changes one line of the program or of
/// what it uses, or goes to another program.
#[test]
fn edits_give_what_a_new_compiler_does() {
    let counts = std::sync::Mutex::new((0_u32, 0_u32));
    each(100, |seed| {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut kept = Compiler::default();
        let mut source = format!("{PRELUDE}{}\n", generate(seed));
        for edit in 0..12 {
            let mut lines: Vec<String> = source.lines().map(Into::into).collect();
            let at = random.below(lines.len());
            match random.below(6) {
                0 => {
                    let other = format!("{PRELUDE}{}", generate(seed + 1000 * (edit + 1)));
                    lines = other.lines().map(Into::into).collect();
                }
                1 => drop(lines.remove(at)),
                2 => lines.insert(at, String::new()),
                3 => lines[at] = lines[at].replace('1', "2"),
                4 => lines[at] = lines[at].replace("0.5", "-0.0").replace('+', "-"),
                _ => {
                    let other = random.below(lines.len());
                    lines.swap(at, other);
                }
            }
            source = lines.join("\n") + "\n";
            kept.set_file("test", common::exported(&source));
            // An editor asks for errors alone, which must change nothing.
            if random.chance(30) {
                kept.check();
            }
            let mut new = Compiler::default();
            new.set_file("test", common::exported(&source));
            let show = |compiler: &Compiler| match compiler.compile("test") {
                Ok(module) => Ok((module.wasm.to_vec(), format!("{:?}", module.manifest))),
                Err(errors) => Err(errors),
            };
            let (edited, clean) = (show(&kept), show(&new));
            assert!(edited == clean, "seed {seed}, edit {edit}\n{source}");
            let mut counts = counts.lock().expect("no panic");
            counts.0 += 1;
            counts.1 += u32::from(clean.is_ok());
            // Back to one that compiles, so that edits are not all to errors.
            if clean.is_err() {
                source = format!("{PRELUDE}{}\n", generate(seed));
            }
        }
    });
    let (edits, compiled) = *counts.lock().expect("no panic");
    eprintln!("{compiled} of {edits} edits compile");
    assert!(compiled * 10 > edits);
}
