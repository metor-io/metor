//! Arrays, and the loops that go through them.

mod common;

use common::{Program, errors, is_marked_right};

const HEAD: &str = "
type Pair = Array[i32, Literal[2]]
type Grid = Array[i32, Literal[2], Literal[3]]

@dataclass
class Box:
    n: i32

@dataclass
class Holder:
    boxes: Array[Box, Literal[3]]
    counts: Array[u8, Literal[3]]
    at: u32

    def next(self: mut[Self]) -> i32:
        self.at += 1
        return i32(self.at)

def holder() -> Holder:
    return Holder([Box(1), Box(2), Box(3)], [4, 5, 6], 0)

def take(b: Box) -> i32:
    return b.n

def fill(xs: mut[Pair], n: i32) -> None:
    xs[0] = n
    xs[1] = n + 1

def swapped(xs: ref[Pair]) -> Pair:
    return [xs[1], xs[0]]
";

/// Calls each function with each number, and compares with what Python gives.
fn check(functions: &[(&str, &[(i32, i64)])]) {
    let names = functions.iter().map(|(body, _)| *body).enumerate();
    let source: String = names
        .map(|(i, body)| {
            let body = body.replace('\n', "\n    ");
            format!("\ndef f{i}(n: i32) -> i32:\n    {body}\n")
        })
        .collect();
    let mut program = Program::new(&format!("{HEAD}{source}"));
    for (i, (body, cases)) in functions.iter().enumerate() {
        for (arg, want) in *cases {
            assert_eq!(program.int(&format!("f{i}"), &[*arg]), *want, "{body}");
        }
    }
}

#[test]
fn elements_are_read_and_changed() {
    check(&[
        (
            "xs = [1, 2, n]\nreturn xs[0] * 100 + xs[1] * 10 + xs[-1]",
            &[(3, 123)],
        ),
        (
            "xs = [1, 2, n]\nxs[0] = 7\nxs[-2] += 4\nreturn xs[0] * 10 + xs[1]",
            &[(3, 76)],
        ),
        (
            "xs = [1, 2, n]\ni = u32(n)\nxs[i] += 5\nxs[i - 1] *= 3\nreturn xs[0] * 100 + xs[1] * 10 + xs[2]",
            &[(1, 371), (2, 167)],
        ),
        (
            "xs = [n] * 40\nxs[3] = 1\nys = copy(xs)\nxs[4] = 0\nreturn ys[39] + ys[3] + ys[4] + xs[4]",
            &[(7, 15)],
        ),
        (
            "xs = [swapped([1, n])] * 3\nxs[1][0] = 9\nreturn xs[0][0] * 100 + xs[1, 0] * 10 + xs[2, 1]",
            &[(5, 591)],
        ),
        (
            "m: Grid = [[1, 2, 3], [4, 5, n]]\ni = u32(n) % 2\nm[i, 2] += 1\nrow = m[i]\nm[i][0] = 0\nreturn row[0] * 100 + row[2] * 10 + m[i, 0]",
            &[(6, 140), (7, 480)],
        ),
        (
            "xs: Pair = [0, 0]\nfill(xs, n)\nxs = swapped(xs)\nreturn xs[0] * 10 + xs[1]",
            &[(3, 43)],
        ),
        (
            "m = [[0, 0], [0, 0]]\ni = u32(n)\nfill(m[i], 5)\nreturn m[0, 1] * 10 + m[1, 1]",
            &[(0, 60), (1, 6)],
        ),
        (
            "xs = [1, n]\nxs = [xs[1], xs[0]]\nreturn xs[0] * 10 + xs[1]",
            &[(4, 41)],
        ),
        (
            "return i32(len([1, 2, n])) + i32(len([[0] * 5] * 4))",
            &[(0, 7)],
        ),
        ("return [1, 2, 3][u32(n)]", &[(0, 1), (2, 3)]),
        (
            "xs = [1, n]\nreturn 1 if xs == [1, 2] and xs != [2, 1] else 0",
            &[(2, 1), (3, 0)],
        ),
        (
            "i = u32(n)\nxs = [5, 6]\nreturn xs[i] if i < len(xs) and xs[i] > 5 else -1",
            &[(0, -1), (1, 6), (9, -1)],
        ),
        (
            "xs = [(1, 2.0), (n, 3.0)]\nreturn xs[1][0] + i32(xs[u32(n) - 3][1])",
            &[(3, 5), (4, 7)],
        ),
        (
            "xs: Array[i32 | None, Literal[3]] = [1, None, n]\nx = xs[u32(n) % 3]\nreturn -1 if x is None else x",
            &[(4, -1), (5, 5)],
        ),
        (
            "xs: Pair | None = [n, 2] if n > 0 else None\nreturn 0 if xs is None else xs[0]",
            &[(0, 0), (3, 3)],
        ),
    ]);
}

