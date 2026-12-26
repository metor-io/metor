"""Ports `examples/adcs-fsw3/systems/adcs/src/mode.rs` in full."""

from contracts import Mode, ModeCmd


@system
def mode(ctx: Ctx, *, mode: Mode = Mode.IDLE) -> ModeCmd:
    """Writes the configured command stamped `ctx.now`."""
    return ModeCmd(mode=mode)
