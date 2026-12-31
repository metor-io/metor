//! `with`, which runs an `__exit__` however its block is left.

mod common;

use common::{Program, errors, is_marked_right};

const HEAD: &str = "
from typing import Literal

@dataclass
class Row:
    n: i64
    k: i64

# Lends its rows, one after another.
class Table:
    count: u32
    rows: Array[Row, Literal[3]]

    def __init__(self) -> None:
        self.count = 0
        self.rows = [Row(0, 0), Row(0, 0), Row(0, 0)]

    def __enter__(self: mut[Self]) -> mut[Row]:
        return self.rows[self.count]

    def __exit__(self: mut[Self], *_: object) -> None:
        self.count += 1

    def sum(self) -> i64:
        n = i64(self.count) * 1000
        for r in self.rows:
            n += r.n + r.k
        return n

@dataclass
class Book:
    table: Table

    def pages(self: mut[Self]) -> mut[Table]:
        return self.table

# Counts up as it enters and leaves.
@dataclass
class Guard:
    n: i64 = 1

    def __enter__(self: mut[Self]) -> i64:
        self.n *= 10
        return self.n

    def __exit__(self: mut[Self], *_: object) -> None:
        self.n += 1

@dataclass
class Quiet:
    n: i64

    def __enter__(self) -> None:
        pass

    def __exit__(self, *_: object) -> None:
        pass

@dataclass
class Locked:
    row: Row
    is_open: bool = False

    def __enter__(self: mut[Self]) -> ref[Row]:
        self.is_open = True
        return self.row

    def __exit__(self: mut[Self], *_: object) -> None:
        self.is_open = False

class Context(Protocol):
    def __enter__(self: mut[Self]) -> i64: ...
    def __exit__(self: mut[Self], *_: object) -> None: ...

class Counts(Context):
    n: i64

    def __init__(self) -> None:
        self.n = 3

    def __enter__(self: mut[Self]) -> i64:
        return self.n

    def __exit__(self: mut[Self], *_: object) -> None:
        self.n += 1

def twice[T: Context](of: mut[T]) -> i64:
    with of as a:
        pass
    with of as b:
        return a * 10 + b

def early(g: mut[Guard], c: bool) -> i64:
    with g as n:
        if c:
            return g2()
        return n

def g2() -> i64:
    return 1

def made(g: mut[Guard], c: bool) -> Row:
    with g as n:
        row = Row(n, n)
        if c:
            return row
        row.k = 0
        return row

def nothing(g: mut[Guard], c: bool) -> None:
    with g:
        if c:
            return

def lent(g: mut[Guard], t: mut[Table]) -> mut[Row]:
    with g:
        return t.rows[1]

";