#[test]
fn elements_can_be_classes() {
    check(&[
        (
            "h = holder()\nh.boxes[u32(n)].n += 5\nh.boxes[0] = Box(9)\nreturn h.boxes[0].n * 100 + h.boxes[1].n * 10 + h.boxes[2].n",
            &[(1, 973), (2, 928)],
        ),
        (
            "h = holder()\nb = borrow_mut(h.boxes[u32(n)])\nb.n = 8\nreturn h.boxes[0].n * 10 + h.boxes[1].n",
            &[(0, 82), (1, 18)],
        ),
        (
            "h = holder()\nxs = copy(h.boxes)\nh.boxes[0].n = 7\nreturn xs[0].n * 10 + h.boxes[0].n + n",
            &[(0, 17)],
        ),
        (
            "a = Box(n)\nxs = [a, Box(2)]\nys = xs\nreturn ys[0].n * 10 + ys[1].n",
            &[(5, 52)],
        ),
    ]);
}

/// Python works out the value first, and then the place that it goes in. An
/// update works out the index before both, and only once.
#[test]
fn an_index_is_worked_out_when_python_does() {
    check(&[
        (
            "h = holder()\nxs = [0, 0, 0]\nxs[h.at] = h.next()\nreturn xs[0] * 10 + xs[1] + n",
            &[(0, 1)],
        ),
        (
            "h = holder()\nxs = [[0, 0], [0, 0]]\nxs[h.at] = [h.next(), 5]\nreturn xs[0, 0] * 10 + xs[1, 0] + n",
            &[(0, 1)],
        ),
        (
            "h = holder()\nxs = [1, 2, 3]\nreturn xs[h.at] * 10 + h.next() + n",
            &[(0, 11)],
        ),
        (
            "h = holder()\nxs = [1, 2, 3]\ni = h.at\nxs[i] += h.next()\nreturn xs[0] + n",
            &[(0, 2)],
        ),
        (
            "h = holder()\nxs = [1, 2, 3]\nxs[h.at] += h.next()\nreturn xs[0] * 100 + xs[1] * 10 + xs[2] + n",
            &[(0, 223)],
        ),
        (
            "h = holder()\nm = [[1, 2], [3, 4]]\nm[h.at, h.at] += h.next()\nreturn m[0, 0] * 1000 + m[0, 1] * 100 + m[1, 0] * 10 + m[1, 1] + n",
            &[(0, 2234)],
        ),
        (
            "h = holder()\nh.boxes[h.at].n += h.next()\nreturn h.boxes[0].n * 100 + h.boxes[1].n * 10 + h.boxes[2].n + n",
            &[(0, 223)],
        ),
        (
            "h = holder()\nxs: Array[u32, Literal[3]] = [0, 1, 2]\nxs[xs[h.at + 1]] += u32(h.next())\nreturn i32(xs[0] * 100 + xs[1] * 10 + xs[2]) + n",
            &[(0, 22)],
        ),
    ]);
}

