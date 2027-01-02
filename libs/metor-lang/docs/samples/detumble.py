"""The detumble law: ports `contracts/src/mtq.rs` and the detumble branch of
`systems/adcs/src/ctrl.rs`."""

from contracts import AttitudeEstimate, Mode, ModeCmd, MtqCmd, Sensors
from metor.fsw import State, system

MTQ_MAX_DIPOLE: f64 = 0.2


def cross_dipole(k: f64, x_b: Vec3, mag_b: Vec3) -> Vec3:
    """Returns `k (x × B) / |B|²`, or zero when the field vanishes."""
    b2 = dot(mag_b, mag_b)
    if b2 < 1e-18:
        return vec3(0.0, 0.0, 0.0)
    return cross(x_b, mag_b) * (k / b2)


def clamp_dipole(m: Vec3, limit: f64) -> Vec3:
    return vec3(
        clamp(m[0], -limit, limit),
        clamp(m[1], -limit, limit),
        clamp(m[2], -limit, limit),
    )


class DetumbleState(State):
    mode: Mode = Mode.IDLE


@system
def detumble(
    state: mut[DetumbleState],
    *,
    estimate: AttitudeEstimate,
    mode: ModeCmd | None,
    sensors: Sensors | None,
    k_detumble: f64 = 0.00005,
) -> MtqCmd | None:
    """Damps the body rate with the magnetorquers while the mode asks for it.

    `estimate` has no `None`, so the system does not run until one arrives.
    """
    if mode is not None:
        if mode.mode != state.mode:
            log.info("mode changed", to=mode.mode)
        state.mode = mode.mode
    if state.mode != Mode.DETUMBLE:
        return None
    if sensors is None:
        return MtqCmd(dipole_b=vec3(0.0, 0.0, 0.0))
    m = cross_dipole(k_detumble, estimate.omega_b, sensors.mag_b)
    return MtqCmd(dipole_b=clamp_dipole(m, MTQ_MAX_DIPOLE))
