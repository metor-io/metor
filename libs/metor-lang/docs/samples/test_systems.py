"""Unit tests written in the dialect. `run` steps a system by hand."""

from contracts import AttitudeEstimate, Mode, ModeCmd
from detumble import detumble
from metor.testing import run
from mode import mode


def test_mode_publishes_its_parameter() -> None:
    assert run(mode)(mode=Mode.SAFE).mode == Mode.SAFE


def test_the_commanded_mode_outlives_its_sample() -> None:
    estimate = AttitudeEstimate(
        q_hat_b_eci=Quat(x=0.0, y=0.0, z=0.0, w=1.0),
        omega_b=vec3(0.1, 0.0, 0.0),
        b_hat_b=vec3(0.0, 0.0, 0.0),
        p=eye(),
    )
    step = run(detumble)
    assert step(estimate=estimate, mode=None, sensors=None) is None
    assert step(estimate=estimate, mode=ModeCmd(mode=Mode.DETUMBLE), sensors=None) is not None
    assert step(estimate=estimate, mode=None, sensors=None) is not None
    assert step.state.mode == Mode.DETUMBLE
