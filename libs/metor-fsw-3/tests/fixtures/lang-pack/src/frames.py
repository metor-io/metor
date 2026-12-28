"""Frames with the layouts of the Rust ones in `tests/lang.rs`."""

from dataclasses import dataclass
from enum import Enum
from typing import Literal

from metor.fsw import Frame


class Imu(Frame):
    sample: f64


class Phase(Enum):
    IDLE = 0
    SAFE = 1
    DETUMBLE = 2


@derive(Copy)
@dataclass
class Point:
    x: f32
    on: bool


class Mixed(Frame):
    phase: Phase
    count: i32
    rate: Vec3
    css: Array[f64, Literal[2]]
    point: Point
    name: FrameStr[Literal[8]]
