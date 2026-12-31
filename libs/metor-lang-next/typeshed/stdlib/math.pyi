"""Functions on numbers, which a module imports, as in `from math import sqrt`.

There are no errors: a number that a function has no answer for gives NaN. A
project's own `math.py` comes before this one.
"""

pi: float
tau: float
e: float
def sqrt[T: (f32, f64)](x: T, /) -> T:
    """The square root, which is NaN for less than 0."""
def radians[T: (f32, f64)](x: T, /) -> T:
    """What `x` degrees are in radians."""
def degrees[T: (f32, f64)](x: T, /) -> T:
    """What `x` radians are in degrees."""
def isnan[T: (f32, f64)](x: T, /) -> bool: ...
def isfinite[T: (f32, f64)](x: T, /) -> bool: ...
def isinf[T: (f32, f64)](x: T, /) -> bool: ...
def sin[T: (f32, f64)](x: T, /) -> T:
    """The sine of `x` radians."""
def cos[T: (f32, f64)](x: T, /) -> T:
    """The cosine of `x` radians."""
def tan[T: (f32, f64)](x: T, /) -> T:
    """The tangent of `x` radians."""
def asin[T: (f32, f64)](x: T, /) -> T:
    """The angle whose sine is `x`, which is NaN beyond -1 and 1."""
def acos[T: (f32, f64)](x: T, /) -> T:
    """The angle whose cosine is `x`, which is NaN beyond -1 and 1."""
def atan[T: (f32, f64)](x: T, /) -> T:
    """The angle whose tangent is `x`."""
def exp[T: (f32, f64)](x: T, /) -> T:
    """`e` to the power of `x`."""
def log[T: (f32, f64)](x: T, /) -> T:
    """The logarithm to the base `e`, which is NaN for less than 0."""
def log2[T: (f32, f64)](x: T, /) -> T:
    """The logarithm to the base 2, which is NaN for less than 0."""
def log10[T: (f32, f64)](x: T, /) -> T:
    """The logarithm to the base 10, which is NaN for less than 0."""
def floor[T: (f32, f64)](x: T, /) -> T:
    """The highest whole number that is not above `x`."""
def ceil[T: (f32, f64)](x: T, /) -> T:
    """The lowest whole number that is not below `x`."""
def trunc[T: (f32, f64)](x: T, /) -> T:
    """`x` without what comes after the point."""
def atan2[T: (f32, f64)](y: T, x: T, /) -> T:
    """The angle from the x-axis to the point `x`, `y`."""
def pow[T: (f32, f64)](x: T, y: T, /) -> T:
    """`x` to the power of `y`."""
def hypot[T: (f32, f64)](x: T, y: T, /) -> T:
    """The distance from 0 to the point `x`, `y`."""
def copysign[T: (f32, f64)](x: T, sign: T, /) -> T:
    """`x` with the sign of `sign`."""
