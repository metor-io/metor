"""What every module can use without an import. A module's own names come first.

A name that begins with `_` is only for the compiler, which also makes the body
of each `@intrinsic`. What begins with `unsafe_` relies on the caller for what its
docstring says, and nothing checks that.
"""

from math import asin, atan2, cos, sin, sqrt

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


class Text(Protocol):
    """What can be used as a `str`, and what `text[a:b]` works on."""

    def as_str(self) -> str: ...
    def __len__(self) -> u32: ...
    def __slice__(self, start: u32, end: u32, /) -> str: ...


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
        return _apply[S, N, K, Literal[1]](self, other)

    @overload
    def __matmul__[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), K: u32, C: u32](
        self: ref[Array[S, N, K]], other: ref[Array[S, K, C]], /
    ) -> Array[S, N, C]:
        return _matmul(self, other)


@extern("nox_matmul")
def _matmul[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), R: u32, K: u32, C: u32](
    a: ref[Array[T, R, K]], b: ref[Array[T, K, C]], /
) -> Array[T, R, C]: ...


# A vector is a matrix with one column.
@extern("nox_matmul")
def _apply[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), R: u32, K: u32, One: u32](
    m: ref[Array[T, R, K]], v: ref[Array[T, K]], /
) -> Array[T, R]: ...


@intrinsic
def _transmute[A, B](x: A, /) -> B:
    """The bytes of `x` as a `B`, which has as many. Neither can be a scalar.

    If the result borrows something, nothing knows what. So the function around this
    has to have a signature that says it."""
    ...


# `Fn[[A, B], R]` is the one of these for that many values, and `FnMut` one that can
# change itself. A `Fn` can be used as a `FnMut` too.
class _Fn0[R](Protocol):
    def __call__(self) -> R: ...


class _Fn1[A, R](Protocol):
    def __call__(self, a: ref[A], /) -> R: ...


class _Fn2[A, B, R](Protocol):
    def __call__(self, a: ref[A], b: ref[B], /) -> R: ...


class _Fn3[A, B, C, R](Protocol):
    def __call__(self, a: ref[A], b: ref[B], c: ref[C], /) -> R: ...


class _Fn4[A, B, C, D, R](Protocol):
    def __call__(self, a: ref[A], b: ref[B], c: ref[C], d: ref[D], /) -> R: ...


class _FnMut0[R](Protocol):
    def __call__(self: mut[Self]) -> R: ...


class _FnMut1[A, R](Protocol):
    def __call__(self: mut[Self], a: ref[A], /) -> R: ...


class _FnMut2[A, B, R](Protocol):
    def __call__(self: mut[Self], a: ref[A], b: ref[B], /) -> R: ...


class _FnMut3[A, B, C, R](Protocol):
    def __call__(self: mut[Self], a: ref[A], b: ref[B], c: ref[C], /) -> R: ...


class _FnMut4[A, B, C, D, R](Protocol):
    def __call__(self: mut[Self], a: ref[A], b: ref[B], c: ref[C], d: ref[D], /) -> R: ...


class Contains[T](Protocol):
    """What `x in xs` works on."""

    def __contains__(self, x: T, /) -> bool: ...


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


@extern("nox_inverse")
def inverse[T: (f32, f64), N: u32](m: ref[Array[T, N, N]], /) -> Array[T, N, N] | None:
    """The matrix `i` for which `m @ i` is `eye()`.

    There is none if a row is a sum of others, or so close that rounding hides it."""
    ...


@extern("nox_cholesky")
def cholesky[T: (f32, f64), N: u32](m: ref[Array[T, N, N]], /) -> Array[T, N, N] | None:
    """The `l` for which `l @ transpose(l)` is `m`, with nothing above its diagonal.

    There is none unless `m` is positive definite. This reads nothing above the diagonal
    of `m`, which has to be symmetric."""
    ...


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
    def from_axis_angle(axis: ref[Array[T, Literal[3]]], angle: T, /) -> Quat[T]:
        """Turns by `angle` radians about `axis`, which can have any length but 0."""
        v = axis * (sin(angle / 2.0) / norm(axis))
        return Quat(x=v[0], y=v[1], z=v[2], w=cos(angle / 2.0))

    @staticmethod
    def from_euler(angles: ref[Array[T, Literal[3]]], /) -> Quat[T]:
        """Takes roll, pitch, and yaw in radians, about x, then y, then z."""
        roll, pitch, yaw = angles[0] / 2.0, angles[1] / 2.0, angles[2] / 2.0
        about_x: Quat[T] = Quat(x=sin(roll), y=0.0, z=0.0, w=cos(roll))
        about_y: Quat[T] = Quat(x=0.0, y=sin(pitch), z=0.0, w=cos(pitch))
        about_z: Quat[T] = Quat(x=0.0, y=0.0, z=sin(yaw), w=cos(yaw))
        return about_z * about_y * about_x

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

    def to_axis_angle(self) -> tuple[Array[T, Literal[3]], T]:
        """The axis, of length 1, and an angle from 0 to pi. No turn is about x."""
        v = self._axis()
        n = norm(v)
        if n == 0.0:
            return [1.0, 0.0, 0.0], 0.0
        if self.w < 0.0:
            return -v / n, 2.0 * atan2(n, -self.w)
        return v / n, 2.0 * atan2(n, self.w)

    def to_euler(self) -> Array[T, Literal[3]]:
        """Roll, pitch, and yaw, as `from_euler` takes them."""
        q = self.normalize()
        sin_pitch = 2.0 * (q.w * q.y - q.z * q.x)
        return [
            atan2(2.0 * (q.w * q.x + q.y * q.z), 1.0 - 2.0 * (q.x * q.x + q.y * q.y)),
            # Rounding can put it just beyond.
            asin(max(-1.0, min(1.0, sin_pitch))),
            atan2(2.0 * (q.w * q.z + q.x * q.y), 1.0 - 2.0 * (q.y * q.y + q.z * q.z)),
        ]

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

    def __eq__[S: Eq](self: ref[FixedList[S, N]], other: ref[FixedList[S, N]]) -> bool:
        return self[:] == other[:]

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