#[test]
fn loops_go_through_ranges_and_arrays() {
    check(&[
        (
            "t: i32 = 0\nfor i in range(n):\n    t = t * 10 + i\nreturn t",
            &[(-2, 0), (0, 0), (4, 123)],
        ),
        (
            "t: i32 = 0\nfor i in range(2, n):\n    if i == 4:\n        continue\n    if i == 7:\n        break\n    t = t * 10 + i\nreturn t",
            &[(2, 0), (6, 235), (9, 2356)],
        ),
        (
            "t: i32 = 0\nfor i in range(3):\n    t = t * 10 + i\n    i = 100\nreturn t + n",
            &[(0, 12)],
        ),
        (
            "last: i8 = i8(n)\nend: i8 = 127\nfor i in range(last, end):\n    last = i\nreturn i32(last)",
            &[(-128, 126), (127, 127)],
        ),
        (
            "xs = [1, 2, n]\nt = 0\nfor i in range(len(xs)):\n    xs[i] *= 2\n    t = t * 10 + xs[i]\nreturn t",
            &[(4, 248)],
        ),
        (
            "t = 0\nfor x in [1, 2, n]:\n    t = t * 10 + x\nreturn t",
            &[(3, 123)],
        ),
        (
            "t = 0\nfor i, x in enumerate([5, 6, n]):\n    if x == 6:\n        continue\n    t += i32(i) * 100 + x\nreturn t",
            &[(3, 208)],
        ),
        (
            "t = 0\nfor row in [[1, 2], [3, n]]:\n    for x in row:\n        t = t * 10 + x\nreturn t",
            &[(4, 1234)],
        ),
        (
            "t = 0\nfor a, b in [(1, 2), (3, n)]:\n    t = t * 10 + a * b\nreturn t",
            &[(3, 29)],
        ),
        (
            "t: i32 = n\nfor b in holder().boxes:\n    t = t * 10 + b.n\nreturn t",
            &[(0, 123)],
        ),
        (
            "h = holder()\nt: i32 = n\nfor i, b in enumerate(h.boxes):\n    t = t * 10 + b.n * i32(i)\nh.boxes[0].n = 1\nreturn t",
            &[(0, 26)],
        ),
        (
            "t: i32 = 0\nfor i in range(n):\n    for j in range(i):\n        t += 1\nreturn t",
            &[(5, 10)],
        ),
        (
            "for x in [3, 5, 7]:\n    if x > n:\n        return x\nreturn 0",
            &[(3, 5), (7, 0)],
        ),
    ]);
}

#[test]
fn an_index_past_the_end_traps() {
    let source = "
def read(i: u32) -> i32:
    xs = [1, 2, 3]
    return xs[i]
def write(i: u32) -> i32:
    xs = [1, 2, 3]
    xs[i] = 4
    return xs[0]
def row(i: u32, j: u32) -> i32:
    xs = [[1, 2], [3, 4], [5, 6]]
    return xs[i, j]
def unused(i: u32) -> i32:
    xs = [1, 2, 3]
    xs[i]
    return 0
def fourth[N: u32](xs: ref[Array[i32, N]]) -> i32:
    return xs[3]
def of_four(i: u32) -> i32:
    return fourth([0, 0, 0, 7])
def of_three(i: u32) -> i32:
    return fourth([0, 0, 7])
def next_of(n: mut[i32]) -> i32:
    n += 1
    return n
def add_last[N: u32](xs: mut[Array[i32, N]], n: mut[i32]) -> None:
    xs[-1] += next_of(n)
def last(i: i32) -> i32:
    xs = [1, 2, 3]
    add_last(xs, i)
    return xs[2]
";
    let mut program = Program::new(source);
    assert_eq!(program.int("read", &[2]), 3);
    assert_eq!(program.int("write", &[0]), 4);
    assert_eq!(program.int("row", &[2, 1]), 6);
    assert_eq!(program.int("unused", &[2]), 0);
    assert_eq!(program.int("of_four", &[0]), 7);
    assert_eq!(program.int("last", &[5]), 9);
    for (name, args) in [
        ("read", &[3][..]),
        ("read", &[-1]),
        ("write", &[3]),
        ("row", &[3, 0]),
        ("row", &[0, 2]),
        ("unused", &[3]),
        ("of_three", &[0]),
    ] {
        assert!(program.traps(name, args), "{name}{args:?}");
    }
}

/// `Array[T, Literal[2], Literal[3]]` is an array of its rows.
#[test]
fn both_ways_to_write_a_grid_are_one_type() {
    let source = "
def f(m: Array[Array[f64, Literal[3]], Literal[2]]) -> Array[f64, Literal[2], Literal[3]]:
    return m
def g(m: Array[f64, Literal[2], Literal[3]]) -> i32:
    return m  # ERR expected `i32`, found `Array[f64, Literal[2], Literal[3]]`
";
    assert!(is_marked_right("", source));
}

