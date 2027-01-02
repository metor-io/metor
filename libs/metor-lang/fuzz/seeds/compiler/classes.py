from dataclasses import dataclass
from typing import Literal

class Stack[T, N: int = Literal[4]]:
    items: FixedList[T, N]
    pushed: i64

    def __init__(self) -> None:
        self.items = FixedList()
        self.pushed = 0

    def push(self: mut[Self], item: own[T]) -> bool:
        self.pushed += 1
        return self.items.append(item)

    def used(self) -> usize:
        return len(self.items)

    def at(self, i: usize) -> T:
        return copy(self.items[i])

    @staticmethod
    def of[A, M: int](item: own[A]) -> Stack[A, M]:
        s: Stack[A, M] = Stack()
        s.push(item)
        return s

@derive(Copy)
@dataclass
class Pair[A, B]:
    a: A
    b: B

    def flip(self) -> Pair[B, A]:
        return Pair(copy(self.b), copy(self.a))

    def with_a[C](self, a: C) -> Pair[C, B]:
        return Pair(copy(a), copy(self.b))

@dataclass
class Big:
    n: i64
    m: i64 = 7
