"""Functions on numbers, which a module imports, as in `from math import sqrt`.

Most of them work on any type that has a protocol, as `sin` does on one that has `Sin`.
There are no errors: a number that a function has no answer for gives NaN. A
project's own `math.py` comes before this one.
"""

from typing import Any, Protocol, Self

pi: float
tau: float
e: float
def radians[T: (f32, f64)](x: T, /) -> T:
    """What `x` degrees are in radians."""
def degrees[T: (f32, f64)](x: T, /) -> T:
    """What `x` radians are in degrees."""
def isnan[T: (f32, f64)](x: T, /) -> bool: ...
def isfinite[T: (f32, f64)](x: T, /) -> bool: ...
def isinf[T: (f32, f64)](x: T, /) -> bool: ...
class Sqrt(Protocol):
    def sqrt(self) -> Self: ...
def sqrt[T: Sqrt](x: ref[T], /) -> T:
    """The square root, which is NaN for less than 0."""
class Sin(Protocol):
    def sin(self) -> Self: ...
def sin[T: Sin](x: ref[T], /) -> T:
    """The sine of `x` radians."""
class Cos(Protocol):
    def cos(self) -> Self: ...
def cos[T: Cos](x: ref[T], /) -> T:
    """The cosine of `x` radians."""
class Tan(Protocol):
    def tan(self) -> Self: ...
def tan[T: Tan](x: ref[T], /) -> T:
    """The tangent of `x` radians."""
class Asin(Protocol):
    def asin(self) -> Self: ...
def asin[T: Asin](x: ref[T], /) -> T:
    """The angle whose sine is `x`, which is NaN beyond -1 and 1."""
class Acos(Protocol):
    def acos(self) -> Self: ...
def acos[T: Acos](x: ref[T], /) -> T:
    """The angle whose cosine is `x`, which is NaN beyond -1 and 1."""
class Atan(Protocol):
    def atan(self) -> Self: ...
def atan[T: Atan](x: ref[T], /) -> T:
    """The angle whose tangent is `x`."""
class Exp(Protocol):
    def exp(self) -> Self: ...
def exp[T: Exp](x: ref[T], /) -> T:
    """`e` to the power of `x`."""
class Log(Protocol):
    def log(self) -> Self: ...
def log[T: Log](x: ref[T], /) -> T:
    """The logarithm to the base `e`, which is NaN for less than 0."""
class Log2(Protocol):
    def log2(self) -> Self: ...
def log2[T: Log2](x: ref[T], /) -> T:
    """The logarithm to the base 2, which is NaN for less than 0."""
class Log10(Protocol):
    def log10(self) -> Self: ...
def log10[T: Log10](x: ref[T], /) -> T:
    """The logarithm to the base 10, which is NaN for less than 0."""
class Floor(Protocol):
    def floor(self) -> Self: ...
def floor[T: Floor](x: ref[T], /) -> T:
    """The highest whole number that is not above `x`."""
class Ceil(Protocol):
    def ceil(self) -> Self: ...
def ceil[T: Ceil](x: ref[T], /) -> T:
    """The lowest whole number that is not below `x`."""
class Trunc(Protocol):
    def trunc(self) -> Self: ...
def trunc[T: Trunc](x: ref[T], /) -> T:
    """`x` without what comes after the point."""
class Atan2(Protocol):
    def atan2(self, x: ref[Self], /) -> Self: ...
def atan2[T: Atan2](y: ref[T], x: ref[T], /) -> T:
    """The angle from the x-axis to the point `x`, `y`."""
class Pow(Protocol):
    def pow(self, y: ref[Self], /) -> Self: ...
def pow[T: Pow](x: ref[T], y: ref[T], /) -> T:
    """`x` to the power of `y`."""
class Hypot(Protocol):
    def hypot(self, y: ref[Self], /) -> Self: ...
def hypot[T: Hypot](x: ref[T], y: ref[T], /) -> T:
    """The distance from 0 to the point `x`, `y`."""
class Copysign(Protocol):
    def copysign(self, sign: ref[Self], /) -> Self: ...
def copysign[T: Copysign](x: ref[T], sign: ref[T], /) -> T:
    """`x` with the sign of `sign`."""
class _Functions(
    Sqrt, Sin, Cos, Tan, Asin, Acos, Atan, Exp, Log, Log2, Log10, Floor, Ceil,
    Trunc, Atan2, Pow, Hypot, Copysign,
    Protocol,
): ...


class Real(_Functions, Protocol):
    """What works as a real number does: each function above that has a protocol, and
    `+`, `-`, `*`, and `/`. A plain number on the other side is an `f64`."""

    def __add__(self, other: Any, /) -> Self: ...
    def __radd__(self, other: Any, /) -> Self: ...
    def __sub__(self, other: Any, /) -> Self: ...
    def __rsub__(self, other: Any, /) -> Self: ...
    def __mul__(self, other: Any, /) -> Self: ...
    def __rmul__(self, other: Any, /) -> Self: ...
    def __truediv__(self, other: Any, /) -> Self: ...
    def __rtruediv__(self, other: Any, /) -> Self: ...
    def __neg__(self) -> Self: ...
