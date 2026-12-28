from dataclasses import dataclass
from typing import Literal

@dataclass
class Reader:
    rest: Slice[u8]
    read: i64 = 0

    def take(self: mut[Self], n: usize) -> Slice[u8]:
        first = self.rest[:n]
        self.rest = self.rest[n:]
        self.read += 1
        return first

    def skip(self: own[Self], n: usize) -> Reader:
        self.rest = self.rest[n:]
        return self

class Words:
    text: str

    def __init__(self, text: str) -> None:
        self.text = text.strip()

    def next(self: mut[Self]) -> str:
        at = self.text.find(" ")
        if at is None:
            word = self.text
            self.text = self.text[len(self.text):]
            return word
        word = self.text[:at]
        self.text = self.text[at + 1:]
        return word

@export
def f(xs: Slice[u8], c: bool) -> usize:
    r = Reader(xs) if c else Reader(b"abc").skip(1)
    a = r.take(1)
    w = Words("one two")
    first = w.next()
    return len(a) + len(r.rest) + len(first) + len(w.next())
