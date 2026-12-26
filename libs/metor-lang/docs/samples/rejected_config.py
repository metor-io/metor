"""Config the compiler must reject once it can compile config. As in
`rejected.py`, stock ty accepts it."""

from contracts import Mode, Sensors
from metor.config import Target
from mode import mode


def branch_on_a_port(t: Mut[Target], sensors: Sensors) -> None:
    if sensors.mag_b[0] > 0.0:  # ERR: a port is a handle, not a sample
        t.add("mode", mode(mode=Mode.SAFE))
