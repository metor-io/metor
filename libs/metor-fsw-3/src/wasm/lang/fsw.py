"""What systems written in Python import from metor, as `metor.fsw`."""

from typing import Literal, dataclass_transform

system = export("system", node=True)


@dataclass_transform(kw_only_default=True)
class Frame:
    """What systems send each other: `class Imu(Frame)`.

    Its fields have the layout that Rust's `#[derive(Frame)]` gives them.
    """

    timestamp: Timestamp = Timestamp.MIN
    """When it is from. The host sets one that is still `Timestamp.MIN` to the
    time of the cycle that publishes the frame."""


@dataclass_transform(kw_only_default=True)
class State:
    """What a system keeps between its steps: `class NavState(State)`."""


class Input[T: Frame]:
    """Every sample of an input that a system has not read, oldest first.

    The host makes one. Before each step it adds the samples that came, and
    drops those that are no longer here.
    """

    _unread: Slice[T]

    def drain(self: mut[Self]) -> Slice[T]:
        """Reads all of them."""
        all = self._unread
        self._unread = self._unread[len(all):]
        return all

    def latest(self: mut[Self]) -> T | None:
        """Returns a copy of the newest, and skips the others. It stays unread,
        so this returns it again until a newer one arrives."""
        if len(self._unread) == 0:
            return None
        self._unread = self._unread[-1:]
        return copy(self._unread[0])


class Room[T: Frame, N: int]:
    """What an `Output` holds, which a `with` can enter to fill in a frame."""

    _count: u32
    """How many frames there are."""
    _dropped: u32
    """How many did not fit."""
    _frames: Array[T, N]
    _spare: T
    """What a `with` fills in if there is no room."""

    def __enter__(self: mut[Self]) -> new[T]:
        next = usize(self._count)
        if next == len(self._frames):
            return self._spare
        return self._frames[next]

    def __exit__(self: mut[Self], *_: object) -> None:
        if usize(self._count) == len(self._frames):
            self._dropped += 1
        else:
            self._count += 1


class Output[T: Frame, N: int = Literal[1]]:
    """Room for the frames that a system publishes in one step.

    The host makes one, and sets both counts to 0 before each step.
    """

    _room: Room[T, N]

    def frame(self: mut[Self]) -> mut[Room[T, N]]:
        """Fills in a frame where it is, as in `with out.frame() as o:`, and
        publishes it when the step ends. Without room it is dropped."""
        return self._room

    def write(self: mut[Self], frame: T) -> bool:
        """Publishes a copy of `frame` when the step ends, or returns `False` if
        there is no room."""
        room = borrow(self._room)
        next = usize(room._count)
        if next == len(room._frames):
            room._dropped += 1
            return False
        room._frames[next] = copy(frame)
        room._count += 1
        return True
