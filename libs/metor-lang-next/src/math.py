"""Functions on numbers, which a module imports, as in `from math import sqrt`.

There are no errors: a number that a function has no answer for gives NaN. A
project's own `math.py` comes before this one.
"""

pi = 3.141592653589793
tau = 6.283185307179586
e = 2.718281828459045


@intrinsic
def sqrt[T: (f32, f64)](x: T, /) -> T:
    """The square root, which is NaN for less than 0."""
    ...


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


@extern("metor_sin")
def sin[T: (f32, f64)](x: T, /) -> T:
    """The sine of `x` radians."""
    ...


@extern("metor_cos")
def cos[T: (f32, f64)](x: T, /) -> T:
    """The cosine of `x` radians."""
    ...


@extern("metor_tan")
def tan[T: (f32, f64)](x: T, /) -> T:
    """The tangent of `x` radians."""
    ...


@extern("metor_asin")
def asin[T: (f32, f64)](x: T, /) -> T:
    """The angle whose sine is `x`, which is NaN beyond -1 and 1."""
    ...


@extern("metor_acos")
def acos[T: (f32, f64)](x: T, /) -> T:
    """The angle whose cosine is `x`, which is NaN beyond -1 and 1."""
    ...


@extern("metor_atan")
def atan[T: (f32, f64)](x: T, /) -> T:
    """The angle whose tangent is `x`."""
    ...


@extern("metor_exp")
def exp[T: (f32, f64)](x: T, /) -> T:
    """`e` to the power of `x`."""
    ...


@extern("metor_log")
def log[T: (f32, f64)](x: T, /) -> T:
    """The logarithm to the base `e`, which is NaN for less than 0."""
    ...


@extern("metor_log2")
def log2[T: (f32, f64)](x: T, /) -> T:
    """The logarithm to the base 2, which is NaN for less than 0."""
    ...


@extern("metor_log10")
def log10[T: (f32, f64)](x: T, /) -> T:
    """The logarithm to the base 10, which is NaN for less than 0."""
    ...


@extern("metor_floor")
def floor[T: (f32, f64)](x: T, /) -> T:
    """The highest whole number that is not above `x`."""
    ...


@extern("metor_ceil")
def ceil[T: (f32, f64)](x: T, /) -> T:
    """The lowest whole number that is not below `x`."""
    ...


@extern("metor_trunc")
def trunc[T: (f32, f64)](x: T, /) -> T:
    """`x` without what comes after the point."""
    ...


@extern("metor_atan2")
def atan2[T: (f32, f64)](y: T, x: T, /) -> T:
    """The angle from the x-axis to the point `x`, `y`."""
    ...


@extern("metor_pow")
def pow[T: (f32, f64)](x: T, y: T, /) -> T:
    """`x` to the power of `y`."""
    ...


@extern("metor_hypot")
def hypot[T: (f32, f64)](x: T, y: T, /) -> T:
    """The distance from 0 to the point `x`, `y`."""
    ...


@extern("metor_copysign")
def copysign[T: (f32, f64)](x: T, sign: T, /) -> T:
    """`x` with the sign of `sign`."""
    ...
