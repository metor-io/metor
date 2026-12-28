//! Classes that hold a `Slice`, and what they borrow.

mod common;

use common::{Host, compile, errors};
use wasmi::Val;

const READER: &str = "from dataclasses import dataclass
from typing import Literal

@dataclass
class Reader:
    rest: Slice[u8]
    read: i64 = 0

    def take(self: mut[Self], n: usize) -> Slice[u8]:
        first = self.rest[:n]
        self.rest = self.rest[n:]
        self.read += 1
        return first

    def one(self: mut[Self]) -> i64:
        return i64(self.take(1)[0])

    def left(self) -> i64:
        return i64(len(self.rest))

    def view(self) -> Slice[u8]:
        return self.rest

    def skip(self: own[Self], n: usize) -> Reader:
        self.rest = self.rest[n:]
        return self

@derive(Copy)
@dataclass
class Span[T]:
    items: Slice[T]
    name: str = \"none\"

class Words:
    text: str
    n: i64

    def __init__(self, text: str) -> None:
        self.text = text.strip()
        self.n = 0
        if self.text.startswith(\"#\"):
            self.text = self.text[1:]

    def next(self: mut[Self]) -> str:
        at = self.text.find(\" \")
        self.n += 1
        if at is None:
            word = self.text
            self.text = self.text[len(self.text):]
            return word
        word = self.text[:at]
        self.text = self.text[at + 1:]
        return word

class Both:
    lent: Slice[u8]
    own: FixedList[u8, Literal[4]]

    def __init__(self, xs: Slice[u8]) -> None:
        self.lent = xs
        self.own = FixedList()
        self.own.extend(xs)

    def first(self) -> Slice[u8]:
        return self.own[:1]

    def add(self: mut[Self]) -> None:
        self.own.append(1)

class Holder[T]:
    items: FixedList[T, Literal[3]]

    def __init__(self) -> None:
        self.items = FixedList()

def total(r: mut[Reader]) -> i64:
    sum: i64 = 0
    while len(r.rest) > 0:
        sum = sum * 10 + r.one()
    return sum

def of(xs: Slice[u8]) -> Reader:
    return Reader(xs)

def either(c: bool, a: Slice[u8], b: Slice[u8]) -> Reader:
    return Reader(a) if c else Reader(b, read=5)

def bytes() -> FixedList[u8, Literal[8]]:
    xs: FixedList[u8, Literal[8]] = FixedList()
    xs.extend(b\"\\x01\\x02\\x03\\x04\")
    return xs
";

fn run(body: &str) -> i64 {
    let source = format!("{READER}\n@export\ndef test(c: bool) -> i64:\n    {body}\n");
    let mut host: Host = compile(&[("test", &source)], "test");
    match host.call("test", &[Val::I32(1)]).expect("no trap") {
        Some(Val::I64(n)) => n,
        other => panic!("{other:?}"),
    }
}

/// What is wrong with `source` after the classes above, by its own lines.
fn refused(source: &str) -> Vec<String> {
    let before = READER.lines().count();
    let found = errors(&format!("{READER}{source}"));
    let found = found.iter().map(|error| {
        let (line, message) = error.split_once(": ").expect("a line");
        let line: usize = line.parse().expect("a number");
        format!("{}: {message}", line as i64 - before as i64)
    });
    found.collect()
}

#[test]
fn a_struct_can_hold_a_slice() {
    for (body, want) in [
        (
            "xs = bytes()\n    r = Reader(xs)\n    return total(r) * 10 + r.read",
            12344,
        ),
        (
            "xs = bytes()\n    r = Reader(xs[1:])\n    a = r.take(2)\n    return i64(a[1]) * 10 + r.left()",
            31,
        ),
        // What it gave out stays, though it has moved on.
        (
            "xs = bytes()\n    r = Reader(xs)\n    a = r.rest\n    r.one()\n    return i64(a[0]) * 10 + i64(r.rest[0])",
            12,
        ),
        (
            "xs = bytes()\n    r = of(xs)\n    r = r.skip(1)\n    return total(r)",
            234,
        ),
        (
            "xs = bytes()\n    r = Reader(xs)\n    s = copy(r)\n    r.one()\n    return total(s) * 1000 + total(r)",
            1_234_234,
        ),
        (
            "xs = bytes()\n    r = Reader(xs)\n    s = r\n    return total(s)",
            1234,
        ),
        (
            "xs = bytes()\n    r = either(c, xs, xs[1:])\n    return total(r) + r.read",
            1238,
        ),
        (
            "xs = bytes()\n    r = either(not c, xs, xs[1:])\n    return total(r) + r.read",
            242,
        ),
        (
            "xs = bytes()\n    r = Reader(xs)\n    if c:\n        r = Reader(xs[3:])\n    return total(r)",
            4,
        ),
        (
            "xs = bytes()\n    sum: i64 = 0\n    for i in range(3):\n        r = Reader(xs[i:])\n        sum += r.one()\n    return sum",
            6,
        ),
        (
            "ys = bytes()\n    r = Reader(ys)\n    for i in range(2):\n        r = Reader(r.rest[1:])\n    return total(r)",
            34,
        ),
        (
            "xs = bytes()\n    s = Span(xs[1:])\n    t = s\n    return i64(s.items[0]) + i64(len(t.items)) + i64(len(s.name))",
            9,
        ),
        (
            "v: Array[f64, Literal[2]] = [1.5, 2.5]\n    s = Span(v, name=\"ab\")\n    return i64(s.items[1] * 2.0) + i64(len(s.name))",
            7,
        ),
        (
            "w = Words(\" #one two three \")\n    a = w.next()\n    b = w.next()\n    return i64(len(a)) * 100 + i64(len(b)) * 10 + i64(len(w.next()))",
            335,
        ),
        (
            "w = Words(\"a b\")\n    if w.next() == \"a\" and w.next() == \"b\" and w.next() == \"\":\n        return w.n\n    return 0",
            3,
        ),
        // What it gives out borrows the list, and not the reader.
        (
            "xs = bytes()\n    r = Reader(xs)\n    a = r.take(1)\n    b = r.take(1)\n    return i64(a[0]) * 10 + i64(b[0])",
            12,
        ),
        // The list is free again once nothing borrows it.
        (
            "xs = bytes()\n    r = Reader(xs)\n    n = r.left()\n    xs.append(9)\n    return n + i64(len(xs))",
            9,
        ),
        ("return Reader(b\"abc\").left()", 3),
    ] {
        assert_eq!(run(body), want, "{body}");
    }
}

/// What a struct borrows is lent for as long as it is used.
#[test]
fn what_it_borrows_stays_lent() {
    let start = "def f(c: bool, out: mut[Reader]) -> i64:\n    xs = bytes()\n    ys = bytes()\n    r = Reader(xs)\n";
    for (body, line, wanted) in [
        (
            "    xs.append(1)\n    return r.left()",
            5,
            "`r` still borrows `xs`",
        ),
        (
            "    s = r\n    xs.append(1)\n    return s.left()",
            6,
            "`s` still borrows `xs`",
        ),
        (
            "    s = copy(r)\n    xs.append(1)\n    return s.left()",
            6,
            "`s` still borrows `xs`",
        ),
        (
            "    s = of(xs)\n    xs.append(1)\n    return s.left()",
            6,
            "`s` still borrows `xs`",
        ),
        (
            "    s = r.skip(1)\n    xs.append(1)\n    return s.left()",
            6,
            "`s` still borrows `xs`",
        ),
        (
            "    s = either(c, xs, ys)\n    ys.append(1)\n    return s.left()",
            6,
            "`s` still borrows `ys`",
        ),
        (
            "    s = Reader(xs) if c else Reader(ys)\n    ys.append(1)\n    return s.left()",
            6,
            "`s` still borrows `ys`",
        ),
        (
            "    s = Reader(ys)\n    if c:\n        s = r\n    xs.append(1)\n    return s.left()",
            8,
            "`s` still borrows `xs`",
        ),
        (
            "    a = r.rest\n    xs.append(1)\n    return i64(a[0])",
            6,
            "`a` still borrows `xs`",
        ),
        (
            "    a = r.rest[1:]\n    xs.append(1)\n    return i64(a[0])",
            6,
            "`a` still borrows `xs`",
        ),
        (
            "    a = r.view()\n    xs.append(1)\n    return i64(a[0])",
            6,
            "`a` still borrows `xs`",
        ),
        (
            "    a = r.take(1)\n    b = r.take(1)\n    xs.append(1)\n    return i64(a[0])",
            7,
            "`a` still borrows `xs`",
        ),
        // This one has a list of its own that a result could look into.
        (
            "    b = Both(xs)\n    a = b.first()\n    b.add()\n    return i64(a[0])",
            7,
            "`a` still borrows `b`",
        ),
        (
            "    b = Both(xs)\n    a = b.first()\n    xs.append(1)\n    return i64(a[0])",
            7,
            "`a` still borrows `xs`",
        ),
        (
            "    for x in r.rest:\n        xs.append(x)\n    return 0",
            6,
            "the loop borrows `xs`",
        ),
        (
            "    for i in range(3):\n        xs.append(1)\n        r.one()\n    return 0",
            6,
            "`r` still borrows `xs`",
        ),
        (
            "    s = Span(xs)\n    t = s\n    xs.append(1)\n    return i64(len(t.items))",
            7,
            "`t` still borrows `xs`",
        ),
        ("    s = r\n    return r.left()", 6, "`r` was moved to `s`"),
        // It cannot be made to borrow anything else.
        (
            "    r.rest = ys[1:]\n    return r.left()",
            5,
            "this can only become a part of itself",
        ),
        (
            "    out.rest = ys[1:]\n    return 0",
            5,
            "this can only become a part of itself",
        ),
        (
            "    out.rest = r.rest\n    return 0",
            5,
            "this can only become a part of itself",
        ),
        (
            "    out.rest = out.rest if c else ys[1:]\n    return 0",
            5,
            "this can only become a part of itself",
        ),
        (
            "    part = ys[1:]\n    out.rest = part\n    return 0",
            6,
            "this can only become a part of itself",
        ),
        (
            "    out = Reader(ys)\n    return 0",
            5,
            "`out` is a parameter",
        ),
        (
            "    r.rest[0] = 1\n    return 0",
            5,
            "a `Slice` is read-only",
        ),
    ] {
        let found = refused(&format!("{start}{body}"));
        let want = format!("{line}: {wanted}");
        assert!(
            found.len() == 1 && found[0].starts_with(&want),
            "{body}\n{found:#?}"
        );
    }
}

/// Nor can it leave with what ends here.
#[test]
fn nothing_outlives_what_it_borrows() {
    for (source, line, wanted) in [
        (
            "def f() -> Reader:\n    xs = bytes()\n    return Reader(xs)",
            3,
            "`xs` does not outlive this call",
        ),
        (
            "def f() -> Reader:\n    xs = bytes()\n    r = Reader(xs)\n    return r",
            4,
            "`xs` does not outlive this call",
        ),
        (
            "def f() -> Reader:\n    xs = bytes()\n    r = Reader(xs)\n    return copy(r)",
            4,
            "`xs` does not outlive this call",
        ),
        (
            "def f() -> Slice[u8]:\n    xs = bytes()\n    return Reader(xs).rest",
            3,
            "`xs` does not outlive this call",
        ),
        (
            "def f() -> Slice[u8]:\n    xs = bytes()\n    return of(xs).skip(1).rest",
            3,
            "`xs` does not outlive this call",
        ),
        (
            "def f() -> Reader:\n    return Reader(bytes())",
            2,
            "this borrows a value that does not outlive",
        ),
        (
            "def f(c: bool, a: Slice[u8]) -> Reader:\n    xs = bytes()\n    return Reader(a) if c else Reader(xs)",
            3,
            "`xs` does not outlive this call",
        ),
        (
            "def f(c: bool, a: Slice[u8]) -> Reader:\n    xs = bytes()\n    r = Reader(a)\n    if c:\n        r = Reader(xs)\n    return r",
            6,
            "`xs` does not outlive this call",
        ),
        (
            "class A:\n    s: Slice[u8]\n    def __init__(self) -> None:\n        xs = bytes()\n        self.s = xs[1:]",
            5,
            "`xs` does not outlive this call",
        ),
        (
            "class A:\n    s: Slice[u8]\n    def __init__(self, xs: own[FixedList[u8, Literal[8]]]) -> None:\n        self.s = xs[1:]",
            4,
            "`xs` does not outlive this call",
        ),
        (
            "@dataclass\nclass A:\n    s: Slice[i64] = [1, 2][1:]",
            3,
            "this borrows a value that does not outlive",
        ),
        (
            "@export\ndef f(*, s: Slice[i64] = [1, 2][1:]) -> None:\n    pass",
            2,
            "this borrows a value that does not outlive",
        ),
    ] {
        let found = refused(source);
        let want = format!("{line}: {wanted}");
        assert!(
            found.len() == 1 && found[0].starts_with(&want),
            "{source}\n{found:#?}"
        );
    }
}

#[test]
fn nothing_can_store_it() {
    let borrows = "a `Reader` borrows, so only a parameter, local, or result can be one";
    for (source, line, wanted) in [
        ("@dataclass\nclass A:\n    r: Reader", 3, borrows),
        (
            "@dataclass\nclass A:\n    r: FixedList[Reader, Literal[2]]",
            3,
            borrows,
        ),
        ("def f(r: Reader | None) -> None:\n    pass", 1, borrows),
        ("def f(r: Slice[Reader]) -> None:\n    pass", 1, borrows),
        ("def f() -> tuple[i64, Reader]:\n    return f()", 1, borrows),
        (
            "def f(r: Reader) -> None:\n    x: Array[Reader, Literal[2]]",
            2,
            borrows,
        ),
        (
            "def f(r: Holder[Reader]) -> None:\n    pass",
            1,
            "a type parameter cannot be `Reader`, which borrows",
        ),
        (
            "def f() -> None:\n    h = Holder[Reader]()",
            2,
            "a type parameter cannot be `Reader`, which borrows",
        ),
        (
            "def g[T](x: T) -> None:\n    pass\ndef f(r: Reader) -> None:\n    g(r)",
            4,
            "",
        ),
        (
            "def f(r: Reader) -> None:\n    x = (1, r)",
            2,
            "a tuple cannot hold a `Reader`",
        ),
        (
            "def f(r: Reader) -> None:\n    x = [copy(r), copy(r)]",
            2,
            "",
        ),
        ("X = Reader(b\"abc\")", 1, "a constant cannot be a `Reader`"),
        ("X: Reader = Reader(b\"abc\")", 1, ""),
        (
            "def f(r: Reader) -> i64:\n    match r:\n        case Reader(rest=a):\n            pass\n    return 1",
            2,
            "a `Reader` cannot be matched",
        ),
        ("def f(r: Reader) -> bool:\n    return r == r", 2, ""),
        (
            "@export\ndef f(*, r: Reader = Reader(b\"abc\")) -> None:\n    pass",
            2,
            "",
        ),
    ] {
        let found = refused(source);
        let want = format!("{line}: {wanted}");
        assert!(
            !found.is_empty() && found[0].starts_with(&want),
            "{source}\n{found:#?}"
        );
    }
}

/// Each way for a loan to get from one struct to another.
#[test]
fn loans_follow_every_path() {
    let helpers = "def items(s: Span[u8]) -> Slice[u8]:
    return s.items
def taken(r: own[Reader]) -> Slice[u8]:
    return r.rest
def again(s: Span[u8]) -> Span[u8]:
    return s
@dataclass
class Tagged(Reader):
    tag: str = \"t\"
@dataclass_transform(kw_only_default=True)
class Named:
    n: i64 = 0
    def me(self) -> i64:
        return self.n
class View(Named):
    of: Slice[u8]
def f(c: bool, n: usize) -> i64:
    xs = bytes()
";
    let lines = helpers.lines().count() + 1;
    for body in [
        "    a = items(Span(xs))\n",
        "    a = taken(Reader(xs))\n",
        "    a = again(Span(xs)).items\n",
        "    a = again(again(Span(xs))).items\n",
        "    a = Reader(xs).rest\n",
        "    a = Reader(xs).view()\n",
        "    a = Reader(xs).skip(1).view()\n",
        "    a = Tagged(xs).view()\n",
        "    a = Tagged(xs).rest\n",
        "    t = Tagged(xs)\n    a = t.take(1)\n",
        "    v = View(of=xs)\n    a = v.of\n",
        "    s = Span(xs) if c else Span(b\"abc\")\n    a = s.items\n",
        "    s = Span(b\"abc\")\n    s = again(Span(xs)) if c else s\n    a = s.items\n",
        "    s = Span(b\"abc\")\n    t = s\n    if c:\n        t = Span(xs)\n    s = t\n    a = s.items\n",
        "    s = Span(b\"abc\")\n    for i in range(2):\n        if i == 1:\n            s = Span(xs)\n    a = s.items\n",
        "    s = Span(b\"abc\")\n    while len(s.items) == 3:\n        s = Span(xs)\n    a = s.items\n",
        "    a: Slice[u8] = b\"abc\"\n    if c and len(Reader(xs).rest) > 0:\n        a = Reader(xs).rest\n",
    ] {
        let line = lines + body.lines().count();
        let source = format!(
            "from typing import dataclass_transform\n{helpers}{body}    xs.append(1)\n    return i64(a[0])"
        );
        let want = format!("{}: `a` still borrows `xs`", line + 1);
        assert_eq!(refused(&source), [want], "{body}");
    }
    // What a loop makes anew cannot be held from one turn to the next.
    for body in [
        "    r = Reader(xs)\n    for i in range(3):\n        ys = bytes()\n        n += len(r.rest)\n        r = Reader(ys)\n",
        "    s = Span(xs)\n    for i in range(3):\n        ys = bytes()\n        n += len(s.items)\n        s = Span(ys)\n",
    ] {
        let source = format!(
            "from typing import dataclass_transform\n{}{body}    return 0",
            helpers
                .replace("n: usize)", "m: usize)")
                .replace("    xs = bytes()\n", "    xs = bytes()\n    n = m\n")
        );
        let found = refused(&source);
        assert!(
            found.len() == 1 && found[0].contains("still borrows `ys`"),
            "{body}\n{found:#?}"
        );
    }
    let temp = "    a: Slice[u8] = b\"abc\"\n    for i in range(3):\n        b = Reader(bytes()).rest\n        m = a[0]\n        a = b\n";
    let source = format!("from typing import dataclass_transform\n{helpers}{temp}    return 0");
    assert!(!refused(&source).is_empty(), "{:#?}", refused(&source));
}
