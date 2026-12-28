"""Ports `examples/adcs-fsw3/systems/adcs/src/mode.rs` in full."""

from contracts import Mode, ModeCmd
from metor.fsw import system


@system
def mode(*, mode: Mode = Mode.IDLE) -> ModeCmd:
    """Writes the configured command."""
    return ModeCmd(mode=mode)
