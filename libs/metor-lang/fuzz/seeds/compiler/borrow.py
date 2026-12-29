from dataclasses import dataclass
from typing import Literal

@dataclass
class Filter:
    gain: f64
    taps: FixedList[f64, Literal[4]]
    name: str

    def add(self: mut[Self], x: f64) -> Slice[f64]:
        self.taps.append(x)
        return self.taps

@dataclass
class Bank:
    filters: FixedList[Filter, Literal[3]]
    count: u32 = 0

@export
def f(n: usize, c: bool) -> f64:
    bank = Bank([Filter(1.0, [0.5], "a"), Filter(2.0, [], "b")])
    f = borrow(bank.filters[n])
    f.gain *= 3.0
    taps = borrow(f.taps)
    taps.append(f64(n))
    last = f.add(4.0)[-1]
    f.name = f.name[1:]
    if c:
        g = borrow(bank.filters[0])
        g.gain = last
    for i in range(2):
        one = borrow(bank.filters[i])
        one.taps[0] = one.gain
    bank.count += 1
    return bank.filters[0].taps[0] + bank.filters[1].gain