#[test]
fn mistakes_are_refused() {
    let mut wrong = 0;
    for body in [
        "return [1, 2][2]  # ERR this is outside an `Array[i32, Literal[2]]`",
        "xs = [1, 2]\nreturn xs[-3]  # ERR this is outside an `Array[i32, Literal[2]]`",
        "xs = [1, 2]\nxs[n] = 1  # ERR expected `u32`, found `i32`",
        "xs = [1, 2]\nxs[1.0] = 1  # ERR expected `u32`",
        "xs = [1, 2]\nxs[0, 1] = 1  # ERR this array has fewer dimensions",
        "xs = []  # ERR an array holds at least one element",
        "xs = [1, True]  # ERR expected `i64`, found `bool`",
        "xs = [None]  # ERR an array cannot hold `None`",
        "xs: Pair = [1, 2, 3]  # ERR this has to have 2 elements, and has 3",
        "xs: Pair = [1] * 3  # ERR this has to have 2 elements, and has 3",
        "xs: Pair = [1, 2.5]  # ERR expected `i32`, found `f64`",
        "xs = [1] * n  # ERR how often is a constant `u32`, and at least 1",
        "xs = [1] * 0  # ERR how often is a constant `u32`, and at least 1",
        "xs = [1, 2] * 2  # ERR write one value to repeat, as in `[0] * 8`",
        "xs = [Box(1)] * 2  # ERR a `Box` is not Copy, so it cannot be repeated",
        "xs: Array[i32]  # ERR an array needs a length, as in `Array[f64, Literal[3]]`",
        "xs: Array[i32, 3] = [1, 2, 3]  # ERR a length is written as `Literal[3]`, and is at least 1",
        "xs: Array[i32, Literal[0]] = [1]  # ERR a length is written as `Literal[3]`, and is at least 1",
        "return i32(len(n))  # ERR a `i32` has no length",
        "h = holder()\nb = h.boxes[0]  # ERR cannot move out of a borrow; write `copy(..)`",
        "h = holder()\ni = u32(n)\nreturn take(h.boxes[i])  # ERR cannot move out of a borrow; write `copy(..)`",
        "h = holder()\ni = u32(n)\nb = borrow_mut(h.boxes[i])\nh.boxes[0].n = 1  # ERR `b` still borrows `h.boxes[..]`\nreturn b.n",
        "for i in range(1.5):  # ERR `range` counts in integers, not in a `f64`\n    pass",
        "for i in range():  # ERR write `range(end)`, `range(start, end)`\n    pass",
        "for i in range(n, u8(3)):  # ERR expected `i32`, found `u8`\n    pass",
        "for i in n:  # ERR a `for` cannot go through a `i32`\n    pass",
        "for i, j in range(3):  # ERR a `i64` does not unpack into 2 parts\n    pass",
        "for i in enumerate([1]):  # ERR write `for i, x in enumerate(..)`\n    pass",
        "x = range(3)  # ERR `range` only works as in `for i in range(..)`",
        "xs = [1, 2]\nfor x in xs:\n    xs[0] = 5  # ERR `xs` is already borrowed",
        "xs = [1, 2]\nfor x in xs:\n    xs = [3, 4]  # ERR `xs` is already borrowed",
        "h = holder()\nfor x in h.counts:\n    h.next()  # ERR `h.counts` is already borrowed",
        "h = holder()\nfor b in h.boxes:\n    b.n = 1  # ERR `b` is a read-only borrow of an element; change it by its index",
        "h = holder()\nfor b in h.boxes:\n    take(b)  # ERR cannot move out of a borrow",
        "h = holder()\nfor b in h.boxes:\n    b = Box(1)  # ERR `b` stands for an element of a `for`; use a new name",
        "for row in [[1, 2], [3, 4]]:\n    row[0] = 1  # ERR `row` is a copy that a `case` or a `for` made",
        "for i in range(n):\n    x = i\nreturn x  # ERR `x` may not have a value",
        "for i in range(n):\n    pass\nreturn i  # ERR `i` may not have a value",
        "b = Box(1)\nfor i in range(n):\n    take(b)  # ERR `b`",
        "xs: Pair | None = [1, 2]\nif xs is not None:\n    for x in xs:\n        xs = None  # ERR `xs` is already borrowed",
    ] {
        let last = if body.contains("return") {
            ""
        } else {
            "\n    return 0"
        };
        let body = body.replace('\n', "\n    ");
        let source = format!("def f(n: i32) -> i32:\n    {body}{last}\n");
        wrong += usize::from(!is_marked_right(HEAD, &source));
    }
    assert_eq!(wrong, 0);
}

/// A size that does not fit a `u32` is an error, and never wraps.
#[test]
fn what_is_too_large_is_refused() {
    for body in [
        "xs = [0] * 4000000000\n    return xs[0]",
        "xs = [[0] * 60000] * 60000\n    return xs[59999, 59999]",
        "xs = [[[0] * 60000] * 60000] * 60000\n    return xs[59999][59999][u32(n)]",
    ] {
        let found = errors(&format!("def f(n: i32) -> i64:\n    {body}\n"));
        assert_eq!(found.len(), 1, "{body}: {found:?}");
        assert!(found[0].contains("of stack for its values"), "{found:?}");
    }
}
