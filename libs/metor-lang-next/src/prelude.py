"""What every module can use without an import. A module's own names come first.

A name that begins with `_` is only for the compiler, which also makes the body
of each `@intrinsic`. What begins with `unsafe_` relies on the caller for what its
docstring says, and nothing checks that.
"""

from math import sqrt

type Vec3 = Array[f64, Literal[3]]
type Mat3 = Array[f64, Literal[3], Literal[3]]
type Mat6 = Array[f64, Literal[6], Literal[6]]


class Seq[T](Protocol):
    """What `len(xs)`, `xs[i]`, and `for x in xs` work on."""

    def __len__(self) -> u32: ...
    def __getitem__(self, i: u32, /) -> ref[T]: ...


class SeqMut[T](Seq[T], Protocol):
    """One whose elements can be changed, as in `xs[i] = x`."""

    def __getitem_mut__(self: mut[Self], i: u32, /) -> mut[T]: ...


class Sliced[T](Seq[T], Protocol):
    """One that `xs[a:b]` works on, as its elements are next to each other."""

    def __slice__(self, start: u32, end: u32, /) -> Slice[T]: ...


class SlicedMut[T](Sliced[T], SeqMut[T], Protocol):
    """One that `xs[a:b] = ys` works on."""

    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T], /) -> None: ...


class Index[K, T](Protocol):
    """What has a `T` for each key, as in `xs[key]`."""

    def __getitem__(self, key: ref[K], /) -> ref[T]: ...


class IndexMut[K, T](Index[K, T], Protocol):
    """One that can be changed, as in `xs[key] = x`."""

    def __getitem_mut__(self: mut[Self], key: ref[K], /) -> mut[T]: ...


class Slice[T](Sliced[T]):
    """A read-only view of `T`s that are next to each other."""

    @intrinsic
    def __len__(self) -> u32: ...
    @intrinsic
    def __getitem__(self, i: u32) -> ref[T]: ...
    @intrinsic
    def __slice__(self, start: u32, end: u32) -> Slice[T]: ...


