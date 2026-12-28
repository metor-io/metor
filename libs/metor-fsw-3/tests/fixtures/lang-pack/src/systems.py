from dataclasses import dataclass

from frames import Imu, Mixed, Phase, Point


class Total(State):
    sum: f64 = 0.0


@system
def scale(ctx: Ctx, *, imu: Imu, gain: f64 = 2.0) -> Imu:
    """Scales each sample.

    Waits for the first one.
    """
    return Imu(sample=imu.sample * gain)


@system
def total(ctx: Mut[Ctx[Total]], *, imu: Imu | None) -> Imu | None:
    """Adds up its input, and publishes the odd sums."""
    if imu is not None:
        ctx.state.sum += imu.sample
    if i32(ctx.state.sum) % 2 == 0:
        return None
    return Imu(sample=ctx.state.sum)


@system
def configured(
    ctx: Ctx,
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
def relay(ctx: Ctx, *, mixed: Mixed) -> Imu:
    """Reads the count of its input's newest valid sample."""
    return Imu(sample=f64(mixed.count))


@system
def echo(ctx: Ctx, *, mixed: Mixed) -> Mixed:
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
def divide(ctx: Ctx, *, imu: Imu) -> Imu:
    """Divides by zero once its input reaches 3."""
    return Imu(sample=f64(6 // (3 - i32(imu.sample))))


@system
def spin(ctx: Ctx, *, imu: Imu) -> Imu:
    """Never returns once its input reaches 3."""
    n: i32 = 0
    while imu.sample >= 3.0:
        n += 1
    return Imu(sample=imu.sample)


def label(n: i32) -> str:
    return "one" if n == 1 else "more"


@system
def chatty(ctx: Ctx, *, imu: Imu) -> Imu:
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


@dataclass
class Split:
    same: Imu
    imu: Imu | None
    mixed: Mixed | None


@system
def split(ctx: Ctx, *, imu: Imu) -> Split | None:
    """Publishes on some of its outputs, and on none at 3."""
    if imu.sample == 3.0:
        return None
    out = Split(same=Imu(sample=-imu.sample), imu=None, mixed=None)
    if imu.sample <= 2.0:
        out.imu = Imu(sample=imu.sample * 10.0)
    if imu.sample >= 2.0:
        out.mixed = Mixed(
            phase=Phase.SAFE,
            count=i32(imu.sample),
            rate=vec3(0.0, 0.0, 0.0),
            css=[0.0, 0.0],
            point=Point(1.0, True),
            name="split",
        )
    return out
