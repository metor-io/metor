//! Small functions that are put where they are called, and short loops that are written
//! out. [`Program`] runs each call in WASM, and in the interpreter with and without that.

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

#[test]
fn short_loops_do_what_long_ones_do() {
    let source = "
def ends_early(n: i32) -> i32:
    total = 0
    for i in range(5):
        if i == n:
            break
        total += 10 + i
    else:
        total += 1000
    return total

def skips(n: i32) -> i32:
    total = 0
    for i in range(5):
        if i == n:
            continue
        total += 10 + i
    return total

def returns(n: i32) -> i32:
    for i in range(4):
        for j in range(3):
            if i * j == n:
                return i * 10 + j
    return -1

def leaves_the_outer(n: i32) -> i32:
    total = 0
    while total < 100:
        for i in range(3):
            total += i * n
        else:
            if n > 4:
                break
        total += 1
    return total

def counts() -> i32:
    total = 0
    for i in range(3):
        total = total * 10 + i
        i += 5
        total += i
    for i in range(4, 0, -2):
        total = total * 10 + i
    for i in range(3, 3):
        total = 0
    for i in range(1, 4, 2):
        for j in range(i):
            total += j
    return total

def changes(n: i32) -> i32:
    i = 0
    total = 0
    while i < 6:
        i += 1
        if n > 2:
            i += 1
        total += i
    return total + i * 100

def ends_wrapped() -> i32:
    total = 0
    i: u8 = 250
    while i > 100:
        i += 1
        total += 1
    return total + i32(i)

def wraps() -> i32:
    i: u8 = 250
    for _ in range(3):
        i += 3
    return i32(i)

def may_not_run(n: i32) -> i32:
    last = 7
    for i in range(n):
        last = 5
    return last

def moves() -> i32:
    xs = [1, 2, 3, 4]
    first = shift_left(xs, 5)
    return first * 1000 + xs[0] * 100 + xs[2] * 10 + xs[3]

def is_long() -> i32:
    total = 0
    for i in range(1000):
        total += i
    return total
";
    let mut program = Program::new(source);
    assert_eq!(program.int("ends_early", &[2]), 21);
    assert_eq!(program.int("ends_early", &[9]), 1060);
    assert_eq!(program.int("skips", &[1]), 49);
    assert_eq!(program.int("returns", &[4]), 22);
    assert_eq!(program.int("returns", &[5]), -1);
    assert_eq!(program.int("leaves_the_outer", &[5]), 15);
    assert_eq!(program.int("leaves_the_outer", &[3]), 100);
    // 0 + 5, 51 + 6, 572 + 7; then 5794, 57942; then 0 + 0 + 1 + 2
    assert_eq!(program.int("counts", &[]), 57_945);
    assert_eq!(program.int("changes", &[0]), 621);
    assert_eq!(program.int("changes", &[3]), 612);
    assert_eq!(program.int("ends_wrapped", &[]), 6);
    assert_eq!(program.int("wraps", &[]), 3);
    assert_eq!(program.int("may_not_run", &[0]), 7);
    assert_eq!(program.int("may_not_run", &[2]), 5);
    assert_eq!(program.int("moves", &[]), 1245);
    assert_eq!(program.int("is_long", &[]), 499_500);
}

#[test]
fn an_index_that_is_known_can_be_out_of_bounds() {
    let source = "
def f(n: i32) -> i32:
    xs = [1, 2, 3]
    total = n
    k: u32 = 0
    for i in range(4):
        if i < n:
            total += xs[k]
        k += 1
    return total
";
    let mut program = Program::new(source);
    assert_eq!(program.int("f", &[3]), 9);
    assert!(program.traps("f", &[4]));
}

