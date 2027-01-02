from dataclasses import dataclass
from math import atan2, isnan, pi, sin
from typing import Literal

type Grid = Array[i32, Literal[2], Literal[3]]


@derive(Copy)
@dataclass
class Point:
    at: Vec3
    turn: Quat

    @staticmethod
    def start() -> Point:
        return Point([0.0, 1.0, 2.0], Quat.identity())


def grid(k: i32) -> i32:
    g: Grid = [[1, 2, 3], [4, 5, k]]
    g[0] = g[1] * k if k > 2 else g[1]
    n: i32 = 0
    for row in g:
        for x in row[1:]:
            n += abs(x)
    return clamp(n, 0, max(k, 7))


def fill(k: u8) -> usize:
    all: Array[u8, Literal[64]] = [k] * 64
    some: FixedList[u8, Literal[4]] = [k, 1]
    some.append(all[3])
    return len(some)


def spin(p: Point, m: Mat3) -> Vec3:
    q = Quat.from_axis_angle(p.at, pi / 2) * p.turn
    n = sin(m) * p.at + q.to_rot_mat() @ m
    n[2] = [atan2(m[0, 1], 1.0), 0.0, 1.0 if isnan(m[0][0]) else 2.0]
    return q * (n @ min(p.at, 0.5))
