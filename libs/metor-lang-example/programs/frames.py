"""What the flight software sends from one system to another."""


class Mode(Enum):
    Idle = 0
    Detumble = 4


@derive(Copy)
@dataclass
class Imu:
    time: i64
    rate: Vec3
    good: bool


@derive(Copy)
@dataclass
class Torque:
    """What the wheels should do."""

    value: Vec3
