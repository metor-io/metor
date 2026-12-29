"""What an expression can use beside metor-lang's own names, in metor-lang.

A function that has to remember something is a class here. The panel gives each
call of one a field of its own, and calls `step` on it at every sample.
"""

from math import copysign, cos, exp, floor, sin, sqrt, tau

# Numbers


def sign(x: f64, /) -> f64:
    if x > 0.0:
        return 1.0
    if x < 0.0:
        return -1.0
    return x


def lerp(a: f64, b: f64, t: f64, /) -> f64:
    return a + (b - a) * t


def sinh(x: f64, /) -> f64:
    if abs(x) < 0.25:
        # The difference below would lose what makes this other than 0.
        y = x * x
        rest = 1.0 + y / 42.0 * (1.0 + y / 72.0 * (1.0 + y / 110.0))
        return x * (1.0 + y / 6.0 * (1.0 + y / 20.0 * rest))
    half = exp(abs(x) / 2.0)
    return copysign(half / 2.0 * half - exp(-abs(x)) / 2.0, x)


def cosh(x: f64, /) -> f64:
    half = exp(abs(x) / 2.0)
    return half / 2.0 * half + exp(-abs(x)) / 2.0


def tanh(x: f64, /) -> f64:
    if abs(x) > 20.0:
        return copysign(1.0, x)
    return sinh(x) / cosh(x)


# Arrays. The panel picks one by how many dimensions there are.


def sum_1[N: int](v: Array[f64, N], /) -> f64:
    total = 0.0
    for x in v:
        total += x
    return total


def sum_2[R: int, C: int](m: Array[f64, R, C], /) -> f64:
    total = 0.0
    for i in range(len(m)):
        total += sum_1(m[i])
    return total


def mean_1[N: int](v: Array[f64, N], /) -> f64:
    return sum_1(v) / f64(len(v))


def mean_2[R: int, C: int](m: Array[f64, R, C], /) -> f64:
    total = 0.0
    for i in range(len(m)):
        total += mean_1(m[i])
    return total / f64(len(m))


# Waves of the clock, which start a cycle at the epoch. The host passes a time as
# how long it is after that.


def cycle(now: Duration, freq: f64, /) -> f64:
    """How far into its cycle a wave is, from 0 to 1."""
    cycles = freq * now.seconds()
    return cycles - floor(cycles)


def sine(now: Duration, freq: f64, amp: f64, /) -> f64:
    return amp * sin(tau * cycle(now, freq))


def cosine(now: Duration, freq: f64, amp: f64, /) -> f64:
    return amp * cos(tau * cycle(now, freq))


def square(now: Duration, freq: f64, amp: f64, /) -> f64:
    return amp if cycle(now, freq) <= 0.5 else -amp


def sawtooth(now: Duration, freq: f64, amp: f64, /) -> f64:
    return amp * (2.0 * cycle(now, freq) - 1.0)


# What remembers


class Delta:
    _last: f64
    _started: bool

    def __init__(self) -> None:
        self._last = 0.0
        self._started = False

    def step(self: mut[Self], x: f64) -> f64:
        change = x - self._last if self._started else 0.0
        self._last = x
        self._started = True
        return change


class Interval:
    """The seconds between the newest two samples of an input. An input can stay
    as it is for many steps, which the time of its sample shows."""

    _newest: Duration
    _older: Duration
    _count: u8

    def __init__(self) -> None:
        self._newest = seconds(0.0)
        self._older = seconds(0.0)
        self._count = 0

    def step(self: mut[Self], at: Duration) -> f64:
        if self._count == 0 or at - self._newest != seconds(0.0):
            self._older = self._newest
            self._newest = at
            self._count = min(self._count + 1, 2)
        if self._count < 2:
            return 0.0
        return (self._newest - self._older).seconds()


