from dataclasses import dataclass
from typing import dataclass_transform

@dataclass_transform(kw_only_default=True)
class Record:
    id: i64 = 5

    def tag(self) -> i64:
        return self.id * 10

class Point(Record):
    x: i64

@dataclass
class Reading[T]:
    value: T

@dataclass
class Tagged[A, B](Reading[B]):
    tag: A

def newest[T: Record](a: T, b: T) -> T:
    return copy(b) if a.id < b.id else copy(a)

@export
def f(n: i64) -> i64:
    t = Tagged(n, 2.5)
    return newest(Point(x=n), Point(x=2, id=n)).tag() + i64(t.value)
