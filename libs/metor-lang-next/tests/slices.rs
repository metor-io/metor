//! Slices, and what holds and lends them.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
type Four = Array[i32, Literal[4]]

@dataclass
class Box:
    n: i32
    xs: Four

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        self.xs[0] += 1
        return self.n

    def view(self) -> Slice[i32]:
        return self.xs[1:]

@dataclass
class Reader:
    rest: Slice[i32]
    count: i32 = 0

    def take(self: mut[Self], n: u32) -> Slice[i32]:
        first = self.rest[:n]
        self.rest = self.rest[n:]
        self.count += 1
        return first

    def one(self: mut[Self]) -> i32:
        return self.take(1)[0]

    def view(self) -> Slice[i32]:
        return self.rest

    def skip(self: Self, n: u32) -> Reader:
        self.rest = self.rest[n:]
        return self

class Both:
    lent: Slice[i32]
    own: Four

    def __init__(self, xs: Slice[i32]) -> None:
        self.lent = xs[1:]
        self.own = [9, 8, 7, 6]

    def first(self) -> Slice[i32]:
        return self.own[:1]

    def all(self) -> Slice[i32]:
        return self.lent

    def add(self: mut[Self]) -> None:
        self.own[0] += 1

def box(n: i32) -> Box:
    return Box(n, [n, n + 1, n + 2, n + 3])

def digits(xs: Slice[i32]) -> i32:
    n: i32 = 0
    for x in xs:
        n = n * 10 + x
    return n

def consume(b: Box) -> i32:
    return b.n

def of(xs: Slice[i32]) -> Reader:
    return Reader(xs)

def either(c: bool, a: Slice[i32], b: Slice[i32]) -> Reader:
    return Reader(a) if c else Reader(b, count=5)

def total(r: mut[Reader]) -> i32:
    sum: i32 = 0
    while len(r.rest) > 0:
        sum = sum * 10 + r.one()
    return sum

";

fn program(functions: &[(&str, &[(i32, i64)])]) -> Program {
    let mut source = HEAD.to_string();
    for (i, (body, _)) in functions.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    a: Four = [1, 2, 3, 4]\n    {body}\n\n");
    }
    Program::new(&source)
}

fn check(functions: &[(&str, &[(i32, i64)])]) {
    let mut program = program(functions);
    for (i, (body, cases)) in functions.iter().enumerate() {
        for (arg, want) in *cases {
            assert_eq!(program.int(&format!("f{i}"), &[*arg]), *want, "{body}");
        }
    }
}

#[test]
fn slices_view_part_of_an_array() {
    check(&[
        ("return digits(a) * 10 + digits(a[1:3])", &[(0, 12363)]),
        (
            "i = u32(n)\nreturn digits(a[i:]) * 1000 + digits(a[:i])",
            &[(0, 1_234_000), (1, 234_001), (4, 1234)],
        ),
        (
            "return digits(a[-3:]) * 1000 + digits(a[:-2])",
            &[(0, 234_012)],
        ),
        (
            "i = u32(n)\nv = a[1:]\nreturn digits(v[i:]) * 100 + digits(v[-2:]) + v[-1]",
            &[(0, 23438), (2, 438)],
        ),
        (
            "v = a[:]\nreturn i32(len(v)) * 100 + i32(len(v[1:1])) * 10 + v[u32(n)]",
            &[(2, 403)],
        ),
        (
            "return digits([5, 6, n]) * 100 + digits([7] * 2)",
            &[(1, 56177)],
        ),
        (
            "m = [[1, 2], [3, 4], [5, n]]\nt: i32 = 0\nfor row in m[1:]:\n    t = t * 100 + digits(row)\nreturn t",
            &[(6, 3456)],
        ),
        (
            "m = [[1, 2], [3, 4], [5, n]]\nv = m[1:]\nreturn v[1, 1] * 100 + digits(v[0]) + m[0, 1:][0]",
            &[(6, 636)],
        ),
        (
            "v: Slice[i32] = a if n > 0 else a[2:]\nreturn digits(v)",
            &[(0, 34), (1, 1234)],
        ),
        (
            "v: Slice[i32] | None = a[1:] if n > 0 else None\nreturn 0 if v is None else digits(v)",
            &[(0, 0), (1, 234)],
        ),
        ("v, k = a[1:], n\nreturn digits(v) + k", &[(5, 239)]),
        (
            "t: i32 = 0\nfor i, x in enumerate(a[1:]):\n    t = t * 10 + x * i32(i)\nreturn t",
            &[(0, 38)],
        ),
        (
            "rest = a[:]\nt: i32 = 0\nwhile len(rest) > 0:\n    t = t * 10 + rest[0]\n    rest = rest[1:]\nreturn t",
            &[(0, 1234)],
        ),
        (
            "rest = a[:]\nt: i32 = 0\nfor x in rest:\n    rest = a[:1]\n    t = t * 10 + x\nreturn t + i32(len(rest))",
            &[(0, 1235)],
        ),
        (
            "bs = [box(1), box(5)]\nv = bs[u32(n):]\nreturn v[0].n * 100 + digits(v[0].view()[1:])",
            &[(0, 134), (1, 578)],
        ),
        (
            "bs = [box(1), box(5)]\nt: i32 = 0\nfor b in bs[:]:\n    t += b.n\nreturn t",
            &[(0, 6)],
        ),
        (
            "vs = [a[1:], a[:1]]\nreturn digits(vs[u32(n)]) * 10 + digits(vs[1:][0])",
            &[(0, 2341), (1, 11)],
        ),
    ]);
}

