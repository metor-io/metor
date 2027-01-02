from dataclasses import dataclass
from typing import Literal

type Names = FixedList[str, Literal[4]]

@dataclass
class Token:
    text: str
    last: str | None = None

    def step(self: mut[Self], n: usize) -> str:
        first = self.text[:n]
        self.last = first
        self.text = self.text[n:]
        return first

def halves(s: str) -> tuple[str, str]:
    return s[:1], s[1:]

def longest(names: Slice[str]) -> str | None:
    best: str | None = None
    for name in names:
        if best is None or len(name) > len(best):
            best = name
    return best

@export
def f(xs: Slice[u8], c: bool) -> usize:
    t = Token("one two")
    names: Names = [t.step(3)]
    a, b = halves(t.text)
    names.append(a)
    names.append(b)
    best = longest(names)
    names.clear()
    views: FixedList[Slice[u8], Literal[2]] = [xs]
    views[0] = xs[:0] if c else views[0]
    return len(views[0]) + (0 if best is None else len(best))