class Array[T, N: u32](SlicedMut[T]):
    """`N` values of type `T`."""

    @intrinsic
    def __len__(self) -> u32: ...
    @intrinsic
    def __getitem__(self, i: u32) -> ref[T]: ...
    @intrinsic
    def __getitem_mut__(self: mut[Self], i: u32) -> mut[T]: ...
    @intrinsic
    def __slice__(self, start: u32, end: u32) -> Slice[T]: ...
    @intrinsic
    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T]) -> None: ...

    # Arithmetic is for each element, for arrays of numbers with one or two dimensions.
    # The other side is an array of the same size, or a number for all of them.

    @overload
    def __add__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: ref[Array[S, N]], /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] += other[i]
        return out

    @overload
    def __add__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] += other
        return out

    @overload
    def __add__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](
        self: ref[Array[S, N, C]], other: ref[Array[S, N, C]], /
    ) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] += other[i]
        return out

    @overload
    def __add__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] += other
        return out

    @overload
    def __radd__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        return self + other

    @overload
    def __radd__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        return self + other

    @overload
    def __sub__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: ref[Array[S, N]], /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] -= other[i]
        return out

    @overload
    def __sub__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] -= other
        return out

    @overload
    def __sub__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](
        self: ref[Array[S, N, C]], other: ref[Array[S, N, C]], /
    ) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] -= other[i]
        return out

    @overload
    def __sub__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] -= other
        return out

    @overload
    def __rsub__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] = other - self[i]
        return out

    @overload
    def __rsub__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] = other - self[i]
        return out

    @overload
    def __mul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: ref[Array[S, N]], /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] *= other[i]
        return out

    @overload
    def __mul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] *= other
        return out

    @overload
    def __mul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](
        self: ref[Array[S, N, C]], other: ref[Array[S, N, C]], /
    ) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] *= other[i]
        return out

    @overload
    def __mul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] *= other
        return out

    @overload
    def __rmul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        return self * other

    @overload
    def __rmul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        return self * other

    @overload
    def __truediv__[S: (f32, f64)](self: ref[Array[S, N]], other: ref[Array[S, N]], /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] /= other[i]
        return out

    @overload
    def __truediv__[S: (f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] /= other
        return out

    @overload
    def __truediv__[S: (f32, f64), C: u32](
        self: ref[Array[S, N, C]], other: ref[Array[S, N, C]], /
    ) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] /= other[i]
        return out

    @overload
    def __truediv__[S: (f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] /= other
        return out

    @overload
    def __rtruediv__[S: (f32, f64)](self: ref[Array[S, N]], other: S, /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] = other / self[i]
        return out

    @overload
    def __rtruediv__[S: (f32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] = other / self[i]
        return out

    @overload
    def __neg__[S: (i8, i16, i32, i64, f32, f64)](self: ref[Array[S, N]], /) -> Array[S, N]:
        out = copy(self)
        for i in range(N):
            out[i] = -self[i]
        return out

    @overload
    def __neg__[S: (i8, i16, i32, i64, f32, f64), C: u32](self: ref[Array[S, N, C]], /) -> Array[S, N, C]:
        out = copy(self)
        for i in range(N):
            out[i] = -self[i]
        return out

    @overload
    def __matmul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: ref[Array[S, N]], other: ref[Array[S, N]], /) -> S:
        """The dot product."""
        total: S = 0
        for i in range(N):
            total += self[i] * other[i]
        return total

    @overload
    def __matmul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), K: u32](
        self: ref[Array[S, N, K]], other: ref[Array[S, K]], /
    ) -> Array[S, N]:
        out: Array[S, N] = [0] * N
        for i in range(N):
            out[i] = self[i] @ other
        return out

    @overload
    def __matmul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), K: u32, C: u32](
        self: ref[Array[S, N, K]], other: ref[Array[S, K, C]], /
    ) -> Array[S, N, C]:
        out: Array[S, N, C] = [[0] * C] * N
        for i in range(N):
            row = borrow_mut(out[i])
            # Row by row needs the fewest checks of an index.
            for k in range(K):
                x = self[i, k]
                for j, y in enumerate(other[k]):
                    row[j] += x * y
        return out


@intrinsic
def _transmute[A, B](x: A, /) -> B:
    """The bytes of `x` as a `B`, which has as many. Neither can be a scalar.

    If the result borrows something, nothing knows what. So the function around this
    has to have a signature that says it."""
    ...


def min[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](a: T, b: T, /) -> T:
    """The lower of two numbers. It is NaN if either is."""
    # Only a NaN differs from itself.
    return a if a < b or a != a else b


def max[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](a: T, b: T, /) -> T:
    """The higher of two numbers. It is NaN if either is."""
    return a if a > b or a != a else b


def dot[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), N: u32](a: ref[Array[T, N]], b: ref[Array[T, N]], /) -> T:
    """`a @ b`"""
    return a @ b


def norm[T: (f32, f64), N: u32](v: ref[Array[T, N]], /) -> T:
    """The length of a vector."""
    return sqrt(v @ v)


def cross[T: (f32, f64)](
    a: ref[Array[T, Literal[3]]], b: ref[Array[T, Literal[3]]], /
) -> Array[T, Literal[3]]:
    """The cross product."""
    return [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]


def outer[T: (f32, f64), R: u32, C: u32](
    a: ref[Array[T, R]], b: ref[Array[T, C]], /
) -> Array[T, R, C]:
    """The matrix that has `a[i] * b[j]` at `[i, j]`."""
    m: Array[T, R, C] = [[0.0] * C] * R
    for i in range(R):
        m[i] = b * a[i]
    return m


def eye[T: (f32, f64), N: u32]() -> Array[T, N, N]:
    """The identity matrix."""
    m: Array[T, N, N] = [[0.0] * N] * N
    for i in range(N):
        m[i, i] = 1.0
    return m