/// A loan ends where the slice is last used.
#[test]
fn what_is_lent_can_change_after() {
    check(&[
        (
            "bs = [box(1), box(5)]\nv = bs[:]\nbs[0] = box(v[1].n + n)\nreturn bs[0].n",
            &[(2, 7)],
        ),
        (
            "v = a[1:]\nk = digits(v)\na[1] = 9\nreturn k * 10 + a[1]",
            &[(0, 2349)],
        ),
        (
            "b = box(1)\nv = b.view()\nk = digits(v)\nreturn b.bump() * 1000 + k",
            &[(0, 2234)],
        ),
        (
            "b = box(1)\nv = b.xs[1:]\nb.n = 7\nreturn b.n * 1000 + digits(v)",
            &[(0, 7234)],
        ),
        (
            "v = a[1:]\nb = box(n)\nv = b.view()\na[1] = 0\nreturn digits(v)",
            &[(3, 456)],
        ),
    ]);
}

#[test]
fn a_class_can_hold_a_slice() {
    check(&[
        (
            "r = Reader(a)\nreturn total(r) * 10 + r.count",
            &[(0, 12344)],
        ),
        (
            "r = Reader(a[1:])\nx = r.take(2)\ny = r.take(1)\nreturn digits(x) * 100 + digits(y) * 10 + i32(len(r.rest))",
            &[(0, 2340)],
        ),
        (
            "r = either(n > 0, a, a[2:])\nreturn digits(r.view()) * 10 + r.count",
            &[(0, 345), (1, 12340)],
        ),
        ("return digits(of(a).skip(1).rest)", &[(0, 234)]),
        (
            "b = Both(a)\nk = digits(b.all())\nb.add()\nreturn k * 100 + digits(b.first())",
            &[(0, 23410)],
        ),
        (
            "r = of(a)\nq = copy(r)\nr.one()\nreturn digits(q.rest) * 1000 + digits(r.rest)",
            &[(0, 1_234_234)],
        ),
        (
            "r = of(a)\nb = box(5)\nr.rest = b.view()\nreturn digits(r.rest)",
            &[(0, 678)],
        ),
        (
            "t = (of(a), n)\nreturn digits(t[0].rest) + t[1]",
            &[(1, 1235)],
        ),
    ]);
}

#[test]
fn a_bad_range_traps() {
    let bodies = [
        "return digits(a[u32(n):])",
        "return digits(a[:u32(n)])",
        "return digits(a[u32(n):1])",
        "return a[:][u32(n)]",
        "v = a[u32(n):]\nreturn v[-1]",
        "v = a[u32(n):]\nreturn digits(v[-2:])",
    ];
    let cases: Vec<(&str, &[(i32, i64)])> =
        bodies.into_iter().map(|body| (body, &[][..])).collect();
    let mut program = program(&cases);
    for (i, fine, traps) in [
        (0, 4, 5),
        (1, 4, 5),
        (2, 1, 2),
        (3, 3, 4),
        (4, 3, 4),
        (5, 2, 3),
    ] {
        let name = format!("f{i}");
        program.int(&name, &[fine]);
        assert!(program.traps(&name, &[traps]), "{}", cases[i].0);
    }
}

