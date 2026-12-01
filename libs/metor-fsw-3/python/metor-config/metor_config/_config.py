"""Config file constants and clock encoding."""

from __future__ import annotations

import math
from typing import Any

OUT_ENV = "METOR_CONFIG_OUT"

NANOS_PER_SEC = 1_000_000_000
MIN_WALL_RATE = 0.001


class ConfigError(Exception):
    """Raised when a target cannot be turned into a valid config."""


def duration(seconds: float, label: str) -> dict[str, int]:
    """Encodes a positive finite duration in seconds as serde `Duration`."""
    if isinstance(seconds, bool) or not isinstance(seconds, (int, float)):
        raise ConfigError(f"{label} must be a number, got {seconds!r}")
    if not math.isfinite(seconds) or seconds <= 0.0:
        raise ConfigError(f"{label} must be positive and finite, got {seconds!r}")
    nanos = round(seconds * NANOS_PER_SEC)
    if nanos <= 0:
        raise ConfigError(f"{label} must be at least 1 ns, got {seconds!r}")
    return {"secs": nanos // NANOS_PER_SEC, "nanos": nanos % NANOS_PER_SEC}


def wall_clock(rate: float) -> dict[str, Any]:
    if isinstance(rate, bool) or not isinstance(rate, (int, float)):
        raise ConfigError(f"cycle_rate must be a number, got {rate!r}")
    if not math.isfinite(rate) or rate < MIN_WALL_RATE:
        raise ConfigError(f"cycle_rate must be finite and >= {MIN_WALL_RATE}, got {rate!r}")
    return {"Wall": {"rate": float(rate)}}


def simulated_clock(dt: float, epoch: int | None = None) -> dict[str, Any]:
    """Encodes a simulated clock that advances ``dt`` seconds per cycle,
    starting at ``epoch`` microseconds since the Unix epoch when set.

    The step is encoded the way serde reads a Rust `Duration`.
    """
    clock: dict[str, Any] = {"dt": duration(dt, "sim_dt")}
    if epoch is not None:
        clock["epoch"] = epoch
    return {"Simulated": clock}

