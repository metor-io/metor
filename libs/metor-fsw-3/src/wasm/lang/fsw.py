"""What systems written in Python import from metor, as `metor.fsw`."""

from typing import Literal

system = export("system")


class Output[T, N: int = Literal[1]]:
    """Room for the frames that a system publishes in one step.

    The host makes one, and sets both counts to 0 before each step.
    """

    _count: u32
    """How many frames there are."""
    _dropped: u32
    """How many did not fit."""
    _frames: Array[T, N]

    @mut
    def write(self, frame: T) -> bool:
        """Publishes a copy of `frame` when the step ends, or returns `False` if
        there is no room."""
        next = usize(self._count)
        if next == len(self._frames):
            self._dropped += 1
            return False
        self._frames[next] = copy(frame)
        self._count += 1
        return True