@derive(Copy)
@dataclass
class str(Text, Contains[str]):
    """A read-only view of text, as UTF-8. Lengths and positions count its bytes."""

    _bytes: Slice[u8]

    def as_str(self) -> str:
        """The same text."""
        return self

    def as_bytes(self) -> Slice[u8]:
        """Its bytes."""
        return self._bytes

    def startswith(self, prefix: str, /) -> bool:
        """Whether it begins with `prefix`."""
        n = len(prefix)
        return n <= len(self) and self._bytes[:n] == prefix._bytes

    def endswith(self, suffix: str, /) -> bool:
        """Whether it ends with `suffix`."""
        n, all = len(suffix), len(self)
        return n <= all and self._bytes[all - n:] == suffix._bytes

    def find(self, part: str, /) -> u32 | None:
        """Where `part` is first, if it is there."""
        n, all = len(part), len(self)
        if n <= all:
            for at in range(all - n + 1):
                if self._bytes[at:at + n] == part._bytes:
                    return at
        return None

    def strip(self) -> str:
        """The text without the ASCII spaces at both ends."""
        start, end = u32(0), len(self)
        while start < end and _is_space(self._bytes[start]):
            start += 1
        while start < end and _is_space(self._bytes[end - 1]):
            end -= 1
        return self[start:end]

    def _is_edge(self, at: u32, /) -> bool:
        """Whether a character starts or ends there."""
        n = len(self)
        # All bytes of a character but the first are `0b10xxxxxx`.
        return at == n or at < n and self._bytes[at] & 0xC0 != 0x80

    def __contains__(self, part: str) -> bool:
        return self.find(part) is not None

    def __len__(self) -> u32:
        return len(self._bytes)

    def __slice__(self, start: u32, end: u32) -> str:
        fits = self._is_edge(start) and self._is_edge(end)
        # What starts at `len + 1` is outside the text.
        return str(self._bytes[start if fits else len(self) + 1:end])


@derive(Copy)
@dataclass
class Location:
    """A place in the source. `at: Location = caller()` is where a call is."""

    file: str
    line: u32


def _is_space(byte: u8, /) -> bool:
    return byte == 32 or 9 <= byte <= 13


@extern("metor_parse")
def _parse[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](text: Slice[u8], /) -> T | None: ...


# `f64.parse(text)` calls this.
def _parse_text[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](text: str, /) -> T | None:
    return _parse(text._bytes)


@extern("metor_format")
def _format_number[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), N: u32](
    out: mut[Array[MaybeUninit[u8], N]], len: mut[u32], number: T, style: u64, /
) -> bool: ...


@extern("metor_format_text")
def _format_text[N: u32](out: mut[Array[MaybeUninit[u8], N]], len: mut[u32], text: Slice[u8], style: u64, /) -> bool: ...


@derive(Copy)
class FixedStr[N: u32](Text):
    """Text of up to `N` bytes, which are in here."""

    _items: Array[MaybeUninit[u8], N]
    # As many of the first items are set, and they are UTF-8.
    _len: u32

    def __init__(self, text: str) -> None:
        self._items = uninit_array()
        self._len = 0
        self.append(text)

    def append(self: mut[Self], text: str, /) -> bool:
        """Adds `text` at the end, or as many of its characters as there is room for.
        Returns whether that was all."""
        count = min(len(text), N - self._len)
        while not text._is_edge(count):
            count -= 1
        start = self._len
        self._items[start:start + count] = _transmute(text._bytes[:count])
        self._len += count
        return count == len(text)

    # An f-string calls these for all but plain text. They return whether all of it fit.

    @overload
    def _format(self: mut[Self], text: str, style: u64) -> bool:
        return _format_text(self._items, self._len, text._bytes, style)

    @overload
    def _format[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: mut[Self], number: S, style: u64) -> bool:
        return _format_number(self._items, self._len, number, style)

    @overload
    def _format[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](self: mut[Self], numbers: Slice[S], style: u64) -> bool:
        fits = self.append("[")
        for i in range(len(numbers)):
            fits = fits and (i == 0 or self.append(", ")) and self._format(numbers[i], style)
        return fits and self.append("]")

    @overload
    def _format[S: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64), C: u32](self: mut[Self], rows: Slice[Array[S, C]], style: u64) -> bool:
        fits = self.append("[")
        for i in range(len(rows)):
            fits = fits and (i == 0 or self.append(", ")) and self._format(rows[i], style)
        return fits and self.append("]")

    def clear(self: mut[Self]) -> None:
        """Removes the text."""
        self._len = 0

    def __eq__(self, other: ref[Self]) -> bool:
        return self.as_str() == other.as_str()

    def as_str(self) -> str:
        """Views the text."""
        return str(_transmute(self._items[:self._len]))

    def __len__(self) -> u32:
        return self._len

    def __slice__(self, start: u32, end: u32) -> str:
        return self.as_str()[start:end]
