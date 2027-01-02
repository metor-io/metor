"""Runs systems in tests, without a coordinator."""

from typing import Any

from metor.fsw import System

class Run[S, **P, R]:
    """One instance of a system. Each call is one step, and `state` persists."""

    now: Timestamp
    state: S

    def __call__(self, *args: P.args, **kwargs: P.kwargs) -> R: ...

def run[S, **P, R](system: System[S, P, Any, R], /) -> Run[S, P, R]: ...