def diag[T: (f32, f64), N: u32](v: ref[Array[T, N]], /) -> Array[T, N, N]:
    """The matrix that has `v` on its diagonal."""
    m: Array[T, N, N] = [[0.0] * N] * N
    for i in range(N):
        m[i, i] = v[i]
    return m


def skew[T: (f32, f64)](v: ref[Array[T, Literal[3]]], /) -> Array[T, Literal[3], Literal[3]]:
    """The matrix `m` for which `m @ w` is `cross(v, w)`."""
    return [
        [0.0, -v[2], v[1]],
        [v[2], 0.0, -v[0]],
        [-v[1], v[0], 0.0],
    ]


def transpose[T: Copy, R: u32, C: u32](m: ref[Array[T, R, C]], /) -> Array[T, C, R]:
    """The matrix that has the rows of `m` as its columns."""
    out: Array[T, C, R] = [[copy(m[0, 0])] * R] * C
    for i in range(R):
        for j in range(C):
            out[j, i] = copy(m[i, j])
    return out


def _abs[T: (f32, f64)](x: T, /) -> T:
    return -x if x < 0.0 else x


def _epsilon[T: (f32, f64)]() -> T:
    """The distance from 1 to the next number, which is what rounding a third leaves."""
    third: T = 4.0 / 3.0
    return _abs((third - 1.0) * 3.0 - 1.0)


def inverse[T: (f32, f64), N: u32](m: ref[Array[T, N, N]], /) -> Array[T, N, N] | None:
    """The matrix `i` for which `m @ i` is `eye()`.

    There is none if a row is a sum of others, or so close that rounding hides it."""
    # What is done to `rest` until it is `eye()` makes `out` the inverse.
    rest = copy(m)
    out: Array[T, N, N] = eye()
    pivots: Array[T, N] = [0.0] * N
    for k in range(N):
        best = k
        for i in range(k + 1, N):
            if _abs(rest[i, k]) > _abs(rest[best, k]):
                best = i
        if best != k:
            row = copy(rest[k])
            rest[k] = copy(rest[best])
            rest[best] = row
            row = copy(out[k])
            out[k] = copy(out[best])
            out[best] = row
        pivot = rest[k, k]
        pivots[k] = _abs(pivot)
        rest[k] = rest[k] / pivot
        out[k] = out[k] / pivot
        for i in range(N):
            if i != k:
                times = rest[i, k]
                rest[i] = rest[i] - rest[k] * times
                out[i] = out[i] - out[k] * times
    highest, least = pivots[0], 0.0
    for pivot in pivots:
        highest = max(highest, pivot)
    for pivot in pivots:
        least += highest * _epsilon()
    for pivot in pivots:
        # This does not hold for a NaN either.
        if not pivot > least:
            return None
    for row in out:
        for x in row:
            # Only a finite number less itself is 0.
            if x - x != 0.0:
                return None
    return out


def cholesky[T: (f32, f64), N: u32](m: ref[Array[T, N, N]], /) -> Array[T, N, N] | None:
    """The `l` for which `l @ transpose(l)` is `m`, with nothing above its diagonal.

    There is none unless `m` is positive definite. This reads nothing above the diagonal
    of `m`, which has to be symmetric."""
    out: Array[T, N, N] = [[0.0] * N] * N
    for i in range(N):
        for j in range(i + 1):
            rest = m[i, j]
            for k in range(j):
                rest -= out[i, k] * out[j, k]
            if i != j:
                out[i, j] = rest / out[j, j]
            # Only a finite number less itself is 0.
            elif rest > 0.0 and rest - rest == 0.0:
                out[i, i] = sqrt(rest)
            else:
                return None
    return out


