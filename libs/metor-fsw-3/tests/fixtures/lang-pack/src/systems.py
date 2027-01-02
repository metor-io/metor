from typing import Literal

from frames import Imu, Mixed, Phase, Point
from metor.fsw import Input, Output, State, system
from metor.nodes import delta


class Total(State):
    sum: f64 = 0.0


@system
def scale(now: Timestamp, *, imu: Imu, gain: f64 = 2.0) -> Imu:
    """Scales each sample.

    Waits for the first one.
    """
    return Imu(sample=imu.sample * gain)


@system
def total(state: mut[Total], now: Timestamp, *, imu: Imu | None) -> Imu | None:
    """Adds up its input, and publishes the odd sums."""
    if imu is not None:
        state.sum += imu.sample
    if i32(state.sum) % 2 == 0:
        return None
    return Imu(sample=state.sum)


@system
def configured(
    now: Timestamp,
    *,
    count: i32,
    phase: Phase = Phase.SAFE,
    rate: Vec3 = vec3(1.0, 2.0, 3.0),
    name: FrameStr[Literal[8]] = "imu",
) -> Imu:
    """Publishes its parameters added up."""
    extra = 100.0 if phase == Phase.DETUMBLE else 0.0
    match name:
        case "imu":
            pass
        case _:
            extra += 1000.0 * f64(len(name))
    return Imu(sample=f64(count) + rate[0] + rate[1] + rate[2] + extra)


@system
def relay(now: Timestamp, *, mixed: Mixed) -> Imu:
    """Reads the count of its input's newest valid sample."""
    return Imu(sample=f64(mixed.count))


@system
def echo(now: Timestamp, *, mixed: Mixed) -> Mixed:
    """Copies every kind of field."""
    return Mixed(
        phase=mixed.phase,
        count=mixed.count,
        rate=mixed.rate,
        css=copy(mixed.css),
        point=mixed.point,
        name=mixed.name,
    )


@system
def divide(now: Timestamp, *, imu: Imu) -> Imu:
    """Divides by zero once its input reaches 3."""
    return Imu(sample=f64(6 // (3 - i32(imu.sample))))


@system
def spin(now: Timestamp, *, imu: Imu) -> Imu:
    """Never returns once its input reaches 3."""
    n: i32 = 0
    while imu.sample >= 3.0:
        n += 1
    return Imu(sample=imu.sample)


def label(n: i32) -> str:
    return "one" if n == 1 else "more"


@system
def chatty(now: Timestamp, *, imu: Imu) -> Imu:
    """Logs as its input goes up, and then divides by zero."""
    n = i32(imu.sample)
    if n == 1:
        rate = vec3(0.5, -1.0, imu.sample / 0.0)
        tilt: Mat3 = eye()
        log.info("every kind", phase=Phase.SAFE, n=n, rate=rate, on=n > 0, by="test")
        log.debug("a matrix", tilt=tilt)
        name: FrameStr[Literal[8]] = "naïve"
        log.info("text", name=name, part=name[:4], label=label(n))
        log.info(f"{name} is {rate:.1f}", text=f"{Phase.SAFE}/{n:03d}")
    if n == 2:
        for i in range(1000):
            log.warn("again", i=i)
    if n == 4:
        log.error("giving up", n=n)
    return Imu(sample=f64(6 // (4 - n)))


@system
def split(
    now: Timestamp,
    same: mut[Output[Imu]],
    imu: mut[Output[Imu, Literal[2]]],
    mixed: mut[Output[Mixed]],
    *,
    source: Imu,
) -> None:
    """Publishes a different number of frames on each output."""
    same.write(source)
    for i in range(i64(source.sample)):
        imu.write(Imu(sample=source.sample * 10.0 + f64(i)))
    if source.sample == 2.0:
        mixed.write(
            Mixed(
                phase=Phase.SAFE,
                count=2,
                rate=vec3(0.0, 0.0, 0.0),
                css=[0.0, 0.0],
                point=Point(1.0, True),
                name="split",
            )
        )


class Steps(State):
    n: i32 = 0


@system
def digits(
    state: mut[Steps],
    *,
    imu: mut[Input[Imu]],
    mixed: mut[Input[Mixed]],
    every: i32 = 2,
    base: f64 = 10.0,
) -> Imu | None:
    """Joins all samples since it last did, as the digits of a number."""
    state.n += 1
    if state.n % every != 0:
        return None
    all = 0.0
    for one in imu.drain():
        all = all * base + one.sample
    for one_mixed in mixed.drain():
        all = all * base + f64(one_mixed.count)
    return Imu(sample=all)


class Gain(State):
    gain: f64
    runs: i32

    def __init__(self, gain: f64 = 2.0, *, runs: i32 = 0) -> None:
        self.gain = gain
        self.runs = runs


@system
def amplify(state: mut[Gain], *, imu: Imu, offset: f64 = 0.0) -> Imu:
    """Scales each sample by its state's gain, and counts its runs."""
    state.runs += 1
    return Imu(sample=imu.sample * state.gain + offset + 100.0 * f64(state.runs))


@system
def stamps(now: Timestamp, a: mut[Output[Imu, Literal[2]]], *, imu: Imu) -> None:
    """Stamps only one of its frames."""
    a.write(Imu(sample=imu.sample))
    a.write(Imu(timestamp=now - seconds(0.001), sample=-imu.sample))


class Mean[N: int](State):
    """The last samples, of which there are always `N`."""

    seen: Array[f64, N]
    next: usize

    def __init__(self, *, first: f64 = 0.0) -> None:
        self.seen = zeros()
        for i in range(len(self.seen)):
            self.seen[i] = first
        self.next = 0

    def add(self: mut[Self], sample: f64) -> f64:
        self.seen[self.next] = sample
        self.next = (self.next + 1) % len(self.seen)
        sum = 0.0
        for x in self.seen:
            sum += x
        return sum / f64(len(self.seen))


@system
def smooth(state: mut[Mean[Literal[2]]], *, imu: Imu) -> Imu:
    """Averages the last two samples."""
    return Imu(sample=state.add(imu.sample))


@system
def smoother(state: mut[Mean[Literal[4]]], *, imu: Imu) -> Imu:
    """Averages the last four samples."""
    return Imu(sample=state.add(imu.sample))


@system
def changes(state: mut[Total], *, imu: Imu, scale: f64 = 10.0) -> Imu:
    """Adds up how much its input changes, and how much that does."""
    change = delta(imu.sample)
    state.sum += change + delta(change) * scale
    return Imu(sample=state.sum)
