"""Lines for whoever runs this program, as in `import log` and `log.warn(f"{r=}")`.

The host decides where a line goes, and gets it at once. An f-string has room for 256
bytes, and is made even if the host drops the line, unless `enabled` is asked first.
"""

from enum import Enum

class Level(Enum):
    Debug = 10
    Info = 20
    Warn = 30
    Error = 40

def enabled(level: Level, /) -> bool:
    """Whether the host wants lines of this level."""
def debug(text: str, /, *, at: Location = caller()) -> None:
    """Says what is only of use to find out what goes wrong."""
def info(text: str, /, *, at: Location = caller()) -> None:
    """Says what happens as it should."""
def warn(text: str, /, *, at: Location = caller()) -> None:
    """Says what may be wrong."""
def error(text: str, /, *, at: Location = caller()) -> None:
    """Says what is wrong."""