#[test]
fn a_result_is_built_where_it_goes() {
    let source = "
def grown(a: ref[V], n: i32) -> V:
    out = copy(a)
    for i in range(3):
        out.x += a.y * n
    return out

def either(a: ref[V], n: i32) -> V:
    out = copy(a)
    if n > 0:
        return V(n, n)
    out.y = n
    return out

def swapped_if(a: ref[V], n: i32) -> V:
    out = copy(a)
    if n > 0:
        return V(out.y, out.x)
    out.x += 1
    return out

def count(a: ref[V], n: i32) -> i32:
    return a.x if n == 0 else count(a, n - 1) + 1

def counted(a: ref[V], n: i32) -> V:
    out = copy(a)
    # This stays a call.
    out.y = count(out, n)
    return out

def replace(a: mut[V], b: ref[V]) -> None:
    new = V(b.y, b.x)
    a = new

def refuse(a: mut[V], n: i32) -> None:
    new = V(1, 1 // n)
    a = new

def turned(a: V) -> V:
    b = swap(a)
    c = swap(b)
    return b

def f(n: i32) -> i32:
    p = V(1, 2)
    p = grown(p, n)
    q = either(p, n)
    r = either(p, -n)
    replace(p, q)
    refuse(q, 1)
    p = add(p, turned(r))
    return p.x * 10000 + p.y * 100 + q.x * 10 + q.y

def g(n: i32) -> i32:
    p = V(1, 2)
    q = swapped_if(p, n)
    r = counted(q, n)
    return q.x * 1000 + r.y * 100 + (q.y if n > 0 else q.y - 1) + n
";
    let mut program = Program::new(&format!("{VECTOR}{source}"));
    // (7, 2), (1, 1), (7, -1); (1, 1), (1, 1); (1, 1) + (-1, 7)
    assert_eq!(program.int("f", &[1]), 811);
    assert_eq!(program.int("g", &[1]), 2_302);
    assert_eq!(program.int("g", &[0]), 2_201);
}

/// A number that is passed on needs no copy, unless one of the two changes.
#[test]
fn numbers_are_copied_where_that_matters() {
    let mut program = Program::new(
        "
def add(a: i64, b: i64) -> i64:
    return a + b

def halved(x: i64, y: i64) -> i64:
    # The result is ready before the last use of `y`.
    r = x // 2
    r = r + y
    return r

def changes(x: i64) -> i64:
    x += 1
    x *= 2
    return x

def same(x: i64) -> i64:
    return x

def pick(x: i64) -> i64:
    r = 0
    if x > 2:
        r = x * 10
    return r + x - x

def lent(x: mut[i64], y: i64) -> i64:
    x += y
    r = x
    x += y
    return r

def f(m: i32) -> i64:
    n = i64(m)
    x = n
    kept = x
    y = changes(x)
    x = add(x, x)
    x = halved(x, x)
    x = halved(n, x)
    same(x)
    z = same(x)
    z += 1
    for i in range(3):
        x = pick(x) + i64(i)
        x = lent(x, x)
    return x * 1000000 + y * 10000 + z * 100 + kept

def through(x: mut[i64]) -> i64:
    a = add(x, 1)
    x = add(x, x)
    x = halved(x, x)
    b = lent(x, x)
    return a * 10000 + b * 100 + x

def g(m: i32) -> i64:
    x = i64(m)
    return through(x) * 100 + x
",
    );
    let halved = |x: i64, y: i64| x / 2 + y;
    let n = 5;
    let mut x = halved(n, halved(2 * n, 2 * n));
    let z = x + 1;
    for i in 0..3 {
        x = if x > 2 { x * 10 } else { 0 } + i;
        // `lent` gets `x` as it is before the call, and the call then sets it.
        x += x;
    }
    assert_eq!(
        program.int("f", &[n as i32]),
        x * 1_000_000 + 12 * 10_000 + z * 100 + n
    );
    // `x` is 10, then 15, and then 30, which `lent` returns before it is 45.
    assert_eq!(
        program.int("g", &[5]),
        (6 * 10_000 + 30 * 100 + 45) * 100 + 45
    );
}
