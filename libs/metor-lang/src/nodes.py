"""Nodes that any host can offer, as `metor.nodes`."""

from dataclasses import dataclass


@dataclass
class EdgeState:
    was: bool = False


@node
def edge(x: bool, *, state: mut[EdgeState] = EdgeState()) -> bool:
    """Whether `x` just became true. One that is true at first counts."""
    rose = x and not state.was
    state.was = x
    return rose


@dataclass
class EveryState:
    due: Timestamp | None = None


@node
def every(period: Duration, now: Timestamp, *, state: mut[EveryState] = EveryState()) -> bool:
    """Whether this is the first step, or a `period` has passed.

    It keeps to multiples of `period` after the first step, so late steps do not
    add up. It skips those that it missed.
    """
    due = state.due
    # A clock that went back starts it again.
    if due is None or due - now > period:
        state.due = now + period
        return True
    if now < due:
        return False
    next = due + period
    state.due = next if next > now else now + period
    return True


@dataclass
class HeldState:
    since: Timestamp | None = None


@node
def held_for(
    x: bool, time: Duration, now: Timestamp, *, state: mut[HeldState] = HeldState()
) -> bool:
    """Whether `x` has been true at every step for at least `time`."""
    if not x:
        state.since = None
        return False
    since = state.since
    # A clock that went back starts it again.
    if since is None or now < since:
        state.since = now
        return time <= seconds(0.0)
    return now - since >= time


@dataclass
class DeltaState:
    last: f64 | None = None


@node
def delta(x: f64, *, state: mut[DeltaState] = DeltaState()) -> f64:
    """How much `x` changed since the last step, and 0 at first."""
    last = state.last
    state.last = x
    return 0.0 if last is None else x - last
