"""Functions on numbers, which a module imports, as in `from math import sqrt`.

Most of them work on any type that has a protocol, as `sin` does on one that has `Sin`.
There are no errors: a number that a function has no answer for gives NaN. A
project's own `math.py` comes before this one.
"""

pi = 3.141592653589793
tau = 6.283185307179586
e = 2.718281828459045


def radians[T: (f32, f64)](x: T, /) -> T:
    """What `x` degrees are in radians."""
    return x * 0.017453292519943295


def degrees[T: (f32, f64)](x: T, /) -> T:
    """What `x` radians are in degrees."""
    return x * 57.29577951308232


def isnan[T: (f32, f64)](x: T, /) -> bool:
    # Only a NaN differs from itself.
    return x != x


def isfinite[T: (f32, f64)](x: T, /) -> bool:
    # Any other number less itself is NaN.
    return x - x == 0.0


def isinf[T: (f32, f64)](x: T, /) -> bool:
    return not isfinite(x) and not isnan(x)


class Sqrt(Protocol):
    def sqrt(self) -> Self: ...


def sqrt[T: Sqrt](x: ref[T], /) -> T:
    """The square root, which is NaN for less than 0."""
    return x.sqrt()


class Sin(Protocol):
    def sin(self) -> Self: ...


def sin[T: Sin](x: ref[T], /) -> T:
    """The sine of `x` radians."""
    return x.sin()


class Cos(Protocol):
    def cos(self) -> Self: ...


def cos[T: Cos](x: ref[T], /) -> T:
    """The cosine of `x` radians."""
    return x.cos()


class Tan(Protocol):
    def tan(self) -> Self: ...


def tan[T: Tan](x: ref[T], /) -> T:
    """The tangent of `x` radians."""
    return x.tan()


class Asin(Protocol):
    def asin(self) -> Self: ...


def asin[T: Asin](x: ref[T], /) -> T:
    """The angle whose sine is `x`, which is NaN beyond -1 and 1."""
    return x.asin()


class Acos(Protocol):
    def acos(self) -> Self: ...


def acos[T: Acos](x: ref[T], /) -> T:
    """The angle whose cosine is `x`, which is NaN beyond -1 and 1."""
    return x.acos()


class Atan(Protocol):
    def atan(self) -> Self: ...


def atan[T: Atan](x: ref[T], /) -> T:
    """The angle whose tangent is `x`."""
    return x.atan()


class Exp(Protocol):
    def exp(self) -> Self: ...


def exp[T: Exp](x: ref[T], /) -> T:
    """`e` to the power of `x`."""
    return x.exp()


class Log(Protocol):
    def log(self) -> Self: ...


def log[T: Log](x: ref[T], /) -> T:
    """The logarithm to the base `e`, which is NaN for less than 0."""
    return x.log()


class Log2(Protocol):
    def log2(self) -> Self: ...


def log2[T: Log2](x: ref[T], /) -> T:
    """The logarithm to the base 2, which is NaN for less than 0."""
    return x.log2()


class Log10(Protocol):
    def log10(self) -> Self: ...


def log10[T: Log10](x: ref[T], /) -> T:
    """The logarithm to the base 10, which is NaN for less than 0."""
    return x.log10()


class Floor(Protocol):
    def floor(self) -> Self: ...


def floor[T: Floor](x: ref[T], /) -> T:
    """The highest whole number that is not above `x`."""
    return x.floor()


class Ceil(Protocol):
    def ceil(self) -> Self: ...


def ceil[T: Ceil](x: ref[T], /) -> T:
    """The lowest whole number that is not below `x`."""
    return x.ceil()


class Trunc(Protocol):
    def trunc(self) -> Self: ...


def trunc[T: Trunc](x: ref[T], /) -> T:
    """`x` without what comes after the point."""
    return x.trunc()


class Atan2(Protocol):
    def atan2(self, x: ref[Self], /) -> Self: ...


def atan2[T: Atan2](y: ref[T], x: ref[T], /) -> T:
    """The angle from the x-axis to the point `x`, `y`."""
    return y.atan2(x)


class Pow(Protocol):
    def pow(self, y: ref[Self], /) -> Self: ...


def pow[T: Pow](x: ref[T], y: ref[T], /) -> T:
    """`x` to the power of `y`."""
    return x.pow(y)


class Hypot(Protocol):
    def hypot(self, y: ref[Self], /) -> Self: ...


def hypot[T: Hypot](x: ref[T], y: ref[T], /) -> T:
    """The distance from 0 to the point `x`, `y`."""
    return x.hypot(y)


class Copysign(Protocol):
    def copysign(self, sign: ref[Self], /) -> Self: ...


