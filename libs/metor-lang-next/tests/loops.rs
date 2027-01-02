//! `while`, and `for` through a `range`, a `zip`, or an `enumerate`.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@dataclass
class Box:
    n: i32

@dataclass
class Evens(Seq[i32]):
    evens: Array[i32, Literal[3]]

    def __len__(self) -> u32:
        return 3

    def __getitem__(self, i: u32) -> ref[i32]:
        return self.evens[i]

def take(b: Box) -> i32:
    return b.n

def noted(n: i32) -> i32:
    return n

def note(log: mut[i32], n: i32) -> i32:
    log = log * 10 + n
    return n

";

/// Runs each body as a function of 8, whose result is `out` unless it returns.
fn run(cases: &[(&str, i64)]) {
    let mut source = HEAD.to_string();
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source +=
            &format!("def f{i}(n: i32) -> i32:\n    out: i32 = 0\n    {body}\n    return out\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[8]), *want, "{body}");
    }
}

/// CPython gave these results.
#[test]
fn loops_run_as_in_python() {
    run(&[
        ("for i in range(0, n, 3):\n    out = out * 10 + i", 36),
        (
            "for i in range(n, 0, -1):\n    out = out * 10 + i",
            87654321,
        ),
        ("for i in range(n, -1, -4):\n    out = out * 10 + i", 840),
        (
            "for i in range(5, 5, -2):\n    out = 9\nfor i in range(5, 9, -2):\n    out = 9\nfor i in range(9, 5, 2):\n    out = 9",
            0,
        ),
        (
            "for i in range(9, 0, -2):\n    if i == 5:\n        continue\n    if i == 1:\n        break\n    out = out * 10 + i",
            973,
        ),
        ("for i in range(1, n, 1000):\n    out = out * 10 + i", 1),
        (
            "for i in range(noted(4), noted(1), -1):\n    out = out * 10 + i",
            432,
        ),
        (
            "for x, y in zip([1, 2, 3], [4, 5]):\n    out = out * 100 + x * 10 + y",
            1425,
        ),
        (
            "for x, y in zip([4, 5], [1, 2, 3]):\n    out = out * 100 + x * 10 + y",
            4152,
        ),
        (
            "for x, y, z in zip([1, 2, 3], [4, 5, 6], [7, 8]):\n    out = out * 10 + x * y - z",
            -28,
        ),
        (
            "for i, (x, y) in enumerate(zip([1, 2, 3], [4, 5, 6])):\n    out += i32(i) * x * y",
            46,
        ),
        (
            "for (a, b), c in zip([(1, 2), (3, 4)], [n, 5]):\n    if a == 1:\n        continue\n    out = out * 10 + a * b + c",
            17,
        ),
        (
            "for i in range(n):\n    if i == 3:\n        break\nelse:\n    out = 1\nout += 10",
            10,
        ),
        (
            "for i in range(n):\n    if i == 30:\n        break\nelse:\n    out = 1\nout += 10",
            11,
        ),
        ("for i in range(0):\n    break\nelse:\n    out = 7", 7),
        (
            "i = 0\nwhile i < n:\n    i += 1\n    if i == 4:\n        continue\n    out = out * 10 + i\nelse:\n    out = -out",
            -1235678,
        ),
        (
            "while True:\n    out += 1\n    if out > n:\n        break\nelse:\n    out = 99",
            9,
        ),
        (
            "for i in range(4):\n    for j in range(4):\n        if j == 2 + i:\n            break\n        out += 1\n    else:\n        out += 100\n        if i == 2:\n            break\n        continue\n    out += 1000\nelse:\n    out = -1",
            2109,
        ),
        (
            "for i in range(5):\n    for j in range(2):\n        out += 1\n    else:\n        for k in range(3):\n            out += 10\n        else:\n            if i < 2:\n                continue\n            break\n    out += 1000\nelse:\n    out = -1",
            96,
        ),
        (
            "for i in range(3):\n    while i < 9:\n        i += 5\n    else:\n        if i == 11:\n            out += 1\n            continue\n    out = out * 10 + i",
            122,
        ),
        (
            "for x in [1, 2, 3]:\n    if x == 2:\n        return x\nelse:\n    return 5",
            2,
        ),
        (
            "for i in range(n):\n    if i == 50:\n        return 4\nelse:\n    return 5",
            5,
        ),
        // A `break` that is in a loop of its own, in an `else`.
        (
            "for i in range(3):\n    for j in range(2):\n        out += 1\n    else:\n        for k in range(9):\n            if k == 1:\n                continue\n            if k == 3:\n                break\n            out += 10\n    out += 1000",
            3066,
        ),
    ]);
}

