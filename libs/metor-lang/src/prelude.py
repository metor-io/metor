"""What every module sees without importing it, written in the dialect.

`docs/typeshed` repeats these heads for ty, and a test compares them. The rest
of what ty sees there is built into the compiler.
"""

from dataclasses import dataclass
from math import asin, atan2, copysign, cos, sin, sqrt
from typing import Literal

type Vec3 = Array[f64, Literal[3]]
type Mat3 = Array[f64, Literal[3], Literal[3]]
type Mat6 = Array[f64, Literal[6], Literal[6]]


def norm[T: (f32, f64), N: int](v: Array[T, N], /) -> T:
    return sqrt(dot(v, v))


def cross[T: (f32, f64)](a: Array[T, Literal[3]], b: Array[T, Literal[3]], /) -> Array[T, Literal[3]]:
    return [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]


def outer[T: (f32, f64), R: int, C: int](a: Array[T, R], b: Array[T, C], /) -> Array[T, R, C]:
    m: Array[T, R, C] = zeros()
    for i in range(len(a)):
        for j in range(len(b)):
            m[i, j] = a[i] * b[j]
    return m


def diag[T: (f32, f64), N: int](v: Array[T, N], /) -> Array[T, N, N]:
    m: Array[T, N, N] = zeros()
    for i in range(len(v)):
        m[i, i] = v[i]
    return m


def skew[T: (f32, f64)](v: Array[T, Literal[3]], /) -> Array[T, Literal[3], Literal[3]]:
    return [
        [0.0, -v[2], v[1]],
        [v[2], 0.0, -v[0]],
        [-v[1], v[0], 0.0],
    ]


@extern("nox.transpose")
def transpose[T: (f32, f64), R: int, C: int](m: Array[T, R, C], /) -> Array[T, C, R]: ...


@extern("nox.inverse")
def inverse[T: (f32, f64), N: int](m: Array[T, N, N], /) -> Array[T, N, N] | None: ...


@extern("nox.cholesky")
def cholesky[T: (f32, f64), N: int](m: Array[T, N, N], /) -> Array[T, N, N] | None: ...