def copysign[T: Copysign](x: ref[T], sign: ref[T], /) -> T:
    """`x` with the sign of `sign`."""
    return x.copysign(sign)


class _Functions(
    Sqrt, Sin, Cos, Tan, Asin, Acos, Atan, Exp, Log, Log2, Log10, Floor, Ceil,
    Trunc, Atan2, Pow, Hypot, Copysign,
    Protocol,
): ...


class Real(_Functions, Protocol):
    """What works as a real number does: each function above that has a protocol, and
    `+`, `-`, `*`, and `/`. A plain number on the other side is an `f64`."""

    @overload
    def __add__(self, other: ref[Self], /) -> Self: ...
    @overload
    def __add__(self, other: f64, /) -> Self: ...
    def __radd__(self, other: f64, /) -> Self: ...
    @overload
    def __sub__(self, other: ref[Self], /) -> Self: ...
    @overload
    def __sub__(self, other: f64, /) -> Self: ...
    def __rsub__(self, other: f64, /) -> Self: ...
    @overload
    def __mul__(self, other: ref[Self], /) -> Self: ...
    @overload
    def __mul__(self, other: f64, /) -> Self: ...
    def __rmul__(self, other: f64, /) -> Self: ...
    @overload
    def __truediv__(self, other: ref[Self], /) -> Self: ...
    @overload
    def __truediv__(self, other: f64, /) -> Self: ...
    def __rtruediv__(self, other: f64, /) -> Self: ...
    def __neg__(self) -> Self: ...


@impl
class _Float[T: (f32, f64)](Impl[_Functions, T]):
    @intrinsic
    def sqrt(self) -> T: ...
    @extern("metor_sin")
    def sin(self) -> T: ...
    @extern("metor_cos")
    def cos(self) -> T: ...
    @extern("metor_tan")
    def tan(self) -> T: ...
    @extern("metor_asin")
    def asin(self) -> T: ...
    @extern("metor_acos")
    def acos(self) -> T: ...
    @extern("metor_atan")
    def atan(self) -> T: ...
    @extern("metor_exp")
    def exp(self) -> T: ...
    @extern("metor_log")
    def log(self) -> T: ...
    @extern("metor_log2")
    def log2(self) -> T: ...
    @extern("metor_log10")
    def log10(self) -> T: ...
    @extern("metor_floor")
    def floor(self) -> T: ...
    @extern("metor_ceil")
    def ceil(self) -> T: ...
    @extern("metor_trunc")
    def trunc(self) -> T: ...
    @extern("metor_atan2")
    def atan2(self, x: T, /) -> T: ...
    @extern("metor_pow")
    def pow(self, y: T, /) -> T: ...
    @extern("metor_hypot")
    def hypot(self, y: T, /) -> T: ...
    @extern("metor_copysign")
    def copysign(self, sign: T, /) -> T: ...


@impl
class _Real64(Impl[Real, f64]):
    def __add__(self, other: f64, /) -> f64:
        return self + other

    def __radd__(self, other: f64, /) -> f64:
        return other + self

    def __sub__(self, other: f64, /) -> f64:
        return self - other

    def __rsub__(self, other: f64, /) -> f64:
        return other - self

    def __mul__(self, other: f64, /) -> f64:
        return self * other

    def __rmul__(self, other: f64, /) -> f64:
        return other * self

    def __truediv__(self, other: f64, /) -> f64:
        return self / other

    def __rtruediv__(self, other: f64, /) -> f64:
        return other / self

    def __neg__(self) -> f64:
        return -self


@impl
class _Real32(Impl[Real, f32]):
    @overload
    def __add__(self, other: f32, /) -> f32:
        return self + other

    @overload
    def __add__(self, other: f64, /) -> f32:
        return self + f32(other)

    def __radd__(self, other: f64, /) -> f32:
        return f32(other) + self

    @overload
    def __sub__(self, other: f32, /) -> f32:
        return self - other

    @overload
    def __sub__(self, other: f64, /) -> f32:
        return self - f32(other)

    def __rsub__(self, other: f64, /) -> f32:
        return f32(other) - self

    @overload
    def __mul__(self, other: f32, /) -> f32:
        return self * other

    @overload
    def __mul__(self, other: f64, /) -> f32:
        return self * f32(other)

    def __rmul__(self, other: f64, /) -> f32:
        return f32(other) * self

    @overload
    def __truediv__(self, other: f32, /) -> f32:
        return self / other

    @overload
    def __truediv__(self, other: f64, /) -> f32:
        return self / f32(other)

    def __rtruediv__(self, other: f64, /) -> f32:
        return f32(other) / self

    def __neg__(self) -> f32:
        return -self
