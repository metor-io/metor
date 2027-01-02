from dataclasses import dataclass


class DeltaState:
    last: f64 | None

    def __init__(self) -> None:
        self.last = None


@node
def delta(x: f64, *, state: mut[DeltaState] = DeltaState()) -> f64:
    last = state.last
    state.last = x
    return 0.0 if last is None else x - last


@derive(Copy)
@dataclass
class Last[T]:
    value: T | None = None


@node
def hold[T: (f64, i32)](x: T, keep: bool, *, state: mut[Last[T]] = Last()) -> T:
    last = state.value
    if last is None or not keep:
        state.value = x
        return x
    return last


@node
def change(x: f64) -> f64:
    return delta(delta(x)) if x > 0.0 else hold(x, True)


step = export("step", node=True)


@step
def run(x: f64, y: f64) -> f64:
    return change(x) - change(y) + f64(hold(i32(x), y > x))


@export
def once(x: f64) -> f64:
    state = DeltaState()
    return delta(x, state=state) + delta(x + 1.0, state=state)