#[test]
fn mistakes_are_refused() {
    let mut wrong = 0;
    for source in [
        // They are only read.
        "def f(xs: Slice[i32]) -> None:\n    xs[0] = 1  # ERR a `Slice` is read-only",
        "def f(xs: Slice[Box]) -> None:\n    xs[0].n = 1  # ERR a `Slice` is read-only",
        "def f(xs: Slice[Box]) -> i32:\n    return xs[0].bump()  # ERR `bump` needs `mut[Box]`, but a `Slice` is read-only",
        "def f(xs: Slice[Box]) -> Box:\n    return xs[0]  # ERR cannot move out of a borrow",
        "def f(a: mut[Slice[i32]]) -> None:  # ERR a `Slice` is always a read-only borrow\n    pass",
        "def f(xs: Slice[i32]) -> None:\n    b = borrow_mut(xs)  # ERR a `Slice` is a borrow already",
        "def f(a: mut[Four]) -> None:\n    a[1:] = a[:3]  # ERR `a` is already borrowed",
        // Ranges that are known.
        "def f(a: Four) -> i32:\n    return digits(a[1:5])  # ERR this range is out of order or past the end",
        "def f(a: Four) -> i32:\n    return digits(a[3:2])  # ERR this range is out of order or past the end",
        "def f(a: Four) -> i32:\n    return digits(a[-5:])  # ERR this range is out of order or past the end",
        "def f(a: Four, i: u32) -> i32:\n    return digits(a[i:9])  # ERR this range is out of order or past the end",
        "def f(a: Slice[i32]) -> i32:\n    return digits(a[2:1])  # ERR this range is out of order or past the end",
        "def f(a: Four) -> i32:\n    return digits(a[::2])  # ERR a slice has no step",
        "def f(a: Four, i: i32) -> i32:\n    return digits(a[i:])  # ERR expected `u32`, found `i32`",
        "def f(a: Array[u8, Literal[2]]) -> i32:\n    return digits(a)  # ERR expected `Slice[i32]`, found `Array[u8, Literal[2]]`",
        // Loans.
        "def f(a: mut[Box]) -> u32:\n    v = a.view()\n    a.n = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Box]) -> u32:\n    v = a.xs[0:]\n    a.xs[0] = 1  # ERR `v` still borrows `a.xs`\n    return len(v)",
        "def f() -> u32:\n    a = box(1)\n    v = a.view()\n    a = box(2)  # ERR `v` still borrows `a`\n    return len(v)",
        "def f() -> u32:\n    a = box(1)\n    v = a.view()\n    consume(a)  # ERR `v` still borrows `a`\n    return len(v)",
        "def f() -> u32:\n    a = box(1)\n    v = a.view()\n    w = v[0:]\n    a.bump()  # ERR `w` still borrows `a`\n    return len(w)",
        "def f(a: mut[Array[Box, Literal[2]]]) -> u32:\n    v: Slice[Box] = a\n    w = v[0].view()\n    a[0].n = 1  # ERR `w` still borrows `a`\n    return len(w)",
        "def f(a: mut[Array[Box, Literal[2]]]) -> u32:\n    v = a[:]\n    w = v[0].xs[1:]\n    a[0].n = 1  # ERR `w` still borrows `a`\n    return len(w)",
        "def f(c: bool, p: Slice[i32]) -> u32:\n    a = box(1)\n    v = a.view() if c else p\n    a.bump()  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Box]) -> u32:\n    v: Slice[i32] = a.xs\n    n: u32 = 0\n    while n < 3:\n        n += len(v)\n        a.bump()  # ERR `v` still borrows `a.xs`\n    return n",
        "def f(p: Slice[i32]) -> u32:\n    v = p\n    n: u32 = 0\n    while n < 3:\n        a = box(1)  # ERR `v` still borrows `a`\n        n += len(v) + 1\n        v = a.view()\n    return n",
        "def f(p: Slice[i32]) -> u32:\n    v = p\n    n: u32 = 0\n    while n < 3:\n        w = v\n        v = box(1).view()  # ERR `w` still borrows a value built here\n        n += len(w) + 1\n    return n",
        "def f(a: mut[Four]) -> None:\n    for x in a[1:]:\n        a[0] = x  # ERR `a` is already borrowed",
        "def f(a: mut[Four]) -> u32:\n    v: Slice[i32] | None = a[1:]\n    a[0] = 1  # ERR `v` still borrows `a`\n    return 0 if v is None else len(v)",
        "def f(a: mut[Four]) -> u32:\n    vs = [a[1:], a[2:]]\n    a[0] = 1  # ERR `vs` still borrows `a`\n    return len(vs[0])",
        "def f(a: mut[Four]) -> i32:\n    r = Reader(a)\n    a[0] = 1  # ERR `r` still borrows `a`\n    return r.one()",
        "def f(a: mut[Four]) -> u32:\n    r = Reader(a)\n    v = r.take(1)\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Four]) -> u32:\n    v = of(a).skip(1).rest\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f(a: mut[Four]) -> u32:\n    b = Both(a)\n    v = b.first()\n    b.add()  # ERR `v` still borrows `b`\n    return len(v)",
        // It could be a slice of either, by its type.
        "def f(a: Four) -> u32:\n    b = Both(a)\n    v = b.all()\n    b.add()  # ERR `v` still borrows `b`\n    return len(v)",
        // What ends here cannot leave.
        "def f() -> Slice[i32]:\n    a = box(1)\n    return a.view()  # ERR `a` does not outlive this call",
        "def f() -> Slice[i32]:\n    return box(1).view()  # ERR does not outlive the call",
        "def f(a: Box) -> Slice[i32]:\n    return a.xs  # ERR `a` does not outlive this call",
        "def f(a: Four) -> Slice[i32]:\n    return a[1:]  # ERR `a` does not outlive this call",
        "def f() -> Slice[i32]:\n    a = [box(1), box(2)]\n    v: Slice[Box] = a\n    return v[0].view()  # ERR `a` does not outlive this call",
        "def f() -> Reader:\n    xs = box(1)\n    r = Reader(xs.xs)\n    return r  # ERR `xs` does not outlive this call",
        "def f() -> Slice[i32]:\n    xs = box(1)\n    return of(xs.xs).skip(1).rest  # ERR `xs` does not outlive this call",
        "def f(c: bool, a: Slice[i32]) -> Reader:\n    xs = box(1)\n    r = Reader(a)\n    if c:\n        r = Reader(xs.xs)\n    return r  # ERR `xs` does not outlive this call",
        "class A:\n    s: Slice[i32]\n    def __init__(self) -> None:\n        xs = [1, 2]\n        self.s = xs[1:]  # ERR `xs` does not outlive this call",
        "class A:\n    s: Slice[i32]\n    def __init__(self, xs: Four) -> None:\n        self.s = xs[1:]  # ERR `xs` does not outlive this call",
        "class A:\n    s: Slice[i32]\n    def __init__(self, b: mut[Box]) -> None:\n        self.s = b.xs[1:]\n        b.n = 1\n        b.xs[0] = 1  # ERR `self` still borrows `b.xs`",
        "class A:\n    own: Four\n    v: Slice[i32]\n    def __init__(self) -> None:\n        self.own = [1, 2, 3, 4]\n        self.v = self.own[1:]  # ERR `self` cannot borrow `self.own`, which is a part of it",
        "class A:\n    own: Box\n    v: Slice[i32]\n    def __init__(self) -> None:\n        self.own = box(1)\n        self.v = self.own.view()  # ERR `self` cannot borrow `self.own`",
        "class A:\n    own: Four\n    r: Reader\n    def __init__(self) -> None:\n        self.own = [1, 2, 3, 4]\n        self.r = Reader(self.own)  # ERR `self` cannot borrow `self.own`",
        "def f(xs: Slice[i32]) -> i32:\n    b = Both(xs)\n    b.lent = b.own[1:]\n    c = b  # ERR `b` still borrows `b.own`\n    return c.lent[0]",
        "def f() -> Slice[i32] | None:\n    b = box(1)\n    return b.view()  # ERR `b` does not outlive this call",
        // Nor go where a caller would not know of it.
        "def f(out: mut[Reader], ys: Slice[i32]) -> None:\n    out.rest = ys[1:]  # ERR a caller could not know that `out` now borrows `ys`",
        "def f(out: mut[Reader], b: ref[Box]) -> None:\n    out.rest = b.view()  # ERR a caller could not know that `out` now borrows `b`",
        "def f(out: mut[Reader], b: ref[Box]) -> None:\n    out.rest = Reader(b.xs).rest  # ERR a caller could not know that `out` now borrows `b.xs`",
        "def f(a: Four, b: Four) -> i32:\n    r = Reader(a)\n    q = borrow_mut(r)\n    q.rest = b[1:]  # ERR `q` can only hold what it borrows already, and not `b`\n    return r.one()",
    ] {
        wrong += usize::from(!is_marked_right(HEAD, source));
    }
    assert_eq!(wrong, 0);
}

