"""Programs the compiler must reject. Each definition holds one error, on the
line marked `ERR`. Stock ty accepts all of them: these rules are ours alone."""

from dataclasses import dataclass
from typing import Literal, Self

from ubx import Deframer


@dataclass
class Filter:
    gain: f64
    value: f64

    def clear(self) -> None:
        self.value = 0.0  # ERR: `self` is a read-only borrow; declare it `self: mut[Self]`

    def halve(self: Self) -> None:  # ERR: `self` is a `mut[Self]`, an `own[Self]`, or has no type
        self.value = self.value / 2.0


def consume(f: own[Filter]) -> None: ...


def reset(f: mut[Filter]) -> None:
    f.value = 0.0


def use_after_move() -> f64:
    a = Filter(0.5, 0.0)
    b = a
    b.value = 1.0
    return a.value  # ERR: `a` was moved to `b`; use `b`, or write `copy(a)`


def use_after_own() -> f64:
    a = Filter(0.5, 0.0)
    consume(a)
    return a.value  # ERR: `consume` took ownership of `a`


def write_through_read_only(f: Filter) -> None:
    f.value = 0.0  # ERR: `f` is a read-only borrow; declare it `mut[Filter]`


def lend_read_only_as_mut(f: Filter) -> None:
    reset(f)  # ERR: `reset` needs `mut[Filter]`


def take_from_borrow(f: mut[Filter]) -> Filter:
    return f  # ERR: cannot move out of a borrow


@dataclass
class Message:
    payload: Slice[u8]


def keep_what_was_lent(m: mut[Message], more: Slice[u8]) -> None:
    m.payload = m.payload[1:]
    m.payload = more  # ERR: a caller could not know that `m` now borrows `more`


def change_while_lent(d: mut[Deframer], more: Slice[u8]) -> usize:
    view = d.payload()
    d.push(more)  # ERR: `view` still borrows `d`
    return len(view)


def grow_while_iterating(xs: mut[FixedList[u8, Literal[8]]]) -> None:
    for x in xs:
        xs.append(x)  # ERR: the loop borrows `xs`


@derive(Copy)  # ERR: `Holder.filter` is not Copy
@dataclass
class Holder:
    filter: Filter


def out_of_range() -> u8:
    return 300  # ERR: 300 does not fit `u8`


def stored_int(n: int) -> i32:  # ERR: `int` exists only at compile time
    return n