class Random:
    """splitmix64."""

    _state: u64

    def __init__(self, seed: u64) -> None:
        self._state = seed

    def step(self: mut[Self]) -> f64:
        self._state += 0x9E3779B97F4A7C15
        z = self._state
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9
        z = (z ^ (z >> 27)) * 0x94D049BB133111EB
        z = z ^ (z >> 31)
        return f64(z >> 11) / 9007199254740992.0


class Mean[N: int]:
    """The mean of the newest `N` numbers, counting 0 for what is not there yet."""

    _kept: Array[f64, N]
    _at: usize

    def __init__(self) -> None:
        self._kept = zeros()
        self._at = 0

    def step(self: mut[Self], x: f64) -> f64:
        self._kept[self._at] = x
        self._at = (self._at + 1) % len(self._kept)
        # Oldest first. A sum that only took one away and added one would keep
        # every error it made, and never recover from a NaN.
        total = 0.0
        for i in range(self._at, len(self._kept)):
            total += self._kept[i]
        for i in range(self._at):
            total += self._kept[i]
        return total / f64(len(self._kept))


class Window_1[N: int]:
    """The newest `N` numbers, oldest first, and 0 before there are as many.

    They are kept in that order, because putting them in it for each result
    would take as much of the stack as they are big."""

    _kept: Array[f64, N]

    def __init__(self) -> None:
        self._kept = zeros()

    def step(self: mut[Self], x: f64) -> Array[f64, N]:
        self._kept[:-1] = self._kept[1:]
        self._kept[-1] = x
        return self._kept


class Window_2[N: int, C: int]:
    _kept: Array[f64, N, C]

    def __init__(self) -> None:
        self._kept = zeros()

    def step(self: mut[Self], x: Array[f64, C]) -> Array[f64, N, C]:
        self._kept[:-1] = self._kept[1:]
        self._kept[-1] = x
        return self._kept


class Spectrum_1[N: int, M: int]:
    """The magnitudes of the first `M` bins of the Fourier transform of `N`
    numbers. `N` is a power of 2, and `M` is `N / 2 + 1`."""

    _cos: Array[f64, M]
    _sin: Array[f64, M]
    _re: Array[f64, N]
    _im: Array[f64, N]

    def __init__(self) -> None:
        self._cos = zeros()
        self._sin = zeros()
        self._re = zeros()
        self._im = zeros()
        for k in range(len(self._cos)):
            angle = tau * f64(k) / f64(len(self._re))
            self._cos[k] = cos(angle)
            self._sin[k] = -sin(angle)

    def step(self: mut[Self], x: Array[f64, N]) -> Array[f64, M]:
        size = len(x)
        # Element `i` starts where the bits of `i` are backwards.
        j: usize = 0
        for i in range(size):
            self._re[j] = x[i]
            self._im[j] = 0.0
            bit = size >> 1
            while bit > 0 and j & bit != 0:
                j ^= bit
                bit = bit >> 1
            j |= bit
        half: usize = 1
        while half < size:
            stride = size // (2 * half)
            for k in range(half):
                c = self._cos[k * stride]
                s = self._sin[k * stride]
                a = k
                while a < size:
                    b = a + half
                    re = c * self._re[b] - s * self._im[b]
                    im = c * self._im[b] + s * self._re[b]
                    self._re[b] = self._re[a] - re
                    self._im[b] = self._im[a] - im
                    self._re[a] += re
                    self._im[a] += im
                    a = b + half
            half = 2 * half
        bins: Array[f64, M] = zeros()
        for k in range(len(bins)):
            bins[k] = sqrt(self._re[k] * self._re[k] + self._im[k] * self._im[k])
        return bins


class Spectrum_2[R: int, N: int, M: int]:
    """The spectrum of each row."""

    _row: Spectrum_1[N, M]

    def __init__(self) -> None:
        self._row = Spectrum_1[N, M]()

    def step(self: mut[Self], x: Array[f64, R, N]) -> Array[f64, R, M]:
        rows: Array[f64, R, M] = zeros()
        for i in range(len(x)):
            rows[i] = self._row.step(x[i])
        return rows
