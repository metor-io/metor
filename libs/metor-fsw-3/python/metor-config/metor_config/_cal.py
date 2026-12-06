"""Calibrations a `Mux` mapping applies, from a scalar ``f64`` to a scalar ``f64``."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from typing import Any, Literal

from ._config import ConfigError
from ._fields import Field


@dataclass(frozen=True)
class Cal:
    """A calibration, as the `CalParam` the host reads.

    ``_param`` is the param's JSON, with the excitation of a ratiometric
    calibration kept as a `Field` until `to_json`.
    """

    _param: Any
    __hash__ = None  # type: ignore[assignment]

    @staticmethod
    def poly(coeffs: Sequence[float]) -> Cal:
        """Ascending coefficients: ``c0 + c1·x + ..``."""
        return Cal({"poly": [float(v) for v in coeffs]})

    @staticmethod
    def linear(*, gain: float, offset: float) -> Cal:
        """``offset + gain·x``."""
        return Cal.poly([offset, gain])

    @staticmethod
    def two_point(*, raw: tuple[float, float], eng: tuple[float, float]) -> Cal:
        """The line through ``(raw[0], eng[0])`` and ``(raw[1], eng[1])``."""
        v0, v1 = float(raw[0]), float(raw[1])
        e0, e1 = float(eng[0]), float(eng[1])
        if v0 == v1:
            raise ConfigError(f"`Cal.two_point` takes two distinct raw values, got {v0} twice")
        gain = (e1 - e0) / (v1 - v0)
        return Cal.linear(gain=gain, offset=e0 - gain * v0)

    @staticmethod
    def table(points: Sequence[tuple[float, float]]) -> Cal:
        """``(x, y)`` points, interpolated linearly and clamped at the ends."""
        pairs = sorted((float(x), float(y)) for x, y in points)
        return Cal({"table": [list(p) for p in pairs]})

    @staticmethod
    def thermocouple(kind: Literal["K", "J", "T", "E"]) -> Cal:
        """The NIST ITS-90 inverse: cold-junction-compensated volts to °C."""
        return Cal({"thermocouple": {"kind": kind.lower()}})

    @staticmethod
    def ratiometric(
        *,
        excitation: Field[Literal["f64"]],
        span: tuple[float, float],
        eng: tuple[float, float],
    ) -> Cal:
        """``x / excitation`` mapped from ``span`` to ``eng``.

        ``excitation`` is a scalar ``f64`` field of the source's port.
        """
        if not isinstance(excitation, Field):
            raise ConfigError(f"`Cal.ratiometric` takes an f64 excitation, got {excitation!r}")
        param = {
            "excitation": excitation,
            "span": [float(span[0]), float(span[1])],
            "eng": [float(eng[0]), float(eng[1])],
        }
        return Cal({"ratiometric": param})

    @property
    def excitation(self) -> Field[Any] | None:
        """The extra field a ratiometric calibration reads."""
        ratio = self._param.get("ratiometric")
        return ratio["excitation"] if ratio else None

    def to_json(self) -> Any:
        ratio = self._param.get("ratiometric")
        if not ratio:
            return self._param
        return {"ratiometric": {**ratio, "excitation": ratio["excitation"].path}}


@dataclass(frozen=True)
class Calibrated:
    """A `Mux` mapping value: ``source`` through ``cal``."""

    source: Field[Literal["f64"]]
    cal: Cal
    __hash__ = None  # type: ignore[assignment]