@derive(Copy)
class Quat[T: (f32, f64)]:
    """A rotation, laid out as nox's `Quaternion` is.

    `q * r` turns by `r` and then by `q`, and `q * v` turns a vector."""

    x: T
    y: T
    z: T
    w: T

    def __init__(self, *, x: T, y: T, z: T, w: T) -> None:
        self.x = x
        self.y = y
        self.z = z
        self.w = w

    @staticmethod
    def identity() -> Quat[T]:
        """Turns nothing."""
        return Quat(x=0.0, y=0.0, z=0.0, w=1.0)

    @staticmethod
    def from_rot_mat(m: ref[Array[T, Literal[3], Literal[3]]], /) -> Quat[T]:
        """Takes a rotation matrix, for which `m @ v` is `q * v`."""
        x = sqrt(max(1.0 + m[0, 0] - m[1, 1] - m[2, 2], 0.0)) / 2.0
        y = sqrt(max(1.0 - m[0, 0] + m[1, 1] - m[2, 2], 0.0)) / 2.0
        z = sqrt(max(1.0 - m[0, 0] - m[1, 1] + m[2, 2], 0.0)) / 2.0
        w = sqrt(max(1.0 + m[0, 0] + m[1, 1] + m[2, 2], 0.0)) / 2.0
        return Quat(
            x=-x if m[2, 1] < m[1, 2] else x,
            y=-y if m[0, 2] < m[2, 0] else y,
            z=-z if m[1, 0] < m[0, 1] else z,
            w=w,
        )

    @overload
    def __mul__(self, other: ref[Quat[T]], /) -> Quat[T]:
        return Quat(
            x=self.w * other.x + self.x * other.w + self.y * other.z - self.z * other.y,
            y=self.w * other.y - self.x * other.z + self.y * other.w + self.z * other.x,
            z=self.w * other.z + self.x * other.y - self.y * other.x + self.z * other.w,
            w=self.w * other.w - self.x * other.x - self.y * other.y - self.z * other.z,
        )

    @overload
    def __mul__(self, v: ref[Array[T, Literal[3]]], /) -> Array[T, Literal[3]]:
        # `self * v * self.inverse()`, without what cancels out.
        axis = self._axis()
        turned = cross(axis, v) * (2.0 / self._norm_squared())
        return v + turned * self.w + cross(axis, turned)

    def conjugate(self) -> Quat[T]:
        """The inverse, if the length is 1."""
        return Quat(x=-self.x, y=-self.y, z=-self.z, w=self.w)

    def inverse(self) -> Quat[T]:
        """Turns back."""
        n = self._norm_squared()
        return Quat(x=-self.x / n, y=-self.y / n, z=-self.z / n, w=self.w / n)

    def normalize(self) -> Quat[T]:
        """Makes the length 1."""
        n = sqrt(self._norm_squared())
        return Quat(x=self.x / n, y=self.y / n, z=self.z / n, w=self.w / n)

    def to_rot_mat(self) -> Array[T, Literal[3], Literal[3]]:
        """The matrix `m` for which `m @ v` is `q * v`."""
        axis = self._axis()
        turn = skew(axis) * (2.0 / self._norm_squared())
        return eye() + turn * self.w + skew(axis) @ turn

    def _axis(self) -> Array[T, Literal[3]]:
        return [self.x, self.y, self.z]

    def _norm_squared(self) -> T:
        return self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w


def find[T: Eq](xs: Slice[T], x: ref[T], /) -> u32 | None:
    """Where the first element is that equals `x`."""
    for i, other in enumerate(xs):
        if other == x:
            return i
    return None


@intrinsic
def _move_items[T, N: u32](xs: mut[Array[T, N]], start: u32, to: u32, count: u32, /) -> None:
    """Copies as many elements from `start` on to `to` on. Nothing checks that they are there."""
    ...


def shift_left[T: Copy, N: u32](xs: mut[Array[T, N]], x: T, /) -> T:
    """Moves each element down by one, puts `x` last, and returns what was first."""
    first = copy(xs[0])
    _move_items(xs, 1, 0, N - 1)
    xs[N - 1] = x
    return first


