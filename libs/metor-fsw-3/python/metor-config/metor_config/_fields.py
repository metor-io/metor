"""Fields of a frame port, which a `Mux` maps into a new frame."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Generic, Iterable, TypeVar, cast

if TYPE_CHECKING:
    from ._model import OutPort

S = TypeVar("S", bound=str)
E = TypeVar("E", bound="Field[Any]")


class Field(Generic[S]):
    """One leaf, or a group of leaves, of an output port.

    ``signature`` is the leaf's type and shape, as ``"f64[3]"``, or a group's
    leaves by relative path, as ``"{a:f64,b:f64[3]}"``.
    """

    def __init__(self, port: OutPort[Any], path: str, signature: str = "") -> None:
        self.port = port
        self.path = path
        self.signature = signature

    def __repr__(self) -> str:
        return f"Field({self.port.name}.{self.path}: {self.signature})"


class ArrayField(Field[S], Generic[S, E]):
    """An array field whose elements are ``E``: a shaped leaf such as
    ``f64[6]``, or a group whose children are named ``0..N``."""

    def __getitem__(self, i: int) -> E:
        """Element ``i`` of a shaped leaf, or child ``i`` of a group."""
        return cast(E, ArrayField(self.port, f"{self.path}.{i}"))

    __iter__ = None
    """Blocks Python's fallback iteration through ``__getitem__``; an
    `ArrayField` is not a sequence."""


def _children(names: Iterable[str], path: str) -> list[str]:
    """The distinct segments right under ``path`` in ``names``, in order."""
    prefix = path + "."
    found: dict[str, None] = {}
    for name in names:
        if name.startswith(prefix):
            found.setdefault(name[len(prefix) :].split(".", 1)[0])
    return list(found)


def _is_index_run(children: list[str]) -> bool:
    return children == [str(i) for i in range(len(children))]
