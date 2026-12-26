"""A Kalman measurement update, in the Joseph form `metor-adcs` uses."""

from typing import Literal

type Mat2 = Matrix[f64, Literal[2], Literal[2]]
type Observation = Matrix[f64, Literal[2], Literal[6]]


def update[M: int](p: Mat6, h: Matrix[f64, M, Literal[6]], r: Matrix[f64, M, M]) -> Mat6 | None:
    """Returns the covariance after `M` measurements, or `None` if the innovation is singular."""
    h_t = transpose(h)
    s_inv = inverse(h @ p @ h_t + r)
    if s_inv is None:
        log.warn("singular innovation", r=r)
        return None
    k = p @ (h_t @ s_inv)
    a: Mat6 = eye() - k @ h
    p_new = a @ p @ transpose(a) + k @ r @ transpose(k)
    return (p_new + transpose(p_new)) * 0.5


def update_pair(p: Mat6, h: Observation, r: Mat2) -> Mat6 | None:
    return update(p, h, r)
