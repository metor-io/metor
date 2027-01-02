"""Every kind of value that crosses."""

from typing import Literal

from frames import Mode

type Name = FixedStr[Literal[8]]


@derive(Copy)
@dataclass
class Circle:
    radius: f64


@derive(Copy)
@dataclass
class Square:
    side: f32


@derive(Copy)
@dataclass
class Tagged[T, Up: bool, N: i8]:
    """`T` is in no field."""

    type: u8


@derive(Copy)
@dataclass
class Everything:
    shape: Circle | Square
    maybe: Circle | None
    pair: tuple[u8, i64]
    modes: Array[Mode, Literal[2]]
    tagged: Tagged[f64, Literal[True], Literal[-3]]
    grid: Array[f32, Literal[2], Literal[3]]


class Empty:
    pass


@export
def turn(x: Everything) -> Everything:
    shape: Circle | Square = Circle(2.0)
    match x.shape:
        case Circle(radius):
            shape = Square(f32(radius))
        case Square(side):
            shape = Circle(f64(side))
    maybe: Circle | None = None if x.maybe is not None else Circle(9.0)
    pair = (x.pair[0] + 1, -x.pair[1])
    grid = x.grid * 2.0
    return Everything(shape, maybe, pair, [x.modes[1], x.modes[0]], x.tagged, grid)


@export
def greet(name: str, crate: u8) -> Name:
    return f"{name} {crate}"


@export
def append(list: mut[FixedList[Circle, Literal[2]]], cx: Circle | None, out: ref[Circle] | None) -> bool:
    fits = True
    if cx is not None:
        fits = list.append(cx)
    if out is not None:
        fits = list.append(copy(out)) and fits
    return fits


@export
def total(xs: Slice[f64], circles: Slice[Circle], call: u32) -> tuple[f64, u32]:
    sum = 0.0
    for x in xs:
        sum += x
    for circle in circles:
        sum += circle.radius
    return (sum, len(xs) + len(circles) + call)


@export
def divide(a: i64, b: i64) -> i64:
    return a // b


@export
def other(mode: Mode, flag: mut[bool], empty: ref[Empty]) -> Mode:
    flag = not flag
    return Mode.Idle if mode == Mode.Detumble else Mode.Detumble


@export
def match_(loop: i32 = 7, name: Name = "abc") -> None:
    pass
