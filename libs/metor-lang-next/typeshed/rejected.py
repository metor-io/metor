"""What ty has to refuse. It also reports a `ty: ignore` that nothing needs."""

import log
from math import atan2, sin, sqrt
from dataclasses import dataclass
from typing import Literal, Protocol, Self, overload


class Filter(Protocol):
    def step(self: mut[Self], x: f64) -> f64: ...


class Named(Protocol):
    def name(self) -> i32: ...


@dataclass
class Gain(Filter):
    by: f64

    def step(self: mut[Self], x: f64) -> f64:
        return x * self.by


@dataclass
class Missing(Filter):
    by: f64


@dataclass
class Wrong(Filter):
    by: f64

    def step(self: mut[Self], x: i32) -> f64:  # ty: ignore[incompatible-method-override]
        return self.by


@dataclass
class Pair[T](Seq[T]):
    a: T
    b: T

    def __len__(self) -> u32:
        return 2

    def __getitem__(self, i: u32) -> ref[T]:
        return self.a if i == 0 else self.b


def run[T: Filter](f: mut[T], x: f64) -> f64:
    f.total  # ty: ignore[missing-attribute]
    f.step(x, x)  # ty: ignore[too-many-positional-arguments]
    return f.step(x)


def both[T: Filter & Named](f: mut[T], x: f64) -> f64:
    f.total  # ty: ignore[missing-attribute]
    return f.step(x) + f64(f.name())


def total[S: Seq[i32]](xs: ref[S]) -> i32:
    all = i32(0)
    for x in xs:
        all += x
    return all


def protocols(n: i32, x: f64) -> None:
    run(Gain(x), x)
    run(n, x)  # ty: ignore[invalid-argument-type]
    both(Gain(x), x)  # ty: ignore[invalid-argument-type]
    total(Pair(n, n))
    total(Pair(x, x))  # ty: ignore[invalid-argument-type]
    Missing(x)  # ty: ignore[abstract-class-instantiation]
    Filter()  # ty: ignore[abstract-class-instantiation]


def numbers(a: i32, b: u8, x: f64, maybe: i32 | None) -> i32:
    a + b  # ty: ignore[unsupported-operator]
    a + x  # ty: ignore[unsupported-operator]
    maybe + a  # ty: ignore[unsupported-operator]
    c: u8 = a  # ty: ignore[invalid-assignment]
    return x  # ty: ignore[invalid-explicit-return]


def sequences(xs: Array[i32, Literal[3]], ys: Slice[Gain], n: i32) -> None:
    xs.n  # ty: ignore[missing-attribute]
    ys[0].nope  # ty: ignore[missing-attribute]
    ys[n]  # ty: ignore[invalid-argument-type]
    list: FixedList[i32, Literal[4]] = FixedList()
    list.append(1.5)  # ty: ignore[invalid-argument-type]
    for i, y in enumerate(ys):
        run(y, y.by)
        i + n  # ty: ignore[unsupported-operator]


class Turn:
    n: f64

    def __init__(self, n: f64) -> None:
        self.n = n

    @overload
    def __mul__(self, other: ref[Turn]) -> Turn:
        return Turn(self.n + other.n)

    @overload
    def __mul__(self, by: ref[Gain]) -> Gain:
        return by.nope  # ty: ignore[missing-attribute]


def operators(q: ref[Turn], by: ref[Gain]) -> None:
    turned: Turn = q * q
    gained: Gain = q * by
    wrong: Turn = q * by  # ty: ignore[invalid-assignment]
    q * 1.5  # ty: ignore[unsupported-operator]
    q + q  # ty: ignore[unsupported-operator]

def math(v: Vec3, w: Array[f64, Literal[2]], m: Mat3, q: Quat[f64]) -> None:
    v + w  # ty: ignore[unsupported-operator]
    v @ m  # ty: ignore[unsupported-operator]
    q + q  # ty: ignore[unsupported-operator]
    v * q  # ty: ignore[unsupported-operator]
    root: i32 = sqrt(v[0])  # ty: ignore[invalid-assignment]

def externs(x: f64) -> None:
    whole: i32 = sin(x)  # ty: ignore[invalid-assignment]
    atan2(1.0)  # ty: ignore[missing-argument]

def text(name: FixedStr[Literal[8]], text: str) -> None:
    name += text[1:]
    size: u32 = len(text)
    number: i32 = text  # ty: ignore[invalid-assignment]
    text.nope()  # ty: ignore[missing-attribute]

def logs(x: f64) -> None:
    log.info(f"{x=:.1f}")
    log.warn("a", nope=1)  # ty: ignore[unknown-argument]
    log.enabled(1)  # ty: ignore[invalid-argument-type]


class Shown:
    def __enter__(self) -> i64:
        return 1

    def __exit__(self, *_: object) -> None:
        pass


def enters(shown: Shown) -> None:
    with shown as n:
        x: str = n  # ty: ignore[invalid-assignment]
    with 3 as n:  # ty: ignore[invalid-context-manager]
        pass


def doubled(x: f64) -> f64:
    return x * 2.0


def applied[R](f: Fn[[f64], R], x: f64) -> R:
    return f(x)


def calls(x: i64) -> None:
    y: str = applied(doubled, 1.0)  # ty: ignore[invalid-assignment]
    applied(shown_as, 1.0)  # ty: ignore[invalid-argument-type]
    x(1)  # ty: ignore[not-callable]


def shown_as(text: str) -> str:
    return text


def reads(text: str) -> f64 | None:
    x: i32 = f64.parse(text)  # ty: ignore[invalid-assignment]
    if 1 in text:  # ty: ignore[unsupported-operator]
        return None
    return f64.parse(text)


def delta(x: Signal[f64]) -> Signal[f64]:
    last: f64 | None = keep(None)
    last + x  # ty: ignore[unsupported-operator]
    last = x
    return "a"  # ty: ignore[invalid-explicit-return]


def twice(x: Signal[f64]) -> Signal[f64]:
    y: str = delta(x)  # ty: ignore[invalid-assignment]
    return delta(x) + delta("a")  # ty: ignore[invalid-argument-type]


class Holds:
    a: Started[delta]

    def __init__(self) -> None:
        self.a = start(delta)


def starts() -> None:
    d = start(delta)
    y: str = d(1.0)  # ty: ignore[invalid-assignment]
    start(3)  # ty: ignore[invalid-argument-type]