/// Each body, and what it returns for `False` and for `True`.
#[test]
fn leaving_a_block_runs_its_exit() {
    for (body, no, yes) in [
        (
            "g = Guard()\n    with g as n:\n        n += 1\n    return g.n * 100 + n",
            1111,
            1111,
        ),
        (
            "g = Guard()\n    with g:\n        if c:\n            return 5\n    return g.n",
            11,
            5,
        ),
        (
            "g = Guard()\n    x = early(g, c)\n    return g.n * 100 + x",
            1110,
            1101,
        ),
        (
            "g = Guard()\n    r = made(g, c)\n    return g.n * 100 + r.n + r.k",
            1110,
            1120,
        ),
        ("g = Guard()\n    nothing(g, c)\n    return g.n", 11, 11),
        // The result is worked out before the exit.
        (
            "g = Guard()\n    n = g.n\n    with g:\n        n = 7\n    return n + g.n",
            18,
            18,
        ),
        // The inner one leaves first.
        (
            "g = Guard()\n    h = Guard(2)\n    with g as a, h as b:\n        s = a + b\n    return s * 1000 + g.n + h.n",
            30032,
            30032,
        ),
        (
            "t = Table()\n    with t:\n        with Guard() as n:\n            if c:\n                return n\n    return t.sum()",
            1000,
            10,
        ),
        ("with Guard(4) as n:\n        pass\n    return n", 40, 40),
        (
            "q = Quiet(3)\n    with q:\n        n = q.n\n    return n",
            3,
            3,
        ),
        (
            "g = Guard()\n    for i in range(3):\n        with g:\n            for j in range(4):\n                if c:\n                    break\n                if j == 2:\n                    continue\n    return g.n",
            1111,
            1111,
        ),
        (
            "g = Guard()\n    for i in range(3):\n        with g:\n            if c and i == 1:\n                break\n    return g.n",
            1111,
            111,
        ),
        (
            "g = Guard()\n    for i in range(3):\n        with g:\n            if c or i == 1:\n                continue\n            g3 = 1\n    return g.n",
            1111,
            1111,
        ),
        // This `break` ends the outer loop, and leaves the block between them.
        (
            "g = Guard()\n    for i in range(3):\n        with g:\n            for j in range(2):\n                pass\n            else:\n                if c:\n                    break\n    return g.n",
            1111,
            11,
        ),
        // The same name again, for another place.
        (
            "t = Table()\n    for i in range(2):\n        with t as r:\n            r.n = 5\n            if c:\n                continue\n            r.k = 1\n    with t as r:\n        r.k = 2\n    return t.sum()",
            3014,
            3012,
        ),
        (
            "b = Book(Table())\n    with b.pages() as r:\n        r.n = 4\n    return b.table.sum()",
            1004,
            1004,
        ),
        (
            "l = Locked(Row(2, 3))\n    with l as r:\n        n = r.n + r.k\n    return n if not l.is_open else 0",
            5,
            5,
        ),
        ("k = Counts()\n    return twice(k) * 10 + k.n", 345, 345),
        (
            "g = Guard()\n    t = Table()\n    r = borrow_mut(lent(g, t))\n    r.n = 6\n    return t.sum() * 100 + g.n",
            611,
            611,
        ),
    ] {
        let source = format!("{HEAD}def test(c: bool) -> i64:\n    {body}\n");
        let mut program = Program::new(&source);
        let found = [0, 1].map(|c| program.int("test", &[c]));
        assert_eq!(found, [no, yes], "{body}");
    }
}

#[test]
fn mistakes_are_refused() {
    for source in [
        "def f(t: mut[Table]) -> None:\n    with t as r:\n        t.count = 1  # ERR `t` is already borrowed",
        "def f(t: mut[Table]) -> None:\n    with t as r:\n        r.n = i64(t.count)  # ERR `t` is already borrowed",
        "def f(t: mut[Table]) -> None:\n    with t as r:  # ERR `r` still borrows what is lent here\n        r.n = 1\n    r.n = 2",
        "def f(t: ref[Table]) -> None:\n    with t as r:  # ERR this `with` needs `mut[Table]`, but `t` is a read-only borrow\n        pass",
        "def f(g: mut[Guard], t: mut[Table]) -> None:\n    with g as n:\n        with t as n:  # ERR `n` is already a `i64`; use another name\n            pass",
        "def f() -> None:\n    with 3 as r:  # ERR a `with` needs `__enter__` and `__exit__`, which `i64` lacks\n        x = r.n",
        "def f(r: Row) -> None:\n    with r:  # ERR a `with` needs `__enter__` and `__exit__`, which `Row` lacks\n        pass",
        "def f(q: Quiet) -> None:\n    with q as r:  # ERR this `__enter__` returns nothing to name\n        pass",
        "def f(t: mut[Table]) -> None:\n    with t as (a, b):  # ERR a `with` gives its value one name\n        pass",
        "def f(l: mut[Locked]) -> None:\n    with l as r:\n        r.n = 1  # ERR `r` is a read-only borrow",
        // The exit could change it.
        "def f(l: mut[Locked]) -> ref[Row]:\n    with l as r:\n        return r  # ERR already borrowed",
        "def f(t: mut[Table]) -> mut[Row]:\n    with t as r:\n        return r  # ERR already borrowed",
        "def f(g: mut[Guard]) -> i64:  # ERR not every path returns a `i64`\n    with g as n:\n        pass",
        "class A:\n    x: i64\n    def __exit__(self) -> bool:  # ERR this has to be `def __exit__(self, *_: object) -> None`\n        return True",
        "class A:\n    x: i64\n    def __enter__(self, n: i64) -> None:  # ERR this has to take only `self`\n        pass",
        "class A:\n    x: i64\n    def __exit__(self, *args: object) -> None:  # ERR `*args` and `**kwargs` are not supported\n        pass",
        "def f(*_: object) -> None:  # ERR `*args` and `**kwargs` are not supported\n    pass",
    ] {
        let whole = format!("{HEAD}{source}");
        assert!(
            is_marked_right(HEAD, source),
            "{source}\n{:?}",
            errors(&whole)
        );
    }
}
