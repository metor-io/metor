"""Ports the plant, `gnc`, and the feedback loop of
`examples/adcs-fsw3/target.py`. Runs on the build machine.

Calling a system here does not run it. It makes a node whose result stands for
the frames the node will publish, so wiring is ordinary typed function calls.
"""

from dataclasses import dataclass

from adcs_pack import CtrlOut, ctrl, nav, plant
from contracts import AttitudeEstimate, Body, Gps, Mode, MtqCmd, Sensors, TorqueCmd, Wheels
from metor.config import Scope, Target, deploy, env, listen, peer
from mode import mode


@dataclass
class Gnc:
    estimate: AttitudeEstimate
    ctrl: CtrlOut


def gnc(s: Mut[Scope], *, sensors: Sensors, gps: Gps, wheels: Wheels) -> Gnc:
    """Estimates the attitude and commands the actuators."""
    estimate = s.add("nav", nav(sensors=sensors, gps=gps))
    cmd = s.add("mode", mode(mode=Mode.POINTING))
    out = s.add("ctrl", ctrl(estimate=estimate, gps=gps, mode=cmd, sensors=sensors, wheels=wheels))
    s.mux(
        "est_body",
        Body(
            q_b_eci=estimate.q_hat_b_eci,
            omega_b=estimate.omega_b,
            pos_eci=gps.pos_eci,
            vel_eci=gps.vel_eci,
        ),
        on=estimate,
        max_age=0.5,
    )
    return Gnc(estimate, out)


p_plant, p_fsw = env("METOR_DEPLOY_PORTS", default="2240,2241").split(",")

sim = Target(cycle_rate=120.0, namespace="plant")
torque = sim.loop(TorqueCmd)
mtq = sim.loop(MtqCmd)
world = sim.add("plant", plant(torque_cmd=torque, mtq_cmd=mtq, init_rate=0.15, seed=42))
sim_pub = sim.publish("pub", listen(f"[::]:{p_plant}"), world)

fsw = Target(cycle_rate=120.0, namespace="fsw")
mirror = fsw.subscribe("plant", peer(sim_pub), world)
g = gnc(fsw, sensors=mirror.sensors, gps=mirror.gps, wheels=mirror.wheels)
fsw_pub = fsw.publish("pub", listen(f"[::]:{p_fsw}"), g.ctrl)

# The plant applies the controller's commands one cycle late.
cmds = sim.subscribe("ctrl", peer(fsw_pub), g.ctrl)
sim.connect(torque, cmds.torque_cmd)
sim.connect(mtq, cmds.mtq_cmd)

deploy(sim, fsw)
