"""What every module sees without importing it, written in the dialect.

`docs/typeshed` repeats these heads for ty, and a test compares them. The rest
of what ty sees there is built into the compiler.
"""

from typing import Literal

type Vec3 = Tensor[f64, Literal[3]]
type Quat = Tensor[f64, Literal[4]]
type Mat3 = Matrix[f64, Literal[3], Literal[3]]
type Mat6 = Matrix[f64, Literal[6], Literal[6]]


def norm[T: (f32, f64), N: int](v: Tensor[T, N], /) -> T:
    return sqrt(dot(v, v))


def cross[T: (f32, f64)](
    a: Tensor[T, Literal[3]], b: Tensor[T, Literal[3]], /
) -> Tensor[T, Literal[3]]:
    v: Tensor[T, Literal[3]] = zeros()
    v[0] = a[1] * b[2] - a[2] * b[1]
    v[1] = a[2] * b[0] - a[0] * b[2]
    v[2] = a[0] * b[1] - a[1] * b[0]
    return v


def outer[T: (f32, f64), R: int, C: int](a: Tensor[T, R], b: Tensor[T, C], /) -> Matrix[T, R, C]:
    m: Matrix[T, R, C] = zeros()
    for i in range(len(a)):
        for j in range(len(b)):
            m[i, j] = a[i] * b[j]
    return m


def diag[T: (f32, f64), N: int](v: Tensor[T, N], /) -> Matrix[T, N, N]:
    m: Matrix[T, N, N] = zeros()
    for i in range(len(v)):
        m[i, i] = v[i]
    return m


def skew[T: (f32, f64)](v: Tensor[T, Literal[3]], /) -> Matrix[T, Literal[3], Literal[3]]:
    m: Matrix[T, Literal[3], Literal[3]] = zeros()
    m[0, 1] = -v[2]
    m[0, 2] = v[1]
    m[1, 0] = v[2]
    m[1, 2] = -v[0]
    m[2, 0] = -v[1]
    m[2, 1] = v[0]
    return m


@extern("nox.transpose")
def transpose[T: (f32, f64), R: int, C: int](m: Matrix[T, R, C], /) -> Matrix[T, C, R]: ...


@extern("nox.inverse")
def inverse[T: (f32, f64), N: int](m: Matrix[T, N, N], /) -> Matrix[T, N, N] | None: ...


@extern("nox.cholesky")
def cholesky[T: (f32, f64), N: int](m: Matrix[T, N, N], /) -> Matrix[T, N, N] | None: ...