#[test]
fn what_python_does_not_have() {
    run(&[
        // The next one would not fit, so that is the end.
        (
            "for i in range(u8(0), 250, 100):\n    out = out * 10 + i32(i)",
            1200,
        ),
        ("for i in range(u8(250), 3, -100):\n    out += i32(i)", 450),
        (
            "for i in range(i8(-100), 120, 100):\n    out = out * 10 + i32(i)",
            -9900,
        ),
        (
            "for i in range(i8(100), -120, -100):\n    out = out * 10 + i32(i)",
            9900,
        ),
        ("for i in range(i8(-128), 127, 127):\n    out += 1", 3),
        (
            "for i in range(u32(3), 0, -1):\n    out = out * 10 + i32(i)",
            321,
        ),
        // From left to right.
        (
            "log: i32 = 0\nfor i in range(note(log, 1), note(log, 4)):\n    out += i\nout += log * 100",
            1406,
        ),
        (
            "for x, y in zip(Evens([0, 2, 4]), [1, 2, 3, 4]):\n    out = out * 10 + x * y",
            52,
        ),
        (
            "bs = [Box(1), Box(n)]\nfor i, (b, x) in enumerate(zip(bs, [3, 4])):\n    out += b.n * x + i32(i)",
            36,
        ),
        (
            "xs = [1, 2, 3]\nfor a, b in zip(xs, xs):\n    out += a * b",
            14,
        ),
        (
            "xs = [1, 2, 3, 4]\nfor a, b in zip(xs[1:], xs[:-1]):\n    out = out * 10 + a * b",
            272,
        ),
        // Only one of the two takes it.
        (
            "b = Box(n)\nfor i in range(3):\n    if i == n:\n        out = take(b)\n        break\nelse:\n    out = take(b) + 1",
            9,
        ),
        (
            "for i in range(3):\n    if i == 1:\n        x = i32(i)\n        break\nelse:\n    x = 7\nout = x",
            1,
        ),
    ]);
}

#[test]
fn wrong_loops_are_refused() {
    let cases = [
        "for i in range(0, 9, 0):  # ERR a step is a number other than 0, as in `2` or `-1`\n    pass",
        "for i in range(0, 9, n):  # ERR a step is a number other than 0, as in `2` or `-1`\n    pass",
        "for i in range(0, 9, 1.5):  # ERR a step is a number other than 0, as in `2` or `-1`\n    pass",
        "for i in range(u8(0), 9, 256):  # ERR 256 does not fit `u8`\n    pass",
        "for i in range(u8(9), 0, -256):  # ERR 256 does not fit `u8`\n    pass",
        "for i in range(u32(9), -1, -1):  # ERR -1 does not fit `u32`\n    pass",
        "for i in range(0, 9, step=2):  # ERR write `range(end)`, `range(start, end)`, or `range(start, end, 2)`\n    pass",
        "for x in zip([1], [2]):  # ERR this `zip` needs 2 names, as in `x, y`\n    pass",
        "for x, y, z in zip([1], [2]):  # ERR this `zip` needs 2 names, as in `x, y`\n    pass",
        "for x in zip([1]):  # ERR `zip` takes two or more to go through\n    pass",
        "for x, y in zip([1], n):  # ERR a `for` cannot go through a `i32`\n    pass",
        "for x, y in zip([1], range(3)):  # ERR `range` only works as in `for i in range(..)`\n    pass",
        "x = zip([1], [2])  # ERR `zip` only works as in `for i in zip(..)`",
        "xs = [1, 2]\nfor x, y in zip([1, 2], xs):\n    xs[0] = 3  # ERR `xs` is already borrowed",
        // What goes through it is over in the `else`.
        "xs = [1, 2]\nfor x in xs:\n    pass\nelse:\n    xs[0] = 3",
        "for i in range(3):\n    pass\nelse:\n    break  # ERR not inside a loop",
        "for i in range(3):\n    x = 1\nelse:\n    return i32(x)  # ERR `x` may not have a value",
        "for i in range(3):\n    if i == n:\n        break\nelse:\n    x = 1\nreturn x  # ERR `x` may not have a value",
        "b = Box(1)\nfor i in range(3):\n    if i == n:\n        take(b)\n        break\nelse:\n    pass\ntake(b)  # ERR `take` took ownership of `b`",
        "m: Box | None = Box(1)\nwhile m is not None:\n    m = None\nelse:\n    return m.n  # ERR this is a `Box | None`",
        "m: Box | None = None\nwhile m is None:\n    m = Box(1)\nelse:\n    return m.n",
        "m: Box | None = Box(1)\nfor i in range(3):\n    if i == n:\n        m = None\n        break\nelse:\n    m = Box(2)\nreturn m.n  # ERR this is a `Box | None`",
        // This ends the loop around it, so it takes `b` only once.
        "b = Box(1)\nfor i in range(3):\n    for j in range(3):\n        pass\n    else:\n        take(b)\n        break",
        // Each round has its own `b`.
        "for i in range(3):\n    b = Box(1)\n    for j in range(3):\n        pass\n    else:\n        take(b)\n        continue",
        "b = Box(1)\nfor i in range(3):\n    for j in range(3):\n        pass\n    else:\n        take(b)  # ERR `b`\n        continue",
        "for i in n:  # ERR a `for` cannot go through a `i32`\n    pass\nelse:\n    x: i32 = 1.5  # ERR expected `i32`, found `f64`",
    ];
    let mut wrong = 0;
    for body in cases {
        let body = body.replace('\n', "\n    ");
        let source = format!("def f(n: i32) -> i32:\n    {body}\n    return 0\n");
        wrong += usize::from(!is_marked_right(HEAD, &source));
    }
    assert_eq!(wrong, 0);
}
