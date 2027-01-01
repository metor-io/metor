"""Slows a satellite down."""

from typing import Literal

from frames import Imu, Mode, Torque


@dataclass
class History[T, N: u32]:
    """The last few of something."""

    items: Array[T, N]
    _next: u32 = 0

    def add(self: mut[Self], item: T) -> None:
        self.items[self._next] = item
        self._next = (self._next + 1) % N


class Detumble:
    """What the controller remembers."""

    gain: f64
    rates: History[Vec3, Literal[4]]

    def __init__(self, gain: f64, start: Vec3 = [0.0, 0.0, 0.0]) -> None:
        self.gain = gain
        self.rates = History([start] * 4)


@export
def detumble(
    state: mut[Detumble], imu: ref[Imu], mode: ref[Mode] | None, limit: f64 = 1.0
) -> Torque | None:
    """Damps the mean of the last rates."""
    if not imu.good or mode is None or mode == Mode.Idle:
        return None
    state.rates.add(imu.rate)
    total: Vec3 = [0.0, 0.0, 0.0]
    for rate in state.rates.items:
        total = total + rate
    torque = total * (-state.gain / 4.0)
    for i in range(3):
        torque[i] = min(max(torque[i], -limit), limit)
    return Torque(torque)
