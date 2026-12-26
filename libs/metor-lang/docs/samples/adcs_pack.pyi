"""What the compiler derives from the Rust pack's manifest. `nav` and `ctrl`
stay in Rust; config code imports them like any other system."""

from dataclasses import dataclass

from contracts import AttitudeEstimate, Gps, ModeCmd, MtqCmd, Sensors, TorqueCmd, Wheels

@dataclass
class PlantOut:
    sensors: Sensors
    gps: Gps
    wheels: Wheels

@dataclass
class CtrlOut:
    torque_cmd: TorqueCmd
    mtq_cmd: MtqCmd

def plant(
    *, torque_cmd: TorqueCmd, mtq_cmd: MtqCmd, init_rate: f64, seed: u64, altitude: f64 = 400e3
) -> PlantOut: ...
def nav(*, sensors: Sensors, gps: Gps, meas_sigma: f64 = 0.02) -> AttitudeEstimate: ...
def ctrl(
    *,
    estimate: AttitudeEstimate,
    gps: Gps,
    mode: ModeCmd,
    sensors: Sensors,
    wheels: Wheels,
    q_weight: f64 = 5.0,
    r_weight: f64 = 8.0,
) -> CtrlOut: ...
