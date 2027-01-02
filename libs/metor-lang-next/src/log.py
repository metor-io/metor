"""Lines for whoever runs this program, as in `import log` and `log.warn(f"{r=}")`.

The host decides where a line goes, and gets it at once. An f-string has room for 256
bytes, and is made even if the host drops the line, unless `enabled` is asked first.
"""


class Level(Enum):
    Debug = 10
    Info = 20
    Warn = 30
    Error = 40


type _Line = FixedStr[Literal[256]]


@extern("metor_log")
def _write(level: Level, text: Slice[u8], file: Slice[u8], line: u32, /) -> None: ...


@extern("metor_log_enabled")
def enabled(level: Level, /) -> bool:
    """Whether the host wants lines of this level."""
    ...


@overload
def debug(text: str, /, *, at: Location = caller()) -> None:
    """Says what is only of use to find out what goes wrong."""
    _write(Level.Debug, text.as_bytes(), at.file.as_bytes(), at.line)


@overload
def debug(text: ref[_Line], /, *, at: Location = caller()) -> None:
    """Says what is only of use to find out what goes wrong."""
    _write(Level.Debug, text.as_str().as_bytes(), at.file.as_bytes(), at.line)


@overload
def info(text: str, /, *, at: Location = caller()) -> None:
    """Says what happens as it should."""
    _write(Level.Info, text.as_bytes(), at.file.as_bytes(), at.line)


@overload
def info(text: ref[_Line], /, *, at: Location = caller()) -> None:
    """Says what happens as it should."""
    _write(Level.Info, text.as_str().as_bytes(), at.file.as_bytes(), at.line)


@overload
def warn(text: str, /, *, at: Location = caller()) -> None:
    """Says what may be wrong."""
    _write(Level.Warn, text.as_bytes(), at.file.as_bytes(), at.line)


@overload
def warn(text: ref[_Line], /, *, at: Location = caller()) -> None:
    """Says what may be wrong."""
    _write(Level.Warn, text.as_str().as_bytes(), at.file.as_bytes(), at.line)


@overload
def error(text: str, /, *, at: Location = caller()) -> None:
    """Says what is wrong."""
    _write(Level.Error, text.as_bytes(), at.file.as_bytes(), at.line)


@overload
def error(text: ref[_Line], /, *, at: Location = caller()) -> None:
    """Says what is wrong."""
    _write(Level.Error, text.as_str().as_bytes(), at.file.as_bytes(), at.line)
