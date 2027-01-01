//! Signals, which are functions that remember.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
type V3 = Array[f64, Literal[3]]

@dataclass
class Imu:
    rate: V3
    ok: bool

    def fast(self) -> bool:
        return self.rate[0] > 1.0

@dataclass
class Health:
    faults: u32
    jump: i64

# Adds up all that it gets.
def total(x: Signal[i64]) -> Signal[i64]:
    y = keep(0)
    y += x
    return y

def scaled(x: Signal[i64], by: i64 = 2, *, offset: i64 = 0) -> Signal[i64]:
    y = keep(by * 100 + offset)
    y += x * by
    return y

def delta(x: Signal[i64]) -> Signal[i64]:
    last: i64 | None = keep(None)
    change = 0 if last is None else x - last
    last = x
    return change

def edge(x: Signal[bool]) -> Signal[bool]:
    before = keep(False)
    is_new = x and not before
    before = x
    return is_new

def held_for(x: Signal[bool], time: i64, now: Signal[i64]) -> Signal[bool]:
    since: i64 | None = keep(None)
    if not x:
        since = None
        return False
    if since is None:
        since = now
    return now - since >= time

def smooth(x: Signal[f64], gain: f64) -> Signal[f64]:
    y = keep(0.0)
    y += gain * (x - y)
    return y

def rate(angle: Signal[f64], gain: f64) -> Signal[f64]:
    d = smooth(angle, 1.0)
    return smooth(d, gain) + smooth(d, 2.0 * gain)

def held[T: Copy](x: Signal[T], start: T, open: Signal[bool]) -> Signal[T]:
    y = keep(start)
    if open:
        y = x
    return y

def window(x: Signal[i64]) -> Signal[i64]:
    all: Array[i64, Literal[4]] = keep([0] * 4)
    at: u32 = keep(0)
    all[at] = x
    at = (at + 1) % 4
    n = 0
    for x2 in all:
        n = n * 10 + x2
    return n

def mapped(x: Signal[i64], f: Fn[[i64], i64]) -> Signal[i64]:
    return total(f(x))

def triple(x: i64) -> i64:
    return x * 3

def report(imu: Signal[Imu], limit: f64) -> Signal[Health | None]:
    faults: u32 = keep(0)
    began = edge(imu.rate[0] * imu.rate[0] > limit * limit)
    n = total(1)
    if began:
        faults += 1
        return Health(faults, n)
    return None

# This is known at the start.
def either(x: Signal[i64], by: i64 | None) -> Signal[i64]:
    y = keep(7 if by is None else by)
    if by is not None:
        y += by + scaled(x, 1)
    return y + scaled(x, 1 if by is None else by)

# None of its names have to do with those of a class.
def odd(x: Signal[i64], n: i64, /, by: Signal[i64]) -> Signal[i64]:
    init = keep(n)
    init += by * x
    for i in range(x):
        init += n
    return init + total(by) + total(x)

# What a branch keeps is there from the start.
def late(x: Signal[i64]) -> Signal[i64]:
    if x > 0:
        y = keep(100)
        y += x
        return y
    return 0

# This is a recursion like any other, because it keeps nothing of it.
def down(x: Signal[i64]) -> Signal[i64]:
    if x <= 0:
        return 0
    s = start(down)
    return s(x - 1) + x

def feed_all(x: Signal[i64], by: i64) -> Signal[None]:
    y = keep(by)
    y += x

# Keeps a class, and changes it.
def turns(x: Signal[Imu]) -> Signal[f64]:
    all: FixedList[Imu, Literal[2]] = keep(FixedList())
    best: Imu | None = keep(None)
    all.append(copy(x))
    if best is None:
        best = copy(x)
    if best.fast():
        return -1.0
    best.rate[1] += x.rate[0]
    match best:
        case Imu(rate=r):
            return r[1] * f64(len(all)) + r[2]