#[test]
fn these_are_fine() {
    for source in [
        "def f(a: ref[Box]) -> Slice[i32]:\n    return a.xs[1:]",
        "def f(xs: Slice[Box]) -> Slice[i32]:\n    return xs[0].view()",
        "def f(r: mut[Reader], n: u32) -> None:\n    r.rest = r.rest[n:]",
        "def f(r: mut[Reader], n: u32) -> None:\n    q = borrow_mut(r)\n    q.rest = r_rest(q)[n:]\ndef r_rest(r: ref[Reader]) -> Slice[i32]:\n    return r.rest",
        "def f(a: mut[Four], b: Four) -> i32:\n    v = a[1:]\n    v = b[1:]\n    a[0] = 1\n    return v[0]",
        "def f(a: mut[Four], b: Four) -> i32:\n    r = Reader(a)\n    r = Reader(b)\n    a[0] = 1\n    return r.one()",
        "def f(m: Slice[Four]) -> Slice[i32]:\n    return m[0][1:]",
        "class Node:\n    kids: Slice[Node]\n    n: i32\ndef f(n: ref[Node]) -> i32:\n    return n.kids[0].n",
        "def f(a: mut[Four]) -> i32:\n    r = Reader(a[1:])\n    k = r.count\n    a[0] = k\n    return k",
    ] {
        assert!(is_marked_right(HEAD, source), "{source}");
    }
}