def shift_right[T: Copy, N: u32](xs: mut[Array[T, N]], x: T, /) -> T:
    """Moves each element up by one, puts `x` first, and returns what was last."""
    last = copy(xs[N - 1])
    _move_items(xs, 0, 1, N - 1)
    xs[0] = x
    return last


def _same_slices[T: Eq](a: Slice[T], b: Slice[T], /) -> bool:
    """`a == b`"""
    if len(a) != len(b):
        return False
    for i, x in enumerate(a):
        if x != b[i]:
            return False
    return True


def _same_arrays[T: Eq, N: u32](a: ref[Array[T, N]], b: ref[Array[T, N]], /) -> bool:
    """`a == b`, for arrays that are long. The compiler compares short ones in place."""
    return _same_slices(a, b)


@derive(Copy)
class MaybeUninit[T]:
    """Room for a `T`, which may not be there yet."""

    _value: T

    @intrinsic
    def __init__(self) -> None:
        """Leaves it unset, which takes no time."""
        ...

    def write(self: mut[Self], x: T, /) -> None:
        """Sets it to `x`."""
        self._value = x

    def unsafe_get(self: mut[Self]) -> mut[T]:
        """Borrows the value. It has to be set."""
        return self._value

    @intrinsic
    def unsafe_take(self: mut[Self]) -> T:
        """Moves the value out. It has to be set, and is not after this."""
        ...


@intrinsic
def uninit_array[T, N: u32]() -> Array[MaybeUninit[T], N]:
    """Makes an array of which nothing is set, which takes no time."""
    ...


def unsafe_assume_init[T](xs: Slice[MaybeUninit[T]], /) -> Slice[T]:
    """Views the values in `xs`. All of them have to be set."""
    return _transmute(xs)


class FixedList[T, N: u32](SlicedMut[T]):
    """A list with room for `N` elements, which are in the list itself."""

    _items: Array[MaybeUninit[T], N]
    # As many of the first items are set.
    _len: u32

    def __init__(self) -> None:
        self._items = uninit_array()
        self._len = 0

    def append(self: mut[Self], x: T, /) -> bool:
        """Adds `x` at the end. If the list is full, this drops `x` and returns `False`."""
        if self._len == N:
            return False
        self._items[self._len].write(x)
        self._len += 1
        return True

    def pop(self: mut[Self]) -> T | None:
        """Removes the last element."""
        if self._len == 0:
            return None
        self._len -= 1
        return self._items[self._len].unsafe_take()

    def shift_left(self: mut[Self], x: T, /) -> T:
        """Moves each element down by one, puts `x` last, and returns what was first.

        An empty list has no room for `x`, so this returns that."""
        if self._len == 0:
            return x
        first = self._items[0].unsafe_take()
        _move_items(self._items, 1, 0, self._len - 1)
        self._items[self._len - 1].write(x)
        return first

    def shift_right(self: mut[Self], x: T, /) -> T:
        """Moves each element up by one, puts `x` first, and returns what was last.

        An empty list has no room for `x`, so this returns that."""
        if self._len == 0:
            return x
        last = self._items[self._len - 1].unsafe_take()
        _move_items(self._items, 0, 1, self._len - 1)
        self._items[0].write(x)
        return last

    def __len__(self) -> u32:
        return self._len

    def __getitem__(self, i: u32) -> ref[T]:
        return self[:][i]

    def __getitem_mut__(self: mut[Self], i: u32) -> mut[T]:
        # `N` is outside the array.
        return self._items[i if i < self._len else N].unsafe_get()

    def __slice__(self, start: u32, end: u32) -> Slice[T]:
        items: Slice[T] = _transmute(self._items[:self._len])
        return items[start:end]

    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T]) -> None:
        # What calls this checked that a `T` is `Copy`.
        # `N + 1` is outside the array.
        self._items[start:end if end <= self._len else N + 1] = _transmute(values)