@derive(Copy)
@dataclass
class Quat:
    """A rotation, laid out as nox's `Quaternion` is.

    `q * r` turns by `r` and then by `q`, and `q * v` turns a vector. The
    compiler calls `_compose` and `_rotate` for these.
    """

    x: f64
    y: f64
    z: f64
    w: f64

    @staticmethod
    def identity() -> Quat:
        return Quat(x=0.0, y=0.0, z=0.0, w=1.0)

    @staticmethod
    def from_axis_angle(axis: Vec3, angle: f64) -> Quat:
        """Turns by `angle` radians about `axis`, which can have any length but 0."""
        v = axis / norm(axis) * sin(angle / 2.0)
        return Quat(x=v[0], y=v[1], z=v[2], w=cos(angle / 2.0))

    @staticmethod
    def from_euler(angles: Vec3) -> Quat:
        """Takes roll, pitch, and yaw in radians, about x, then y, then z."""
        c = cos(angles / 2.0)
        s = sin(angles / 2.0)
        return Quat(
            x=s[0] * c[1] * c[2] - c[0] * s[1] * s[2],
            y=c[0] * s[1] * c[2] + s[0] * c[1] * s[2],
            z=c[0] * c[1] * s[2] - s[0] * s[1] * c[2],
            w=c[0] * c[1] * c[2] + s[0] * s[1] * s[2],
        )

    @staticmethod
    def from_rot_mat(m: Mat3) -> Quat:
        """Takes a rotation matrix, for which `m @ v` is `q * v`."""
        x = sqrt(max(1.0 + m[0, 0] - m[1, 1] - m[2, 2], 0.0)) / 2.0
        y = sqrt(max(1.0 - m[0, 0] + m[1, 1] - m[2, 2], 0.0)) / 2.0
        z = sqrt(max(1.0 - m[0, 0] - m[1, 1] + m[2, 2], 0.0)) / 2.0
        return Quat(
            x=copysign(x, m[2, 1] - m[1, 2]),
            y=copysign(y, m[0, 2] - m[2, 0]),
            z=copysign(z, m[1, 0] - m[0, 1]),
            w=sqrt(max(1.0 + m[0, 0] + m[1, 1] + m[2, 2], 0.0)) / 2.0,
        )

    def conjugate(self) -> Quat:
        return Quat(x=-self.x, y=-self.y, z=-self.z, w=self.w)

    def inverse(self) -> Quat:
        n = self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w
        return Quat(x=-self.x / n, y=-self.y / n, z=-self.z / n, w=self.w / n)

    def normalize(self) -> Quat:
        n = sqrt(self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w)
        return Quat(x=self.x / n, y=self.y / n, z=self.z / n, w=self.w / n)

    def to_axis_angle(self) -> tuple[Vec3, f64]:
        """The axis, of length 1, and an angle from 0 to pi. No turn is about x."""
        v = vec3(self.x, self.y, self.z)
        n = norm(v)
        if n == 0.0:
            return vec3(1.0, 0.0, 0.0), 0.0
        if self.w < 0.0:
            v = -v
        return v / n, 2.0 * atan2(n, abs(self.w))

    def to_euler(self) -> Vec3:
        """Roll, pitch, and yaw, as `from_euler` takes them."""
        q = self.normalize()
        sin_pitch = 2.0 * (q.w * q.y - q.z * q.x)
        return vec3(
            atan2(2.0 * (q.w * q.x + q.y * q.z), 1.0 - 2.0 * (q.x * q.x + q.y * q.y)),
            asin(clamp(sin_pitch, -1.0, 1.0)),
            atan2(2.0 * (q.w * q.z + q.x * q.y), 1.0 - 2.0 * (q.y * q.y + q.z * q.z)),
        )

    def to_rot_mat(self) -> Mat3:
        """The matrix `m` for which `m @ v` is `q * v`."""
        q = self.normalize()
        return [
            [
                1.0 - 2.0 * (q.y * q.y + q.z * q.z),
                2.0 * (q.x * q.y - q.w * q.z),
                2.0 * (q.x * q.z + q.w * q.y),
            ],
            [
                2.0 * (q.x * q.y + q.w * q.z),
                1.0 - 2.0 * (q.x * q.x + q.z * q.z),
                2.0 * (q.y * q.z - q.w * q.x),
            ],
            [
                2.0 * (q.x * q.z - q.w * q.y),
                2.0 * (q.y * q.z + q.w * q.x),
                1.0 - 2.0 * (q.x * q.x + q.y * q.y),
            ],
        ]


def _compose(a: Quat, b: Quat, /) -> Quat:
    return Quat(
        x=a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
        y=a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
        z=a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
        w=a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
    )


def _rotate(q: Quat, v: Vec3, /) -> Vec3:
    turned = q * Quat(x=v[0], y=v[1], z=v[2], w=0.0) * q.inverse()
    return vec3(turned.x, turned.y, turned.z)


@dataclass
class _Bytes:
    """The compiler calls these for `==` and for methods on bytes."""

    @staticmethod
    def same(a: Slice[u8], b: Slice[u8], /) -> bool:
        if len(a) != len(b):
            return False
        for i in range(len(a)):
            if a[i] != b[i]:
                return False
        return True

    @staticmethod
    def startswith(s: Slice[u8], prefix: Slice[u8], /) -> bool:
        if len(prefix) > len(s):
            return False
        return _Bytes.same(s[: len(prefix)], prefix)

    @staticmethod
    def endswith(s: Slice[u8], suffix: Slice[u8], /) -> bool:
        if len(suffix) > len(s):
            return False
        return _Bytes.same(s[len(s) - len(suffix) :], suffix)

    @staticmethod
    def find(s: Slice[u8], part: Slice[u8], /) -> usize | None:
        if len(part) > len(s):
            return None
        for i in range(len(s) - len(part) + 1):
            if _Bytes.same(s[i : i + len(part)], part):
                return i
        return None

    @staticmethod
    def has(chars: Slice[u8], c: u8, /) -> bool:
        for other in chars:
            if other == c:
                return True
        return False

    @staticmethod
    def strip(s: Slice[u8], chars: Slice[u8] = b" \t\n\r\x0b\x0c", /) -> Slice[u8]:
        start: usize = 0
        end = len(s)
        while start < end and _Bytes.has(chars, s[start]):
            start += 1
        while start < end and _Bytes.has(chars, s[end - 1]):
            end -= 1
        return s[start:end]
