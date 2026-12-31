//! Small functions that are put where they are called. [`Program`] runs each call
//! in WASM, and in the interpreter with and without that.

mod common;

use common::Program;

const VECTOR: &str = "
@derive(Copy)
@dataclass
class V:
    x: i32
    y: i32

def add(a: ref[V], b: ref[V]) -> V:
    return V(a.x + b.x, a.y + b.y)

def swap(a: ref[V]) -> V:
    return V(a.y, a.x)
";

#[test]
fn results_can_go_where_an_argument_is() {
    let source = "
def f(n: i32) -> i32:
    p = V(n, 1)
    p = swap(p)
    p = add(p, p)
    p = add(swap(p), add(p, V(1, 10)))
    return p.x * 1000 + p.y
";
    let mut program = Program::new(&format!("{VECTOR}{source}"));
    // (1, 7), (2, 14), (14, 2) + (3, 24)
    assert_eq!(program.int("f", &[7]), 17_026);
}

#[test]
fn calls_in_a_loop_share_locals() {
    let source = "
def twice(n: i32) -> i32:
    double = n + n
    return double

def sum(n: i32) -> i32:
    total = 0
    for i in range(n):
        total += twice(i)
    return total

def f(n: i32) -> i32:
    total = 0
    for i in range(n):
        if i % 2 == 0:
            total += twice(twice(i)) - twice(1)
        else:
            total += sum(i)
    return total
";
    let mut program = Program::new(source);
    assert_eq!(program.int("f", &[5]), 24 - 6 + 6);
}

#[test]
fn arguments_run_in_order_and_once() {
    let source = "
class Count:
    n: i32
    def __init__(self) -> None:
        self.n = 0
    def next(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

def pair(a: i32, b: i32) -> i32:
    return a * 10 + b

def same(a: i32) -> i32:
    return a * 10 + a

def ignore(a: i32) -> i32:
    return 1

def f() -> i32:
    c = Count()
    return pair(c.next(), c.next()) * 100 + same(c.next())

def g(n: i32) -> i32:
    return ignore(1 // n)
";
    let mut program = Program::new(source);
    assert_eq!(program.int("f", &[]), 1233);
    assert_eq!(program.int("g", &[1]), 1);
    assert!(program.traps("g", &[0]));
}

#[test]
fn a_parameter_that_changes_is_a_copy() {
    let source = "
def bump(n: i32) -> i32:
    n += 1
    return n

def turn(v: V) -> i32:
    v = V(v.y, 5)
    return v.x + v.y

def f(n: i32) -> i32:
    v = V(1, 2)
    return bump(n) * 100 + n * 10 + turn(v) + v.x
";
    let mut program = Program::new(&format!("{VECTOR}{source}"));
    assert_eq!(program.int("f", &[3]), 400 + 30 + 7 + 1);
}

#[test]
fn lent_results_lead_to_the_same_place() {
    let source = "
@dataclass
class Two:
    a: V
    b: V
    c: V | None

def second(two: mut[Two]) -> mut[V]:
    return two.b

def x_of(two: mut[Two]) -> mut[i32]:
    return second(two).x

def third(two: ref[Two]) -> ref[V] | None:
    return two.c

def x_or(v: ref[V] | None, n: i32) -> i32:
    return n if v is None else v.x

def f(there: bool) -> i32:
    two = Two(V(1, 2), V(3, 4), V(5, 6) if there else None)
    v = borrow_mut(second(two))
    v.y = 7
    x = borrow_mut(x_of(two))
    x += 5
    return two.b.x * 100 + two.b.y * 10 + x_or(third(two), 9)

def g(n: i32) -> i32:
    return f(n > 0)
";
    let mut program = Program::new(&format!("{VECTOR}{source}"));
    assert_eq!(program.int("g", &[1]), 875);
    assert_eq!(program.int("g", &[0]), 879);
}

#[test]
fn what_is_moved_in_can_come_back() {
    let source = "
@dataclass
class Box:
    n: i32

def same(b: Box) -> Box:
    return b

def open(b: Box) -> i32:
    return b.n

def f(n: i32) -> i32:
    b = Box(n)
    b = same(same(b))
    return open(b)
";
    let mut program = Program::new(source);
    assert_eq!(program.int("f", &[42]), 42);
}

#[test]
fn some_functions_stay_calls() {
    let source = "
def fall(n: i32) -> i32:
    return 0 if n == 0 else n + fall(n - 1)

def is_even(n: i32) -> bool:
    return True if n == 0 else is_odd(n - 1)

def is_odd(n: i32) -> bool:
    return False if n == 0 else is_even(n - 1)

def sign(n: i32) -> i32:
    if n < 0:
        return -1
    return 1

def f(n: i32) -> i32:
    return fall(n) * 100 + i32(is_even(n)) * 10 + sign(n) + sign(-n)
";
    let mut program = Program::new(source);
    assert_eq!(program.int("f", &[4]), 1010);
}

/// Each call on its own fits the stack here, but all of their locals would not.
#[test]
fn a_frame_that_would_be_too_large_keeps_its_calls() {
    let source = "
def a(n: i32) -> i32:
    xs: Array[i32, Literal[150]] = [n] * 150
    return xs[0]

def b(n: i32) -> i32:
    xs: Array[i32, Literal[160]] = [n] * 160
    return xs[1]

def c(n: i32) -> i32:
    xs: Array[i32, Literal[170]] = [n] * 170
    return xs[2]

def f(n: i32) -> i32:
    big: Array[i64, Literal[8000]] = [i64(n)] * 8000
    return a(n) + b(n) + c(n) + i32(big[7])
";
    let mut program = Program::new(&format!("from typing import Literal\n{source}"));
    assert_eq!(program.int("f", &[5]), 20);
}
