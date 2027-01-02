"""Nodes that systems import from metor."""

class EdgeState:
    was: bool
    def __init__(self, was: bool = False) -> None: ...

def edge(x: bool, *, state: mut[EdgeState] = EdgeState()) -> bool:
    """Whether `x` just became true. One that is true at first counts."""

class EveryState:
    due: Timestamp | None
    def __init__(self, due: Timestamp | None = None) -> None: ...

def every(period: Duration, now: Timestamp, *, state: mut[EveryState] = EveryState()) -> bool:
    """Whether this is the first step, or a `period` has passed.

    It keeps to multiples of `period` after the first step, so late steps do not
    add up. It skips those that it missed.
    """

class HeldState:
    since: Timestamp | None
    def __init__(self, since: Timestamp | None = None) -> None: ...

def held_for(
    x: bool, time: Duration, now: Timestamp, *, state: mut[HeldState] = HeldState()
) -> bool:
    """Whether `x` has been true at every step for at least `time`."""

class DeltaState:
    last: f64 | None
    def __init__(self, last: f64 | None = None) -> None: ...

def delta(x: f64, *, state: mut[DeltaState] = DeltaState()) -> f64:
    """How much `x` changed since the last step, and 0 at first."""
