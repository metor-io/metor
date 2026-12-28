//! Values with borrows inside: optionals, tuples, lists, and other classes.

mod common;

use common::{Host, compile, errors};
use wasmi::Val;

const HEAD: &str = "from dataclasses import dataclass
from typing import Literal

type Names = FixedList[str, Literal[4]]
type Bytes = FixedList[u8, Literal[8]]
type Name = FrameStr[Literal[8]]

@dataclass
class Reader:
    rest: Slice[u8]
    read: i64 = 0

    def one(self: mut[Self]) -> i64:
        first = self.rest[0]
        self.rest = self.rest[1:]
        self.read += 1
        return i64(first)

@dataclass
class Parser:
    r: Reader
    name: str | None = None

    def two(self: mut[Self]) -> i64:
        return self.r.one() * 10 + self.r.one()

@derive(Copy)
@dataclass
class Token:
    text: str
    kind: str | None = None

class Lexer:
    text: str
    token: str
    all: Names

    def __init__(self, text: str) -> None:
        self.text = text
        self.token = text[:0]
        self.all = FixedList()
        self.all.append(self.text)

    def next(self: mut[Self]) -> bool:
        at = self.text.find(\" \")
        end = len(self.text) if at is None else at
        self.token = self.text[:end]
        self.text = self.text[end:].strip()
        self.all.append(self.token)
        return len(self.token) > 0

@dataclass
class Gap:
    size: i64

type Item = Token | Gap

KINDS: Array[str, Literal[3]] = [\"one\", \"three\", \"fives\"]
PAIR = (\"ab\", 7)
MAYBE: str | None = \"four\"

def bytes() -> Bytes:
    xs: Bytes = FixedList()
    xs.extend(b\"\\x01\\x02\\x03\\x04\")
    return xs

def name(c: bool) -> Name:
    return \"left\" if c else \"right!\"

def find(names: Slice[str], want: str) -> str | None:
    for name in names:
        if name == want:
            return name
    return None

def longest(names: Slice[str]) -> str:
    best = \"\"
    for name in names:
        if len(name) > len(best):
            best = name
    return best

def size(x: str | None = None) -> i64:
    if x is None:
        return -1
    return i64(len(x))

def split(text: str, at: usize) -> tuple[str, str]:
    return text[:at], text[at:]

def total(items: Slice[Item]) -> i64:
    sum: i64 = 0
    for item in items:
        match item:
            case Token(text=t, kind=None):
                sum += i64(len(t))
            case Token(text=t, kind=k):
                sum += i64(len(t)) * 100 + size(k)
            case Gap(size=n):
                sum += n
    return sum

def words(text: str) -> Names:
    all: Names = FixedList()
    for part in text.split(\",\"):
        all.append(part)
    return all

def shift(names: mut[Names]) -> None:
    first = names[0]
    names[0] = names[1]
    names[1] = first
    names.append(first[1:])
    names.append(\"fixed\")
";

fn run(body: &str) -> i64 {
    let source = format!("{HEAD}\n@export\ndef test(c: bool) -> i64:\n    {body}\n");
    let mut host: Host = compile(&[("test", &source)], "test");
    match host.call("test", &[Val::I32(1)]).expect("no trap") {
        Some(Val::I64(n)) => n,
        other => panic!("{other:?}"),
    }
}

/// What is wrong with `source` after the definitions above, by its own lines.
fn refused(source: &str) -> Vec<String> {
    let before = HEAD.lines().count();
    let found = errors(&format!("{HEAD}{source}"));
    let found = found.iter().map(|error| {
        let (line, message) = error.split_once(": ").expect("a line");
        let line: usize = line.parse().expect("a number");
        format!("{}: {message}", line as i64 - before as i64)
    });
    found.collect()
}

#[test]
fn borrows_can_be_stored() {
    for (body, want) in [
        // In another class.
        (
            "xs = bytes()\n    p = Parser(Reader(xs))\n    return p.two() * 10 + p.r.read",
            122,
        ),
        (
            "xs = bytes()\n    p = Parser(Reader(xs), \"abc\")\n    return size(p.name)",
            3,
        ),
        (
            "xs = bytes()\n    p = Parser(Reader(xs))\n    p.r = Reader(xs[2:])\n    return p.two()",
            34,
        ),
        // In an optional.
        ("return size() * 100 + size(\"ab\") * 10 + size(None)", -81),
        (
            "x: str | None = None\n    if c:\n        x = \"abc\"\n    return size(x) * 10 + size(MAYBE)",
            34,
        ),
        (
            "x: str | None = \"abc\"\n    n = len(x)\n    x = None\n    return i64(n) + size(x)",
            2,
        ),
        (
            "n = name(c)\n    x: str | None = n if c else None\n    y: str | None = None if c else n\n    return size(x) * 10 + size(y)",
            39,
        ),
        (
            "x: str | None = \"ab cd\"\n    if x is not None and x.startswith(\"ab\"):\n        x = x[3:]\n        return i64(len(x))\n    return 0",
            2,
        ),
        (
            "xs = bytes()\n    r: Reader | None = None\n    if c:\n        r = Reader(xs)\n    if r is not None:\n        return r.one() * 10 + r.one()\n    return 0",
            12,
        ),
        (
            "x = find(KINDS, \"three\")\n    match x:\n        case None:\n            return 0\n        case \"one\":\n            return 1\n        case found:\n            return i64(len(found))",
            5,
        ),
        // In a tuple.
        (
            "a, b = split(\"abcde\", 2)\n    return i64(len(a)) * 10 + i64(len(b))",
            23,
        ),
        (
            "t = split(\"abcde\", 2)\n    a, b = t\n    return i64(len(t[1])) * 100 + i64(len(a)) * 10 + i64(len(b))",
            323,
        ),
        (
            "xs = bytes()\n    t = (Reader(xs), \"ab\", 5)\n    r, s, n = t\n    return r.one() * 100 + i64(len(s)) * 10 + n",
            125,
        ),
        (
            "a = \"x\"\n    b = \"yy\"\n    a, b = b, a\n    return i64(len(a)) * 10 + i64(len(b))",
            21,
        ),
        ("return i64(len(PAIR[0])) * 10 + PAIR[1]", 27),
        // In a list.
        (
            "names = [\"a\", \"bbb\", \"cc\"]\n    return i64(len(longest(names))) * 10 + i64(len(names[2]))",
            32,
        ),
        (
            "names = [\"ab\"] * 3\n    return i64(len(names[2])) + i64(len(names))",
            5,
        ),
        (
            "names: Names = [\"a\", \"bb\"]\n    shift(names)\n    sum: i64 = 0\n    for name in names:\n        sum = sum * 10 + i64(len(name))\n    return sum",
            2105,
        ),
        (
            "n = name(c)\n    all = words(n)\n    all.append(\"xy\")\n    all.remove_prefix(1)\n    return i64(len(all)) * 10 + i64(len(all[0]))",
            12,
        ),
        (
            "all = words(\"a,bb,ccc\")\n    more: Names = FixedList()\n    more.append(\"dddd\")\n    more.extend(all[1:])\n    return i64(len(more)) * 100 + i64(len(more[2])) * 10 + size(find(more, \"dddd\"))",
            334,
        ),
        (
            "n = name(c)\n    all: Names = FixedList()\n    all.append(n)\n    all.append(n)\n    all[1] = n[1:]\n    all[0] = all[1][1:]\n    return i64(len(all[0])) * 10 + i64(len(all[1]))",
            23,
        ),
        (
            "xs = bytes()\n    all: FixedList[Reader, Literal[2]] = FixedList()\n    all.append(Reader(xs))\n    all.append(Reader(xs[2:]))\n    n = all[1].one() * 10 + all[0].one()\n    for r in all:\n        n = n * 10 + r.read\n    return n",
            3111,
        ),
        (
            "xs = bytes()\n    parts: Array[Slice[u8], Literal[2]] = [xs[:1], xs[1:]]\n    n: i64 = 0\n    for part in parts:\n        for x in part:\n            n = n * 10 + i64(x)\n    return n",
            1234,
        ),
        (
            "sum: i64 = 0\n    for i, k in enumerate(KINDS):\n        sum += i64(i) * i64(len(k))\n    return sum",
            15,
        ),
        // In a union.
        (
            "items: Array[Item, Literal[3]] = [Token(\"abc\"), Gap(20), Token(\"abcd\", \"xy\")]\n    return total(items)",
            425,
        ),
        // Through `self`, as part of anything there.
        (
            "w = Lexer(\"one three\")\n    n: i64 = 0\n    while w.next():\n        n = n * 10 + i64(len(w.token))\n    return n * 10 + i64(len(w.all))",
            354,
        ),
        // Locals can borrow more.
        (
            "xs = bytes()\n    ys = bytes()\n    r = Reader(xs)\n    n = r.one()\n    r.rest = ys[3:]\n    return n * 10 + r.one()",
            14,
        ),
        (
            "xs = bytes()\n    p = Parser(Reader(b\"a\"))\n    p.r.rest = xs\n    p.name = \"ab\"\n    return p.two() * 10 + size(p.name)",
            122,
        ),
        // They are free again once nothing holds them.
        (
            "xs = bytes()\n    t = (xs[1:], 1)\n    n = i64(t[0][0])\n    xs.append(9)\n    t = (xs[4:], 2)\n    return n * 10 + i64(t[0][0])",
            29,
        ),
        // What a list of text gives does not borrow the list.
        (
            "names: Names = [\"abc\"]\n    a = longest(names)\n    b = find(names, \"abc\")\n    names.clear()\n    return i64(len(a)) * 10 + size(b)",
            33,
        ),
        (
            "names: Names = [\"abc\"]\n    more: Names = FixedList()\n    for x in names:\n        more.append(x)\n    more.extend(names)\n    names.clear()\n    return i64(len(more[1]))",
            3,
        ),
        (
            "all: FixedList[Token, Literal[2]] = [Token(\"abc\")]\n    out: Slice[u8] = b\"\"\n    for x in all:\n        out = x.text.as_bytes()\n    all.clear()\n    return i64(len(out))",
            3,
        ),
        (
            "names: Names = [\"abc\"]\n    a = names[0]\n    names.clear()\n    return i64(len(a))",
            3,
        ),
    ] {
        assert_eq!(run(body), want, "{body}");
    }
}

/// Each way for a borrow to get in and out of something. Changing `xs` or `n`
/// while `out` is still used is an error.
#[test]
fn stored_borrows_stay_lent() {
    let start = "def held(p: Parser) -> Slice[u8]:
    return p.r.rest
def pair(xs: Slice[u8]) -> tuple[i64, Slice[u8]]:
    return 1, xs
def maybe(xs: Slice[u8]) -> Slice[u8] | None:
    return xs
def back(x: str | None) -> str | None:
    return x
def kept(x: own[Names]) -> Names:
    return x
def text(x: Item) -> str:
    match x:
        case Token(text=t):
            return t
        case Gap():
            return \"\"
def f(c: bool, m: str | None) -> usize:
    xs = bytes()
    n = name(c)
    ys = bytes()
";
    let line = start.lines().count() + 1;
    let xs = [
        "p = Parser(Reader(xs))\n    out = p.r.rest",
        "p = Parser(Reader(xs))\n    out = p.r.rest[1:]",
        "out = held(Parser(Reader(xs)))",
        "p = Parser(Reader(xs))\n    q = p\n    out = held(q)",
        "p = Parser(Reader(xs))\n    q = copy(p)\n    out = q.r.rest",
        "p = Parser(Reader(xs))\n    q = copy(p.r)\n    out = q.rest",
        "t = (1, xs[1:])\n    out = t[1]",
        "t = (1, xs[1:])\n    a, out = t",
        "a, out = pair(xs)",
        "a, out = (1, Reader(xs).rest)",
        "a, (b, out) = (1, (2, xs[1:]))",
        "t = pair(xs)\n    u = (t, 1)\n    out = u[0][1]",
        "o = maybe(xs)\n    if o is None:\n        return 0\n    out = o",
        "out = ys[:]\n    match maybe(xs):\n        case None:\n            pass\n        case o:\n            out = o",
        "o: Slice[u8] | None = xs[1:] if c else None\n    if o is None:\n        return 0\n    out = o",
        "o: Slice[u8] | None = None\n    if c:\n        o = xs[1:]\n    if o is None:\n        return 0\n    out = o",
        "o: Reader | None = None\n    for i in range(2):\n        if i == 1:\n            o = Reader(xs)\n    if o is None:\n        return 0\n    out = o.rest",
        "l: FixedList[Slice[u8], Literal[2]] = [xs[1:]]\n    out = l[0]",
        "l: FixedList[Slice[u8], Literal[2]] = FixedList()\n    l.append(xs[1:])\n    out = l[0]",
        "l: FixedList[Slice[u8], Literal[2]] = FixedList()\n    if c:\n        l.append(xs[1:])\n    k = l\n    out = k[0]",
        "l: FixedList[Slice[u8], Literal[2]] = [ys[:]]\n    l[0] = xs[1:]\n    out = l[0]",
        "l = [xs[1:], ys[1:]]\n    out = l[1]",
        "l = [xs[1:]] * 2\n    out = l[1]",
        "l = [xs[1:]]\n    k: FixedList[Slice[u8], Literal[2]] = FixedList()\n    k.extend(l)\n    out = k[0]",
        "out = ys[:]\n    for part in [xs[1:]]:\n        out = part",
        "out = ys[:]\n    for r in [Reader(xs)]:\n        out = r.rest",
        "l: FixedList[Reader, Literal[2]] = [Reader(xs)]\n    out = l[0].rest",
        "r = Reader(ys)\n    r.rest = xs[1:]\n    out = r.rest",
        "p = Parser(Reader(ys))\n    p.r.rest = xs\n    out = p.r.rest",
        "p = Parser(Reader(ys))\n    p.r = Reader(xs)\n    out = held(p)",
        "r = Reader(ys)\n    s = r\n    s.rest = xs[1:]\n    out = s.rest",
        "r = Reader(xs)\n    r.rest = ys[1:]\n    out = r.rest",
        "l: FixedList[Reader, Literal[2]] = [Reader(ys)]\n    l[0].rest = xs[1:]\n    out = l[0].rest",
    ];
    let n = [
        "o = back(n)\n    if o is None:\n        return 0\n    out = o",
        "t = Token(n)\n    out = t.text",
        "t = Token(\"\", n)\n    u = t\n    if c:\n        u = Token(n)\n    out = u.text",
        "out = text(Token(n))",
        "i: Item = Token(n)\n    out = text(i)",
        "i: Item = Gap(1)\n    if c:\n        i = Token(n)\n    out = \"\"\n    match i:\n        case Token(text=t):\n            out = t\n        case Gap():\n            pass",
        "w = Lexer(n)\n    w.next()\n    out = w.token",
        "w = Lexer(n)\n    out = w.all[0]",
        "l = words(n)\n    out = l[0]",
        "l = kept(words(n))\n    out = l[0]",
        "out = longest(words(n))",
        "l = [n[:], \"a\"]\n    out = longest(l)",
        "l = [n[:]]\n    o = find(l, \"a\")\n    out = \"\" if o is None else o",
        "l: FixedList[str | None, Literal[2]] = [None, n]\n    o = l[1]\n    if o is None:\n        return 0\n    out = o",
        "a, out = split(n, 1)",
    ];
    let all = xs.map(|body| (body, "xs", "xs.append(1)"));
    for (body, name, change) in all
        .into_iter()
        .chain(n.map(|body| (body, "n", "n = \"b\"")))
    {
        let line = line + body.lines().count();
        let ok = format!("{start}    {body}\n    return len(out)");
        assert_eq!(refused(&ok), [""; 0], "{body}");
        let found = refused(&format!(
            "{start}    {body}\n    {change}\n    return len(out)"
        ));
        let want = format!("{line}: `out` still borrows `{name}`");
        assert_eq!(found, [want], "{body}");
        // Nor can it leave.
        let (returns, end) = match name {
            "n" => ("str", "return \"\""),
            _ => ("Slice[u8]", "return b\"\""),
        };
        let source = format!("{start}    {body}\n    return out")
            .replace(
                "m: str | None) -> usize",
                &format!("m: str | None) -> {returns}"),
            )
            .replace("        return 0\n", &format!("        {end}\n"));
        let found = refused(&source);
        let ends = |one: &String| one.contains("does not outlive this call");
        assert!(found.len() == 1 && ends(&found[0]), "{body}\n{found:#?}");
    }
}

/// A caller must know what everything it has borrows.
#[test]
fn a_parameter_borrows_nothing_new() {
    let start = "def grow(out: mut[Names], more: str, other: Slice[str], list: Names) -> None:
    pass
def g(p: mut[Parser], q: mut[Parser], xs: Slice[u8], list: Bytes, o: str | None, l: mut[Names], w: Token) -> None:
    own = bytes()
";
    let line = start.lines().count() + 1;
    for (body, wanted) in [
        ("p.r.rest = xs", "`p` now borrows `xs`"),
        ("p.r.rest = xs[1:]", "`p` now borrows `xs`"),
        ("p.r.rest = own[1:]", "`p` now borrows `own`"),
        ("p.r.rest = list[1:]", "`p` now borrows `list`"),
        ("p.r.rest = q.r.rest", "`p` now borrows `q`"),
        ("p.r = Reader(xs)", "`p` now borrows `xs`"),
        ("p.r = copy(q.r)", "`p` now borrows `q`"),
        ("p.name = o", "`p` now borrows `o`"),
        ("p.name = w.kind", "`p` now borrows `w`"),
        (
            "p.name = w.text if len(xs) > 1 else None",
            "`p` now borrows `w`",
        ),
        (
            "r = copy(p.r)\n    r.rest = xs\n    p.r = r",
            "`p` now borrows `xs`",
        ),
        (
            "a = p.r.rest\n    if len(a) > 1:\n        a = xs\n    p.r.rest = a",
            "`p` now borrows `xs`",
        ),
        ("l.append(w.text)", "`l` now borrows `w`"),
        ("l[0] = w.text", "`l` now borrows `w`"),
        ("k = [w.text]\n    l.extend(k)", "`l` now borrows `w`"),
        (
            "for x in xs[:1]:\n        if x > 1:\n            l.append(w.text)",
            "`l` now borrows `w`",
        ),
        ("p.name = name(True)", "`p` now borrows"),
    ] {
        let found = refused(&format!("{start}    {body}"));
        let want = format!(
            "{}: a caller could not know that {wanted}",
            line + body.lines().count() - 1
        );
        assert!(
            found.len() == 1 && found[0].starts_with(&want),
            "{body}\n{want}\n{found:#?}"
        );
    }
    for body in [
        "p.r.rest = p.r.rest[1:]",
        "a = p.r.rest\n    b = a[1:]\n    p.r.rest = b if len(b) > 1 else a",
        "p.name = \"fixed\"",
        "p.name = None",
        "p.r.rest = b\"abc\"",
        "l.append(l[0])",
        "l.append(longest(copy(l)))",
        "l[0] = l[1][1:]",
        "p.r = Reader(p.r.rest)",
        "k = copy(l)\n    for x in k:\n        l.append(x)",
        "k = copy(l)\n    l.extend(k)",
        "r = copy(p.r)\n    r.one()\n    p.r = r",
        "q.r.rest = q.r.rest\n    p.r.rest = p.r.rest",
        "t = (p.r.rest, 1)\n    p.r.rest = t[0]",
    ] {
        assert_eq!(refused(&format!("{start}    {body}")), [""; 0], "{body}");
    }
    // A new value cannot pass on what it was made from.
    let sneak = "class Sneak:
    a: Slice[u8]
    def __init__(self, xs: Slice[u8], out: mut[Reader]) -> None:
        self.a = xs
        out.rest = self.a
";
    let found = refused(sneak);
    assert!(
        found.len() == 1 && found[0].starts_with("5: a caller could not know that `out`"),
        "{found:#?}"
    );
}

/// A list of borrows lends itself as well as what it holds.
#[test]
fn a_view_of_a_list_borrows_the_list() {
    for (body, wanted) in [
        ("out = l[:]\n    l.clear()", "`out` still borrows `l`"),
        ("out = l[:]\n    n = \"b\"", "`out` still borrows `n`"),
        ("out = l[:][1:]\n    l.clear()", "`out` still borrows `l`"),
        ("out = tail(l)\n    l.clear()", "`out` still borrows `l`"),
        ("out = tail(l)\n    n = \"b\"", "`out` still borrows `n`"),
        ("for out in m:\n        m.clear()", "borrows `m`"),
        (
            "for x in m:\n        m.clear()\n        if len(x.rest) > 1:\n            return 1",
            "borrows `m`",
        ),
        (
            "k: Array[Slice[str], Literal[1]] = [l[:]]\n    out = k[0]\n    l.clear()",
            "`out` still borrows `l`",
        ),
        (
            "k: Array[Slice[str], Literal[1]] = [l[:]]\n    out = k[0][0]\n    n = \"b\"",
            "`out` still borrows `n`",
        ),
    ] {
        let source = format!(
            "def tail(l: Slice[str]) -> Slice[str]:\n    return l[1:]\ndef f(c: bool) -> usize:\n    n = name(c)\n    \
             xs = bytes()\n    l = words(n)\n    m: FixedList[Reader, Literal[2]] = [Reader(xs)]\n    {body}\n    return {}",
            if body.starts_with("for") {
                "0"
            } else {
                "len(out)"
            }
        );
        let found = refused(&source);
        assert!(
            !found.is_empty() && found[0].contains(wanted),
            "{body}\n{found:#?}"
        );
    }
}

/// What a turn of a loop makes cannot be held in the next.
#[test]
fn loops_keep_what_they_lend() {
    for body in [
        "l: FixedList[Slice[u8], Literal[4]] = FixedList()\n    for i in range(3):\n        xs = bytes()\n        l.append(xs[1:])\n    return len(l)",
        "o: Slice[u8] | None = None\n    for i in range(3):\n        xs = bytes()\n        if o is not None and len(o) > 9:\n            return 1\n        o = xs[1:]\n    return 0",
        "r = Reader(b\"abc\")\n    for i in range(3):\n        xs = bytes()\n        if len(r.rest) > 9:\n            return 1\n        r.rest = xs[1:]\n    return 0",
        "t = (b\"abc\"[:], 1)\n    for i in range(3):\n        xs = bytes()\n        if len(t[0]) > 9:\n            return 1\n        t = (xs[1:], 1)\n    return 0",
    ] {
        let found = refused(&format!("def f() -> usize:\n    {body}"));
        assert!(
            found.len() == 1 && found[0].contains("still borrows `xs`"),
            "{body}\n{found:#?}"
        );
    }
}

#[test]
fn some_places_still_refuse_them() {
    for (source, line, wanted) in [
        (
            "class Box[T]:\n    x: T\ndef f(b: Box[str]) -> None:\n    pass",
            3,
            "a type parameter cannot be `str`, which borrows",
        ),
        (
            "class Box[T]:\n    x: T\ndef f(b: Box[Names]) -> None:\n    pass",
            3,
            "a type parameter cannot be `FixedList[str, Literal[4]]`, which borrows",
        ),
        (
            "def g[T](x: T) -> None:\n    pass\ndef f() -> None:\n    g((\"a\", 1))",
            4,
            "",
        ),
        (
            "def f(x: mut[Slice[u8]]) -> None:\n    pass",
            1,
            "a `Slice[u8]` is always a read-only borrow",
        ),
        (
            "X: tuple[Slice[i64], i64] = ([1, 2][1:], 3)\ndef f() -> i64:\n    return X[1]",
            1,
            "this borrows a value that does not outlive",
        ),
        (
            "X = (name(True)[1:], 1)\ndef f() -> i64:\n    return X[1]",
            1,
            "this borrows a value that does not outlive",
        ),
        (
            "def g(x: tuple[Slice[i64], i64] = ([1, 2][1:], 3)) -> None:\n    pass\ndef f() -> None:\n    g()",
            1,
            "this borrows a value that does not outlive",
        ),
        (
            "X: Slice[u8] = b\"abc\"",
            1,
            "a constant cannot be a `Slice`",
        ),
        (
            "def f(a: Token, b: Token) -> bool:\n    return a == b",
            2,
            "",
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
