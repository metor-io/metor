from dataclasses import dataclass
from typing import Literal

@dataclass
class Row:
    n: i64
    all: FixedList[i64, Literal[4]]
    k: i64 = 5

@dataclass
class Table:
    rows: Array[Row, Literal[3]]
    count: u32 = 0

    def __enter__(self: mut[Self]) -> new[Row]:
        return self.rows[usize(self.count)]

    def __exit__(self: mut[Self], *_: object) -> None:
        self.count += 1

    def pick(self: mut[Self], i: usize) -> mut[Row]:
        return self.rows[i]

@dataclass
class Guard:
    table: Table
    depth: i64 = 0

    def __enter__(self: mut[Self]) -> i64:
        self.depth += 1
        return self.depth

    def __exit__(self: mut[Self], *_: object) -> None:
        self.depth -= 1

    def inner(self: mut[Self]) -> mut[Table]:
        return self.table

def row(n: i64) -> Row:
    return Row(n, [n])

@export
def f(a: i64, c: bool) -> i64:
    g = Guard(Table([row(1), row(2), row(3)]))
    for i in range(3):
        with g.inner() as r:
            r.n = a
            if c:
                r.all = [a]
            else:
                r.all = []
            if a == 7:
                return r.n
            if i == 1:
                break
            r.k = r.n + 1
    with g as depth:
        n = a + depth
    r = borrow(g.table.pick(2))
    r.all.append(n)
    r = borrow(g.table.pick(0))
    r.n += 1
    first = g.table.pick(0).n
    return first + g.depth
