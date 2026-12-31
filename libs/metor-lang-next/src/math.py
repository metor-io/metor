"""Functions on numbers, which a module imports, as in `from math import sqrt`.

A project's own `math.py` comes before this one.
"""


@intrinsic
def sqrt[T: (f32, f64)](x: T, /) -> T:
    """The square root, which is NaN for less than 0."""
    ...
