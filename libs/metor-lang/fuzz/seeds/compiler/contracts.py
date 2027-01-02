"""The frames the ADCS samples share. Ports parts of
`examples/adcs-fsw3/contracts/src/frames.rs`."""

from enum import Enum
from typing import Literal

from metor.fsw import Frame


class Mode(Enum):
    """An ADCS phase. Stored as the smallest unsigned integer that fits."""

    IDLE = 0
    SETTLING = 1
    POINTING = 2
    SAFE = 3
    DETUMBLE = 4


class ModeCmd(Frame):
    """The commanded phase. The compiler adds the seven bytes of padding."""

    mode: Mode


class AttitudeEstimate(Frame):
    q_hat_b_eci: Quat
    omega_b: Vec3
    b_hat_b: Vec3
    p: Mat6


class Sensors(Frame):
    gyro_b: Vec3
    css: Array[f64, Literal[6]]
    mag_b: Vec3


class Gps(Frame):
    pos_eci: Vec3
    vel_eci: Vec3


class Wheels(Frame):
    ang_momentum_b: Vec3


class TorqueCmd(Frame):
    torque_b: Vec3


class MtqCmd(Frame):
    dipole_b: Vec3


class Body(Frame):
    q_b_eci: Quat
    omega_b: Vec3
    pos_eci: Vec3
    vel_eci: Vec3