def line(x: Signal[i64], name: i64) -> Signal[i64]:
    all: FixedStr[Literal[9]] = keep(f\"{name}:\")
    all += f\"{x}\"
    return i64(len(all.as_str()))

def constant() -> Signal[i64]:
    return total(1) * 10 + total(2)

";

/// Each body, and what it returns.
#[test]
fn a_signal_remembers() {
    for (body, expected) in [
        ("s = start(total)\n    s(1)\n    s(2)\n    return s(4)", 7),
        // Each has its own.
        (
            "s = start(total)\n    t = start(total)\n    s(1)\n    t(20)\n    return s(2) + t(30)",
            53,
        ),
        (
            "s = start(total)\n    s(5)\n    s = start(total)\n    return s(1)",
            1,
        ),
        (
            "s = start(total)\n    s(5)\n    t = copy(s)\n    s(1)\n    return t(10) * 100 + s(10)",
            1516,
        ),
        // What is fixed can be given by position, by name, or not.
        ("s = start(scaled)\n    s(1)\n    return s(1)", 204),
        ("s = start(line, 25)\n    return s(10) * 10 + s(7)", 56),
        ("s = start(scaled, 3)\n    return s(1)", 303),
        ("s = start(scaled, offset=7, by=1)\n    return s(x=1)", 108),
        (
            "s = start(delta)\n    a = s(5)\n    return a * 100 + s(8) * 10 + s(9)",
            31,
        ),
        (
            "s = start(edge)\n    n = 0\n    for x in [True, True, False, True]:\n        n = n * 10 + (1 if s(x) else 0)\n    return n",
            1001,
        ),
        (
            "s = start(held_for, 2)\n    n = 0\n    for i in range(7):\n        n = n * 10 + (1 if s(i != 3, now=i64(i)) else 0)\n    return n",
            10001,
        ),
        (
            "s = start(window)\n    for i in range(5):\n        s(i64(i))\n    return s(5)",
            4523,
        ),
        ("s = start(mapped, triple)\n    s(1)\n    return s(2)", 9),
        ("s = start(constant)\n    s()\n    return s()", 24),
        // A type parameter can come from what is fixed.
        (
            "s = start(held, 3)\n    a = s(4, open=False)\n    return a * 100 + s(5, True) * 10 + s(6, False)",
            355,
        ),
        (
            "s = start(held[Array[i64, Literal[2]]], [1, 2])\n    a = s([3, 4], False)\n    b = s([5, 6], True)\n    return a[0] * 10 + b[1]",
            16,
        ),
        (
            "s = start(report, 0.5)\n    s(Imu([1.0, 0.0, 0.0], True))\n    s(Imu([0.0, 0.0, 0.0], True))\n    h = s(Imu([-1.0, 0.0, 0.0], True))\n    if h is None:\n        return -1\n    return i64(h.faults) * 10 + h.jump",
            23,
        ),
        // In a class, and lent.
        (
            "p = Pair(start(total), start(scaled, 1))\n    feed(p.a, 5)\n    p.a(1)\n    return p.a(1) * 1000 + p.b(1)",
            12101,
        ),
        (
            "all = [start(scaled, 1), start(scaled, 2)]\n    for i in range(2):\n        s = borrow_mut(all[i])\n        s(1)\n    return all[0](1) * 1000 + all[1](1)",
            102204,
        ),
        (
            "s = start(odd, 2)\n    s(1, by=5)\n    return s(7, by=6)",
            84,
        ),
        ("s = start(either, None)\n    return s(3)", 110),
        ("s = start(either, 2)\n    return s(3)", 2 + 2 + 103 + 206),
        ("s = start(late)\n    s(3)\n    s(-1)\n    return s(4)", 107),
        (
            "s = start(turns)\n    s(Imu([1.0, 2.0, 3.0], True))\n    return i64(s(Imu([4.0, 0.0, 0.0], True)))",
            17,
        ),
        ("s = start(down)\n    return s(4)", 10),
        ("s = start(feed_all, 1)\n    s(4)\n    return 5", 5),
        // The same as by hand.
        (
            "s = start(rate, 0.1)\n    a = 0.0\n    b = 0.0\n    for i in range(9):\n        x = f64(i)\n        a += 0.1 * (x - a)\n        b += 0.2 * (x - b)\n        if s(x) != a + b:\n            return 0\n    return 1",
            1,
        ),
    ] {
        let source = format!(
            "{HEAD}@dataclass\nclass Pair:\n    a: Started[total]\n    b: Started[scaled]\n\n\
             def feed(s: mut[Started[total]], x: i64) -> None:\n    s(x)\n    s(x)\n\n\
             def test() -> i64:\n    {body}\n"
        );
        let mut program = Program::new(&source);
        assert_eq!(program.int("test", &[]), expected, "{body}");
    }
}

/// One that is not reached does not take a step.
#[test]
fn a_branch_that_is_not_taken_takes_no_step() {
    for (body, expected) in [
        ("return total(1) if c else 0", 3),
        ("if c:\n        return total(1)\n    return 0", 3),
        (
            "is_big = c and total(1) > 2\n    return 1 if is_big else 0",
            1,
        ),
        (
            "if not c:\n        return 0\n    n = total(1)\n    return n",
            3,
        ),
        // This always takes one.
        ("n = total(1)\n    return n if c else 0", 5),
    ] {
        let source = format!(
            "{HEAD}def some(c: Signal[bool]) -> Signal[i64]:\n    {body}\n\n\
             def test() -> i64:\n    s = start(some)\n    n = 0\n    \
             for c in [True, False, True, False, True]:\n        n = s(c)\n    return n\n"
        );
        let mut program = Program::new(&source);
        assert_eq!(program.int("test", &[]), expected, "{body}");
    }
}

/// A host can hold one, since a function that is exported can take it.
#[test]
fn a_host_can_hold_one() {
    let source = format!(
        "{HEAD}@export\ndef step(s: mut[Started[rate]], x: f64) -> f64:\n    return s(x)\n"
    );
    let mut compiler = metor_lang_next::Compiler::default();
    compiler.set_file("test", source);
    let module = compiler.compile().expect("nothing is wrong");
    let bytes = String::from_utf8_lossy(&module.wasm).into_owned();
    assert!(bytes.contains("rate_init"));
}

#[test]
fn mistakes_are_refused() {
    let mut wrong = 0;
    for source in [
        // Outside of one.
        "def f(x: i64) -> i64:\n    return total(x)  # ERR `total` remembers something from call to call, so start it first, as in `x = start(total, ..)`",
        "def f() -> None:\n    y = keep(0)  # ERR only a function that returns a `Signal` can `keep` something",
        "def f() -> None:\n    s = total  # ERR a signal is no value; `start(total, ..)` makes one",
        "def f() -> None:\n    s = start(triple)  # ERR `start` takes the name of a signal first",
        "def f() -> None:\n    s = start()  # ERR `start` takes the name of a signal first",
        "def f() -> None:\n    s = start(smooth)  # ERR `gain` is missing",
        "def f() -> None:\n    s = start(smooth, 1.0, 2.0)  # ERR too many arguments",
        "def f() -> None:\n    s = start(smooth, x=1.0, gain=1.0)  # ERR there is no `x`",
        "def f(s: mut[Started[smooth]]) -> f64:\n    return s(1.0, gain=2.0)  # ERR there is no `gain`",
        "def f(s: mut[Started[smooth]]) -> f64:\n    return s()  # ERR `x` is missing",
        "def f(s: mut[Started[smooth]]) -> f64:\n    return s.y  # ERR `Started[smooth]` has no `y`",
        "def f(s: ref[Started[smooth]]) -> f64:\n    return s(1.0)  # ERR `s` is a read-only borrow",
        "def f(s: mut[Started[smooth]]) -> f64:\n    return s + 1.0  # ERR `+` does not work",
        "def f() -> f64:\n    s = start(smooth, 0.1)\n    t = s\n    return s(1.0)  # ERR `s` was moved",
        "def f(s: smooth) -> None:  # ERR `smooth` is not a type\n    pass",
        "def f(s: mut[Started[held]]) -> None:  # ERR `held` needs types, as in `Started[held[T]]`\n    pass",
        "def f(s: mut[Started[triple]]) -> None:  # ERR this names a signal, as in `Started[rate]`\n    pass",
        "def f(x: Signal[f64]) -> f64:  # ERR only a function at the top level can have a `Signal`, and it has to return one\n    return x",
        "class A:\n    x: Signal[f64]  # ERR only a function at the top level can have a `Signal`",
        "class A:\n    n: i64\n    def f(self, x: i64) -> Signal[i64]:  # ERR only a function at the top level can have a `Signal`\n        return x",
        // What is fixed.
        "def f(x: Signal[f64]) -> Signal[f64]:\n    return smooth(x, x)  # ERR `x` is not known when this signal starts",
        "def f(x: Signal[f64], g: f64) -> Signal[f64]:\n    h = g * 2.0\n    return smooth(x, h)  # ERR `h` is not known when this signal starts",
        "def f(x: Signal[f64], g: f64) -> Signal[f64]:\n    h = keep(g)\n    return smooth(x, h)  # ERR `h` is not known when this signal starts",
        "def f(x: Signal[f64]) -> Signal[f64]:\n    return smooth(x, smooth(x, 1.0))  # ERR `smooth` is not known when this signal starts",
        "def f(x: Signal[f64]) -> Signal[f64]:\n    y = keep(x)  # ERR `x` is not known when this signal starts\n    return y",
        "def f(x: Signal[f64], g: f64) -> Signal[f64]:\n    g = 2.0  # ERR `g` is fixed when this signal starts\n    return x",
        "def f(x: Signal[f64], g: f64) -> Signal[f64]:\n    g += 2.0  # ERR `g` is fixed when this signal starts\n    return x",
        "def f(x: Signal[f64], v: V3) -> Signal[f64]:\n    v[0] = 2.0  # ERR `v` is fixed when this signal starts\n    return x",
        "def f(x: Signal[f64], v: V3) -> Signal[f64]:\n    w = borrow_mut(v)  # ERR `v` is fixed when this signal starts\n    return x",
        "def f(x: Signal[f64], i: ref[Imu]) -> Signal[f64]:  # ERR this is fixed when the signal starts, and then its own\n    return x",
        "def f(x: Signal[f64], i: Imu) -> Signal[Imu]:\n    return i  # ERR cannot move out of a borrow",
        "def f(x: Signal[f64], g: mut[FnMut[[f64], f64]]) -> Signal[f64]:  # ERR leave out the `ref` or `mut`\n    return x",
        // A step can check what is fixed, but the start is before that.
        "def f(x: Signal[f64], g: f64 | None) -> Signal[f64]:\n    if g is not None:\n        return smooth(x, g)  # ERR `g` can be `None` when this signal starts\n    return 0.0",
        "def f(x: Signal[f64], g: f64 | None) -> Signal[f64]:\n    if g is None:\n        return 0.0\n    y = keep(g * 2.0)  # ERR `g` can be `None` when this signal starts\n    return y",
        "def f(x: Signal[f64], g: f64 | None) -> Signal[f64]:\n    return 0.0 if g is None else smooth(x, g)  # ERR `g` can be `None` when this signal starts",
        // What an input is.
        "def f(i: Signal[Imu]) -> Signal[f64]:\n    i.ok = False  # ERR `i` is a read-only borrow\n    return 1.0",
        "def f(x: Signal[f64] = 1.0) -> Signal[f64]:  # ERR a `Signal` cannot have a default\n    return x",
        "def f(x: Signal[Signal[f64]]) -> Signal[f64]:  # ERR only a function at the top level can have a `Signal`\n    return 1.0",
        // `keep`.
        "def f(x: Signal[f64]) -> Signal[f64]:\n    return keep(1.0)  # ERR `keep` only works as in `name = keep(x)`",
        "def f(x: Signal[f64]) -> Signal[f64]:\n    y = 1.0\n    y = keep(1.0)  # ERR `y` stands for something else already\n    return y",
        "def f(x: Signal[f64]) -> Signal[f64]:\n    y = keep(1.0)\n    y = keep(1.0)  # ERR `y` stands for something else already\n    return y",
        "def f(x: Signal[f64]) -> Signal[f64]:\n    y = keep(None)  # ERR `y` needs a type\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    y = keep(1)\n    for y in range(3):  # ERR `y` stands for something else already\n        pass\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    y: u32 = keep(-1)  # ERR -1 does not fit `u32`\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    y: u32 = keep(1)\n    y = x  # ERR expected `u32`, found `i64`\n    return x",
        // Loops.
        "def f(x: Signal[i64]) -> Signal[i64]:\n    for i in range(3):\n        total(x)  # ERR a signal cannot remember something for each round of a loop yet\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    while total(x) < 3:  # ERR a signal cannot remember something for each round of a loop yet\n        pass\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    for i in range(3):\n        y = keep(0)  # ERR a signal cannot remember something for each round of a loop yet\n        y += 1\n    return x",
        // There would be no end to it.
        "def f(x: Signal[i64]) -> Signal[i64]:  # ERR `f` calls itself, so there would be no end to what it remembers\n    return f(x) if x > 0 else 0",
        // A borrow that it keeps would outlive what it is of.
        "def f(x: Signal[Slice[f64]], first: Slice[f64]) -> Signal[f64]:  # ERR a signal cannot keep a `Slice[f64]`\n    return x[0]",
        "def f(x: Signal[str]) -> Signal[str]:\n    y = keep(\"\")  # ERR a signal cannot keep a `str`\n    y = x\n    return y",
        "def f(x: Signal[Slice[i64]], no: Signal[bool]) -> Signal[i64]:\n    y = held([1][:], [1][:], no)  # ERR a signal cannot keep a `Started[held[Slice[i64]]]`\n    return y[0]",
        "def f(x: Signal[i64], n: mut[i64]) -> Signal[i64]:  # ERR leave out the `ref` or `mut`\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:  # ERR `f` calls itself\n    return g(x)\n\ndef g(x: Signal[i64]) -> Signal[i64]:  # ERR `g` calls itself\n    return f(x)",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    return self.y  # ERR nothing is named `self`",
        "def f(x: Signal[i64], *args: i64) -> Signal[i64]:  # ERR `*args` and\n    return x",
        "def f(x) -> Signal[i64]:  # ERR `x` needs a type\n    return 1",
        "def f(x: Signal[i64], self: Signal[i64]) -> Signal[i64]:  # ERR `self` is declared twice\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:  # ERR not every path returns a `i64`\n    y = keep(0)",
        "def f(x: Signal[Imu], i: Imu) -> Signal[i64]:\n    y = keep(i)  # ERR cannot move out of a borrow\n    return 1",
        "def f(x: Signal[Imu]) -> Signal[i64]:\n    y = keep(Imu([0.0, 0.0, 0.0], True))\n    y = x  # ERR cannot move out of a borrow\n    return 1",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    y: FixedStr[Literal[9]] = keep(f\"{x}\")  # ERR `x` is not known when this signal starts\n    return x",
        // A step cannot return what the next one changes, and then be called again.
        "def f(x: Signal[i64]) -> Signal[Slice[i64]]:\n    y = keep([0, 0])\n    y[0] += x\n    return y[:]\n\ndef g() -> i64:\n    s = start(f)\n    a = s(1)\n    b = s(2)  # ERR `a` still borrows `s`\n    return a[0] + b[0]",
        "@export  # ERR a signal has no decorators\ndef f(x: Signal[i64]) -> Signal[i64]:\n    return x",
        "def f(x: Signal[i64]) -> Signal[i64]:\n    y: str = x  # ERR expected `str`, found `i64`\n    return x",
    ] {
        wrong += usize::from(!is_marked_right(HEAD, source));
    }
    assert_eq!(wrong, 0);
}
