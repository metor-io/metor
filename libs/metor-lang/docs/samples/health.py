"""Watches the gyro, with the nodes of `metor.nodes`."""

from contracts import Sensors
from metor.fsw import Frame, State, system
from metor.nodes import delta, edge, every, held_for


class Health(Frame):
    spinning: bool
    faults: u32
    jump: f64
    """How much the rate about x changed since the last step."""


class HealthState(State):
    faults: u32 = 0


@system
def health(
    state: mut[HealthState],
    now: Timestamp,
    *,
    sensors: Sensors,
    limit: f64 = 0.5,
    patience: Duration = seconds(1.0),
) -> Health | None:
    """Counts how often the craft spins too fast for too long.

    Reports once a second, and at once when that starts.
    """
    jump = delta(sensors.gyro_b[0])
    spinning = held_for(abs(sensors.gyro_b[0]) > limit, patience, now)
    began = edge(spinning)
    if began:
        state.faults += 1
    # Before the `or`, so that it always runs.
    due = every(seconds(1.0), now)
    if began or due:
        return Health(spinning=spinning, faults=state.faults, jump=jump)
    return None
