//! What programs do, and which are refused.

mod common;

use common::{Host, Running, Step, compile, errors, sample};
use wasmi::Val;

fn run(source: &str) -> Host {
    compile(&[("test", source)], "test")
}

/// Runs only WASM, for what happens before the backends part.
fn run_wasm(source: &str) -> Host {
    let mut compiler = metor_lang::Compiler::default();
    compiler.set_file("test", common::exported(source));
    let module = compiler.compile("test").expect("no errors");
    Host::new(module.wasm, module.manifest.clone())
}

fn trap(result: Result<Option<Val>, String>) -> bool {
    result.is_err()
}

/// How a test passes integers of one width.
trait Int: Copy + Into<i128> + TryFrom<i128> {
    /// Keeps the low bits.
    fn wrap(value: i128) -> i128;
    fn from_floats(narrow: f32, wide: f64) -> [i128; 2];

    const NAME: &str;
    const WIDE: bool;
    const EDGES: &[i128];

    fn val(self) -> Val {
        let value: i128 = self.into();
        if Self::WIDE {
            Val::I64(value as i64)
        } else {
            Val::I32(value as i32)
        }
    }

    /// Reads a result, whose narrow integers must arrive extended.
    fn read(val: Val) -> i128 {
        let raw = match val {
            Val::I32(x) if Self::NAME.starts_with('u') => i128::from(x as u32),
            Val::I32(x) => x.into(),
            Val::I64(x) if Self::NAME.starts_with('u') => i128::from(x as u64),
            Val::I64(x) => x.into(),
            other => panic!("not an integer: {other:?}"),
        };
        assert!(Self::try_from(raw).is_ok(), "{raw} is not a {}", Self::NAME);
        raw
    }
}

macro_rules! ints {
    ($($ty:ident)*) => {$(
        impl Int for $ty {
            fn wrap(value: i128) -> i128 {
                (value as $ty).into()
            }

            fn from_floats(narrow: f32, wide: f64) -> [i128; 2] {
                [(narrow as $ty).into(), (wide as $ty).into()]
            }

            const NAME: &str = stringify!($ty);
            const WIDE: bool = $ty::BITS == 64;
            const EDGES: &[i128] = &[
                $ty::MIN as i128, $ty::MIN as i128 + 1, $ty::MAX as i128 / 2, $ty::MAX as i128 - 1,
                $ty::MAX as i128, 0, 1, 2, 3, 7, 11, -1, -2, -3, -7, 255, 256, 181, 182, 46341,
                65535, 3037000500, 4294967296,
            ];
        }
    )*};
}
ints!(i8 i16 i32 i64 u8 u16 u32 u64);

fn floor_div(a: i128, b: i128) -> i128 {
    a.div_euclid(b) - i128::from(b < 0 && a.rem_euclid(b) != 0)
}

/// Every operator, at every width, over values around the edges, against exact
/// arithmetic reduced to that width.
#[test]
fn integers_wrap() {
    fn check<T: Int>() {
        let ty = T::NAME;
        let mut source = String::new();
        let ops = [
            ("add", "+"),
            ("sub", "-"),
            ("mul", "*"),
            ("div", "//"),
            ("mod", "%"),
            ("shl", "<<"),
            ("shr", ">>"),
        ];
        for (name, op) in ops {
            source += &format!("def {name}(a: {ty}, b: {ty}) -> {ty}:\n    return a {op} b\n");
        }
        source += &format!("def less(a: {ty}, b: {ty}) -> bool:\n    return a < b\n");
        let signed = ty.starts_with('i');
        let bits: i128 = ty[1..].parse().expect("a width");
        source += &format!("def flip(a: {ty}) -> {ty}:\n    return ~a\n");
        if signed {
            source += &format!("def neg(a: {ty}) -> {ty}:\n    return -a\n");
        }
        let mut host = run(&source);
        let edges: Vec<T> = T::EDGES
            .iter()
            .filter_map(|x| T::try_from(*x).ok())
            .collect();
        for a in &edges {
            let (x, a): (i128, _) = ((*a).into(), a.val());
            let flipped = host.call("flip", std::slice::from_ref(&a)).ok().flatten();
            assert_eq!(flipped.map(T::read), Some(T::wrap(!x)), "~{x} as {ty}");
            if signed {
                let result = host.call("neg", std::slice::from_ref(&a)).ok().flatten();
                assert_eq!(result.map(T::read), Some(T::wrap(-x)), "-{x} as {ty}");
            }
            for b in &edges {
                let y: i128 = (*b).into();
                let args = [a.clone(), b.val()];
                let less = host
                    .call("less", &args)
                    .expect("no trap")
                    .and_then(|v| v.i32());
                assert_eq!(less, Some((x < y).into()), "{x} < {y} as {ty}");
                for (name, op) in ops {
                    let exact = match op {
                        "+" => Some(x + y),
                        "-" => Some(x - y),
                        "*" => Some(x.wrapping_mul(y)),
                        "<<" => Some(x << y.rem_euclid(bits)),
                        ">>" => Some(x >> y.rem_euclid(bits)),
                        _ if y == 0 => None,
                        "//" => Some(floor_div(x, y)),
                        _ => Some(x - floor_div(x, y) * y),
                    };
                    let expected = exact.map(T::wrap);
                    let result = host.call(name, &args).ok().flatten().map(T::read);
                    assert_eq!(result, expected, "{x} {op} {y} as {ty}");
                }
            }
        }
    }
    check::<i8>();
    check::<i16>();
    check::<i32>();
    check::<i64>();
    check::<u8>();
    check::<u16>();
    check::<u32>();
    check::<u64>();
}

#[test]
fn conversions_match_rust() {
    fn check<A: Int, B: Int>() {
        let (from, to) = (A::NAME, B::NAME);
        let mut host = run(&format!("def f(x: {from}) -> {to}:\n    return {to}(x)\n"));
        for x in A::EDGES.iter().filter_map(|x| A::try_from(*x).ok()) {
            let result = host.call("f", &[x.val()]).ok().flatten().map(B::read);
            assert_eq!(
                result,
                Some(B::wrap(x.into())),
                "{to}({}: {from})",
                x.into()
            );
        }
    }
    macro_rules! pairs {
        ($($a:ident)*) => { $( pairs!(@ $a: i8 i16 i32 i64 u8 u16 u32 u64); )* };
        (@ $a:ident: $($b:ident)*) => { $( check::<$a, $b>(); )* };
    }
    pairs!(i8 i16 i32 i64 u8 u16 u32 u64);

    fn from_floats<T: Int>() {
        let ty = T::NAME;
        let mut host = run(&format!(
            "def narrow(x: f32) -> {ty}:\n    return {ty}(x)\n\
             def wide(x: f64) -> {ty}:\n    return {ty}(x)\n"
        ));
        let limits = T::EDGES.iter().map(|x| *x as f64);
        let near = limits.flat_map(|x| [x - 1.0, x - 0.5, x, x + 0.5, x + 1.0, -x]);
        let odd = [
            -0.0,
            1e-300,
            1e30,
            -1e30,
            1e300,
            -1e300,
            f64::NAN,
            -f64::NAN,
        ];
        for x in near.chain(odd).chain([f64::INFINITY, f64::NEG_INFINITY]) {
            let args = [Val::F32((x as f32).into()), Val::F64(x.into())];
            let result = [("narrow", 0), ("wide", 1)].map(|(name, i)| {
                let result = host.call(name, std::slice::from_ref(&args[i]));
                T::read(result.expect("no trap").expect("a result"))
            });
            assert_eq!(result, T::from_floats(x as f32, x), "{ty}({x})");
        }
    }
    from_floats::<i8>();
    from_floats::<i16>();
    from_floats::<i32>();
    from_floats::<i64>();
    from_floats::<u8>();
    from_floats::<u16>();
    from_floats::<u32>();
    from_floats::<u64>();

    let mut host = run("def g(x: u64) -> f64:\n    return f64(x)\n");
    let big = host
        .call("g", &[Val::I64(-1)])
        .expect("no trap")
        .and_then(|v| v.f64());
    assert_eq!(f64::from(big.expect("an f64")), u64::MAX as f64);
}

#[test]
fn control_flow() {
    let mut host = run("
def collatz(n: u32) -> u32:
    x = n
    steps: u32 = 0
    while x != 1:
        if x % 2 == 0:
            x //= 2
        else:
            x = 3 * x + 1
        steps += 1
    return steps

def first_odd_square_over(limit: i32) -> i32:
    i: i32 = 0
    while True:
        i += 1
        if i % 2 == 0:
            continue
        if i * i > limit:
            break
    return i * i

def sign(x: f64) -> f64:
    if x > 0.0:
        return 1.0
    elif x < 0.0:
        return -1.0
    else:
        return 0.0

def fib(n: i32) -> i32:
    return n if n < 2 else fib(n - 1) + fib(n - 2)
");
    let mut int = |name: &str, x: i32| {
        host.call(name, &[Val::I32(x)])
            .expect("no trap")
            .and_then(|v| v.i32())
    };
    assert_eq!(int("collatz", 27), Some(111));
    assert_eq!(int("first_odd_square_over", 50), Some(81));
    assert_eq!(int("fib", 15), Some(610));
    assert_eq!(
        [3.0, -2.0, 0.0].map(|x| host.f64("sign", &[x])),
        [1.0, -1.0, 0.0]
    );
}

#[test]
fn values_do_not_alias() {
    let mut host = run("
from dataclasses import dataclass

@derive(Copy)
@dataclass
class Pair:
    a: f64
    b: f64 = 2.0

def swap(x: f64, y: f64) -> f64:
    p = Pair(x, y)
    p = Pair(a=p.b, b=p.a)
    return p.a * 10.0 + p.b

def copied(x: f64) -> f64:
    p = Pair(x)
    q = p
    q.a = 100.0
    return p.a + p.b

def one(x: f64) -> f64:
    return x + 1.0

def nested(x: f64) -> f64:
    p = Pair(one(x), b=one(one(x)))
    return p.a * 10.0 + p.b

def crossed() -> f64:
    v = vec3(1.0, 2.0, 3.0)
    v = cross(v, vec3(4.0, 5.0, 6.0))
    return v[0] * 100.0 + v[1] * 10.0 + v[2]

def recursive(n: i32) -> f64:
    v = vec3(1.0, 1.0, 1.0) * f64(n)
    if n > 0:
        deeper = recursive(n - 1)
        return v[0] + deeper
    return v[0]
");
    assert_eq!(host.f64("swap", &[1.0, 2.0]), 21.0);
    assert_eq!(host.f64("nested", &[1.0]), 23.0);
    assert_eq!(host.f64("copied", &[1.0]), 3.0);
    assert_eq!(host.f64("crossed", &[]), -300.0 + 60.0 - 3.0);
    // metor-expr gets this wrong: each call needs its own `v`.
    let sum = host
        .call("recursive", &[Val::I32(3)])
        .expect("no trap")
        .and_then(|v| v.f64());
    assert_eq!(f64::from(sum.expect("an f64")), 6.0);
    // Too deep a recursion traps, rather than running into other memory.
    // Machine code has a larger stack, or turns this into a loop.
    host.only_wasm();
    assert!(trap(host.call("recursive", &[Val::I32(100_000)])));
}

#[test]
fn optionals() {
    let mut host = run("
def half(x: i32) -> i32 | None:
    if x % 2 == 0:
        return x // 2
    return None

def or_zero(x: i32 | None) -> i32:
    return 0 if x is None else x

def quarter(x: i32) -> i32:
    h = half(x)
    if h is None:
        return -1
    q = half(h)
    if q is None:
        q = 100
    return q

def passed(x: i32) -> i32:
    return or_zero(half(x)) + or_zero(None) + or_zero(7)

def guarded(x: i32) -> bool:
    h = half(x)
    return h is not None and or_zero(h) > 2 and dot(vec3(1.0, 1.0, 1.0) * f64(h), vec3(1.0, 0.0, 0.0)) > 3.5
");
    let mut int = |name: &str, x: i32| {
        host.call(name, &[Val::I32(x)])
            .expect("no trap")
            .and_then(|v| v.i32())
    };
    assert_eq!(
        [12, 6, 5].map(|x| int("quarter", x)),
        [Some(3), Some(100), Some(-1)]
    );
    assert_eq!([12, 5].map(|x| int("passed", x)), [Some(13), Some(7)]);
    assert_eq!(
        [12, 6, 5].map(|x| int("guarded", x)),
        [Some(1), Some(0), Some(0)]
    );
}

/// What is known of a variable still holds inside another test for `None`.
#[test]
fn an_optional_is_there_inside_another_test() {
    let mut host = run("
def kept(xs: Slice[i32], i: usize) -> i32 | None:
    return xs[i] if i < len(xs) else None

@derive(Copy)
@dataclass
class Cell:
    at: usize | None

def f(n: i32) -> i32:
    i: usize | None = usize(n) if n < 2 else None
    cells = [Cell(None), Cell(1)]
    xs: Array[i32, Literal[2]] = [1, 2]
    if i is not None and cells[i].at is not None:
        return 1
    if i is not None and i is not None and kept(xs, i) is None:
        return 2
    cell: Cell | None = cells[1] if n == 2 else None
    if cell is not None and cell.at is not None:
        return 3
    return 0
");
    let found = [0, 1, 2, 3].map(|n| host.call("f", &[Val::I32(n)]).expect("no trap"));
    assert_eq!(
        found.map(|v| v.and_then(|v| v.i32())),
        [0, 1, 3, 0].map(Some)
    );
}

/// An optional can be used as a value only where it cannot be `None`. A
/// mistake here would read memory that nothing set.
#[test]
fn an_optional_is_used_only_where_it_is_there() {
    let body = |lines: &str| format!("def f(x: i32 | None, c: bool) -> i32:\n{lines}\n");
    let present = [
        "    if x is not None:\n        return x\n    return 0",
        "    if x is None:\n        return 0\n    return x",
        "    if x is None or c:\n        return 0\n    return x",
        "    if x is not None and c:\n        return x\n    return 0",
        "    if not (x is None or c):\n        return x\n    return 0",
        "    if not (x is None):\n        return x\n    return 0",
        "    return 0 if x is None else x",
        "    y: i32 | None = 1 if c else 2\n    return y",
        "    y: i32 | None = None\n    y = 1\n    return y",
        "    y: i32 | None = None\n    if c:\n        y = 1\n    else:\n        y = 2\n    return y",
    ];
    for lines in present {
        assert_eq!(common::errors(&body(lines)), [""; 0], "{lines}");
    }
    let absent = [
        "    return x",
        "    if x is None:\n        return x\n    return 0",
        "    if x is not None:\n        return 0\n    return x",
        "    if x is not None or c:\n        return x\n    return 0",
        "    if c or x is not None:\n        return x\n    return 0",
        "    if x is None and c:\n        return 0\n    return x",
        "    if c and x is None:\n        return 0\n    return x",
        "    if not (x is None and c):\n        return x\n    return 0",
        "    if not (x is not None or c):\n        return x\n    return 0",
        "    if not (x is not None):\n        return x\n    return 0",
        "    if x is not None and c:\n        return 0\n    return x",
        "    if x is None or c:\n        return x\n    return 0",
        "    return x if x is None else 0",
        "    if x is not None:\n        pass\n    return x",
        "    y: i32 | None = 1 if c else None\n    return y",
        "    y: i32 | None = None if c else 1\n    return y",
        "    y: i32 | None = (1 if c else 2) if c else None\n    return y",
        "    y: i32 | None = (None if c else 2) if c else 1\n    return y",
        "    y: i32 | None = x if c else 1\n    return y",
        "    y: i32 | None = 1\n    if c:\n        y = None\n    return y",
        "    y: i32 | None = 1\n    while c:\n        y = None\n    return y",
        "    y: i32 | None = 1\n    for i in range(3):\n        k = y + 1\n        y = None\n    return 0",
    ];
    for lines in absent {
        let errors = common::errors(&body(lines));
        assert!(
            errors.iter().any(|e| e.contains("None")),
            "{lines}: {errors:?}"
        );
    }
}

/// Work on the right of `and` happens only if the left is true.
#[test]
fn logic_short_circuits() {
    let mut host = run("
def inverse(x: i32) -> i32:
    return 100 // x

def safe(x: i32) -> bool:
    return x != 0 and inverse(x) > 10

def either(x: i32) -> bool:
    return x == 0 or inverse(x) > 10

def chosen(x: i32) -> i32:
    return inverse(x) if x != 0 else 0

def loops(n: i32) -> i32:
    i = n
    while i != 0 and inverse(i) < 50:
        i -= 1
    return i
");
    let mut int = |name: &str, x: i32| {
        host.call(name, &[Val::I32(x)])
            .expect("no trap")
            .and_then(|v| v.i32())
    };
    assert_eq!(
        [0, 5, 50].map(|x| int("safe", x)),
        [Some(0), Some(1), Some(0)]
    );
    assert_eq!(
        [0, 5, 50].map(|x| int("either", x)),
        [Some(1), Some(1), Some(0)]
    );
    assert_eq!([0, 5].map(|x| int("chosen", x)), [Some(0), Some(20)]);
    assert_eq!([0, 9].map(|x| int("loops", x)), [Some(0), Some(2)]);
}

#[test]
fn indexing_is_checked() {
    let mut host = run("
def pick(i: usize) -> f64:
    v = vec3(1.0, 2.0, 3.0)
    v[i] = v[i] * 10.0
    return v[0] + v[1] + v[2]
");
    let mut pick = |i| {
        host.call("pick", &[Val::I32(i)])
            .ok()
            .flatten()
            .and_then(|v| v.f64())
    };
    assert_eq!(
        [0, 1, 2].map(|i| pick(i).map(f64::from)),
        [Some(15.0), Some(24.0), Some(33.0)]
    );
    assert_eq!([3, -1, i32::MIN].map(|i| pick(i).is_none()), [true; 3]);
}

/// The index is in what is written, so it changes on the way.
#[test]
fn a_place_is_worked_out_once() {
    let mut host = run("
from dataclasses import dataclass
from typing import Literal

@derive(Copy)
@dataclass
class P:
    next: usize
    a: i32
    b: i32

def f() -> i32:
    ps: FixedList[P, Literal[2]] = FixedList()
    ps.append(P(0, 1, 2))
    ps.append(P(0, 3, 4))
    ps[ps[0].next] = P(1, 5, 6)
    return ps[0].a * 1000 + ps[0].b * 100 + ps[1].a * 10 + ps[1].b
");
    let f = host.call("f", &[]).expect("it runs");
    assert_eq!(f.and_then(|f| f.i32()), Some(5634));
}

#[test]
fn an_empty_if_still_checks_its_test() {
    let mut host = run("
def f(i: usize, n: i32) -> i32:
    v = vec3(1.0, 2.0, 3.0)
    if v[i] > 0.0:
        pass
    if 1 // n > 0:
        pass
    else:
        pass
    return 1
");
    let mut f = |i, n| host.call("f", &[Val::I32(i), Val::I32(n)]).is_ok();
    assert_eq!([f(0, 1), f(3, 1), f(0, 0)], [true, false, false]);
}

#[test]
fn constants_and_defaults_cross_files() {
    let settings = "
from dataclasses import dataclass

STEP: f64 = 0.5
BASE = STEP * 4.0
LIMIT: u8 = 250 + 5

@dataclass
class Config:
    gain: f64 = BASE + STEP
    axis: Vec3 = vec3(0.0, BASE, 0.0)

def scale(x: f64, by: f64 = BASE) -> f64:
    return x * by
";
    let test = "
from settings import LIMIT, Config, scale as scaled

STEP: f64 = 1000.0

def f() -> f64:
    c = Config()
    return scaled(c.gain) + c.axis[1] + f64(LIMIT)
";
    let mut host = compile(&[("settings", settings), ("test", test)], "test");
    assert_eq!(host.f64("f", &[]), 2.5 * 2.0 + 2.0 + 255.0);
}

#[test]
fn a_system_keeps_its_state_and_traps_alone() {
    let mut host = run("
class Tick(Frame):
    n: u8

class Count(Frame):
    total: u8
    seen: bool
    ratio: f32

class Counter(State):
    total: u8 = 250
    last: u8 | None = None

@system
def count(state: mut[Counter], now: Timestamp, *, tick: Tick, step: u8 = 1, offset: Vec3 = vec3(0.0, 0.5, 0.0)) -> Count:
    seen = state.last is not None
    state.last = tick.n
    state.total += tick.n * step
    state.total -= 0 // tick.n
    return Count(total=state.total, seen=seen, ratio=f32(offset[1]))

@system
def quiet(now: Timestamp, *, tick: Tick) -> None:
    pass
");
    let counter = Running::new(&mut host, "count");
    let other = Running::new(&mut host, "count");
    let tick = |n: u8| {
        let mut bytes = [0; 16];
        bytes[8] = n;
        bytes
    };
    let count = |now: i64, total: u8, seen: u8| {
        let mut bytes = now.to_le_bytes().to_vec();
        bytes.extend([total, seen, 0, 0]);
        bytes.extend(0.5_f32.to_le_bytes());
        Step::Wrote(bytes)
    };
    assert_eq!(
        counter.step(&mut host, 1, &[Some(&tick(3))]),
        count(1, 253, 0)
    );
    assert_eq!(
        counter.step(&mut host, 2, &[Some(&tick(2))]),
        count(2, 255, 1)
    );
    assert_eq!(counter.step(&mut host, 3, &[Some(&tick(0))]), Step::Trapped);
    // Another instance has its own state, and still runs.
    assert_eq!(
        other.step(&mut host, 4, &[Some(&tick(1))]),
        count(4, 251, 0)
    );

    let quiet = Running::new(&mut host, "quiet");
    assert_eq!(quiet.step(&mut host, 0, &[None]), Step::Waiting);
    assert_eq!(quiet.step(&mut host, 0, &[Some(&tick(1))]), Step::Silent);
}

/// Each program has one error, on the line marked `# ERR`, that mentions the
/// text after the mark.
#[test]
fn bad_programs_are_refused() {
    let cases = [
        "def f(x: f64) -> f64:\n    return x + y  # ERR nothing is named `y`",
        "def f(x: i32) -> i64:\n    return x  # ERR expected `i64`, found `i32`",
        "def f(x: u8, y: u16) -> u16:\n    return x + y  # ERR `+` does not work on `u8` and `u16`",
        "def f() -> u8:\n    return 300  # ERR 300 does not fit `u8`",
        "def f() -> u8:\n    return 200 + 100  # ERR does not fit `u8`",
        "def f(n: int) -> i32:  # ERR `int` exists only at compile time\n    return 0",
        "def f() -> i32:\n    x = 0\n    return x  # ERR expected `i32`, found `i64`",
        "def f() -> None:\n    x = 9223372036854775808  # ERR does not fit `i64`",
        "def f(x: i32) -> i32:\n    return x / 2  # ERR use `//`",
        "def f(x: i32) -> i32:\n    return x // 0  # ERR divides by zero",
        "def f(x: u8) -> u8:\n    return -x  # ERR `-` does not work on `u8`",
        "def f(x: f64) -> None:\n    if x:  # ERR expected `bool`, found `f64`\n        pass",
        "def f(x: f64) -> f64:  # ERR not every path returns\n    if x > 0.0:\n        return x",
        "def f(x: f64) -> f64:\n    if x > 0.0:\n        y = x\n    return y  # ERR `y` may not have a value here",
        "def f(x: f64) -> f64:\n    y = x\n    y = True  # ERR expected `f64`, found `bool`\n    return y",
        "def f(x: f64) -> f64:\n    x = 1.0  # ERR `x` is a parameter\n    return x",
        "def f(x: Vec3 | None) -> f64:\n    return x[0]  # ERR cannot be indexed",
        "def f(x: Vec3) -> f64:\n    return x[3]  # ERR past the end",
        "def f(x: Vec3) -> None:\n    x[0] = 1.0  # ERR `x` is a read-only borrow",
        "def f(x: f64) -> f64:\n    return f(x, x)  # ERR too many arguments",
        "def f(x: f64) -> f64:\n    return f()  # ERR `x` is missing",
        "def f(x: f64) -> f64:\n    return f(z=x, x=x)  # ERR there is no `z`",
        "def f() -> None:\n    break  # ERR not inside a loop",
        "def f(x: bool) -> None:\n    while x:\n        y: i32 | None = 1\n    z = y is None  # ERR `y` may not",
        "class A(Enum):\n    X = 1\n    Y = 1  # ERR two members",
        "class A(Enum):\n    X = 1\ndef f() -> A:\n    return A.Z  # ERR `A` has no `Z`",
        "@dataclass\nclass A:  # ERR contains itself\n    a: A",
        "A: f64 = A + 1.0  # ERR needs its own value",
        "from other import x  # ERR no module is named `other`",
        "def f() -> None:\n    raise ValueError()  # ERR no exceptions",
        "def f(x: u8) -> bool:\n    return 1 < x in b\"ab\"  # ERR do not chain",
        "def f(x: f64) -> f64  # ERR Expected `:`\n    return x",
        "@task  # ERR unknown decorator\ndef f() -> None:\n    pass",
        "class A:\n    def __init__(self) -> None:\n        pass\n    @export  # ERR a method cannot be exported\n    def f(self) -> None:\n        pass",
        "@export\n@export  # ERR exported already\ndef f() -> None:\n    pass",
        "@export(3)  # ERR say what this is\ndef f() -> None:\n    pass",
        "@export\ndef heap_base() -> None:  # ERR reserved export name\n    pass",
        "class S(State):\n    n: f64 = 0.0\n@system\ndef f(state: S, now: Timestamp) -> None:\n    state.n = 1.0  # ERR read-only borrow",
    ];
    for source in cases {
        let lines: Vec<_> = source.lines().enumerate().collect();
        let marked = lines
            .iter()
            .find_map(|(i, l)| Some((i + 1, l.split_once("# ERR")?.1)));
        let (line, text) = marked.expect("a mark");
        let found = errors(source);
        assert_eq!(found.len(), 1, "{source}\n{found:#?}");
        let ok = found[0].contains(text.trim()) && found[0].starts_with(&format!("{line}: "));
        assert!(ok, "{source}\n{found:#?}");
    }
}

/// What compiles must be valid WASM.
fn validate(compiler: &metor_lang::Compiler) {
    if let Ok(module) = compiler.compile("test") {
        let engine = wasmi::Engine::default();
        wasmi::Module::new(&engine, module.wasm).expect("a valid module");
    }
}

/// Source nobody would write must not panic the compiler, or get bad code out
/// of it.
#[test]
fn mangled_source_does_not_panic() {
    let contracts = sample("contracts");
    for name in ["mode", "detumble", "contracts", "ubx", "target", "rejected"] {
        let source = sample(name);
        let mut compiler = metor_lang::Compiler::default();
        compiler.set_file("contracts", &*contracts);
        for at in (0..source.len())
            .filter(|at| source.is_char_boundary(*at))
            .step_by(7)
        {
            compiler.set_file("test", &source[..at]);
            validate(&compiler);
            let rest = &source[at..];
            let next = rest.char_indices().nth(5).map_or(rest.len(), |(i, _)| i);
            compiler.set_file("test", format!("{}{}", &source[..at], &rest[next..]));
            validate(&compiler);
        }
    }
}

/// Comparisons, `clamp`, and arithmetic, on what is easy to get wrong.
#[test]
fn floats_match_rust_at_their_edges() {
    let edges = [
        0.0,
        -0.0,
        1.0,
        -1.5,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        f64::MIN_POSITIVE,
        5e-324,
        1e-310,
        1e40,
        0.1,
        9_223_372_036_854_775_808.0,
    ];
    let ops = ["==", "!=", "<", "<=", ">", ">="];
    let mut source = String::from("from math import sqrt\n");
    for ty in ["f64", "f32"] {
        for (i, op) in ops.iter().enumerate() {
            source += &format!("def c{i}_{ty}(a: {ty}, b: {ty}) -> bool:\n    return a {op} b\n");
        }
        for (name, op) in [("add", "+"), ("sub", "-"), ("mul", "*"), ("div", "/")] {
            source += &format!("def {name}_{ty}(a: {ty}, b: {ty}) -> {ty}:\n    return a {op} b\n");
        }
        source += &format!(
            "def clamp_{ty}(a: {ty}, b: {ty}) -> {ty}:\n    return clamp(a, b, 1.0)\n\
             def root_{ty}(a: {ty}, b: {ty}) -> {ty}:\n    return sqrt(-a) if b < a else sqrt(b)\n"
        );
    }
    source += "def narrow(a: f64) -> f32:\n    return f32(a)\n\
               def widen(a: f32) -> f64:\n    return f64(a)\n";
    let mut host = compile(&[("test", &source)], "test");
    macro_rules! check {
        ($ty:ident, $variant:ident) => {
            for a in edges.map(|x| x as $ty) {
                for b in edges.map(|x| x as $ty) {
                    let args = [Val::$variant(a.into()), Val::$variant(b.into())];
                    let mut call = |name: &str| {
                        let name = format!("{name}_{}", stringify!($ty));
                        let result = host.call(&name, &args).expect("no trap");
                        result.expect("a result")
                    };
                    let tests = [a == b, a != b, a < b, a <= b, a > b, a >= b];
                    for (i, test) in tests.into_iter().enumerate() {
                        let got = call(&format!("c{i}")).i32();
                        assert_eq!(got, Some(test.into()), "{a} {} {b}", ops[i]);
                    }
                    // NaN if any is, and -0 is below 0.
                    let max = match (a, b) {
                        (a, b) if a.is_nan() || b.is_nan() => $ty::NAN,
                        (a, b) if a == b => $ty::from_bits(a.to_bits() & b.to_bits()),
                        (a, b) => a.max(b),
                    };
                    let clamped = if max > 1.0 { 1.0 } else { max };
                    let root = if b < a { (-a).sqrt() } else { b.sqrt() };
                    for (name, want) in [
                        ("add", a + b),
                        ("sub", a - b),
                        ("mul", a * b),
                        ("div", a / b),
                        ("clamp", clamped),
                        ("root", root),
                    ] {
                        let Val::$variant(got) = call(name) else {
                            panic!("{name} gives a float");
                        };
                        let got = $ty::from(got);
                        let same = got.to_bits() == want.to_bits() || got.is_nan() && want.is_nan();
                        assert!(same, "{name}({a}, {b}) is {want}, not {got}");
                    }
                }
            }
        };
    }
    check!(f64, F64);
    check!(f32, F32);
    for x in edges {
        let narrow = host.call("narrow", &[Val::F64(x.into())]).expect("no trap");
        let narrow = f32::from(narrow.and_then(|v| v.f32()).expect("an f32"));
        assert!(
            narrow.to_bits() == (x as f32).to_bits() || x.is_nan(),
            "{x}"
        );
        let wide = host
            .call("widen", &[Val::F32(narrow.into())])
            .expect("no trap");
        let wide = f64::from(wide.and_then(|v| v.f64()).expect("an f64"));
        assert!(
            wide.to_bits() == f64::from(narrow).to_bits() || x.is_nan(),
            "{x}"
        );
    }
}

#[test]
fn evaluation_order_and_frontend_regressions() {
    let source = "
@dataclass
class Counter:
    n: i32

def next_val(c: mut[Counter]) -> i32:
    c.n += 1
    return c.n

def sub(a: i32, b: i32) -> i32:
    return a * 10 + b

def test_append_side_effect() -> i32:
    c = Counter(0)
    xs: FixedList[i32, Literal[4]] = FixedList()
    xs.append(next_val(c))
    xs.append(next_val(c))
    return xs[0] * 10 + xs[1]

def test_keyword_arg_order() -> i32:
    c = Counter(0)
    return sub(b=next_val(c), a=next_val(c))

def mk_mat(c: mut[Counter]) -> Mat3:
    c.n += 7
    return eye()

def test_rows_evaluates_receiver() -> i32:
    c = Counter(0)
    r = mk_mat(c).rows
    return c.n * 10 + i32(r)

@dataclass
class Idx:
    n: usize

def bump_idx(i: mut[Idx]) -> usize:
    i.n = 1
    return 0

def test_nested_list_index_and_append() -> i32:
    ls: FixedList[FixedList[i32, Literal[4]], Literal[2]] = FixedList()
    ls.append(FixedList())
    ls.append(FixedList())
    ls[0].append(11)
    ls[1].append(22)
    i = Idx(0)
    first = ls[i.n][bump_idx(i)]
    i.n = 0
    ls[i.n].append(i32(bump_idx(i)) + 99)
    return first * 1000 + ls[0][1]

def bump_none(c: mut[Counter], d: i32) -> None:
    c.n += d

def test_none_ternary(flag: bool) -> i32:
    c = Counter(0)
    bump_none(c, 3) if flag else bump_none(c, 5)
    return c.n

type A = Literal[4]
type B = A

def test_chained_size_alias() -> i32:
    xs: FixedList[i32, B] = FixedList()
    xs.append(1)
    xs.append(2)
    xs.append(3)
    xs.append(4)
    return xs[3]

def pos_only(x: i32, /, y: i32) -> i32:
    return x * 10 + y

def test_pos_only() -> i32:
    return pos_only(2, y=3)

def test_u8_float_cast() -> i32:
    return i32(u8(1.5))
";
    let mut host = compile(&[("test", source)], "test");
    let call_i32 = |host: &mut common::Host, name: &str, args: &[Val]| {
        host.call(name, args)
            .expect("no trap")
            .and_then(|v| v.i32())
            .expect("an i32")
    };
    assert_eq!(call_i32(&mut host, "test_append_side_effect", &[]), 12);
    assert_eq!(call_i32(&mut host, "test_keyword_arg_order", &[]), 21);
    assert_eq!(call_i32(&mut host, "test_rows_evaluates_receiver", &[]), 73);
    assert_eq!(
        call_i32(&mut host, "test_nested_list_index_and_append", &[]),
        11099
    );
    assert_eq!(call_i32(&mut host, "test_none_ternary", &[Val::I32(1)]), 3);
    assert_eq!(call_i32(&mut host, "test_none_ternary", &[Val::I32(0)]), 5);
    assert_eq!(call_i32(&mut host, "test_chained_size_alias", &[]), 4);
    assert_eq!(call_i32(&mut host, "test_pos_only", &[]), 23);
    assert_eq!(call_i32(&mut host, "test_u8_float_cast", &[]), 1);

    // Rejected programs:
    let bad_cases = [
        ("def f() -> i8:\n    return -(-128)\n", "-(-128)"),
        ("def f[T: ()](x: T) -> T:\n    return x\n", "empty OneOf"),
        ("class C(metaclass=int):\n    x: i32\n", "class kwarg"),
        (
            "def p(x: i32, /) -> i32:\n    return x\ndef g() -> i32:\n    return p(x=1)\n",
            "pos-only kwarg",
        ),
        (
            "def f() -> i32:\n    t = (1, 2)\n    t[0] = 3\n    return t[0]\n",
            "tuple element assign",
        ),
        (
            "@export\ndef heap_base() -> i32:\n    return 1\n",
            "reserved heap_base",
        ),
        (
            "@export\ndef f() -> None:\n    a: Array[FixedList[u8, Literal[10000]], Literal[10000]]\n",
            "MAX_SIZE overflow",
        ),
    ];
    for (src, label) in bad_cases {
        let mut compiler = metor_lang::Compiler::default();
        compiler.set_file("test", src);
        assert!(
            compiler.compile("test").is_err(),
            "expected error for {label}"
        );
    }

    // Duplicate import and shadowed import must be rejected.
    let mut dup = metor_lang::Compiler::default();
    dup.set_file("a", "X: i32 = 1\n");
    dup.set_file("b", "X: i32 = 2\n");
    dup.set_file(
        "test",
        "from a import X\nfrom b import X\ndef f() -> i32:\n    return X\n",
    );
    assert!(!dup.check().is_empty(), "duplicate import must fail");

    let mut shadow = metor_lang::Compiler::default();
    shadow.set_file("a", "X: i32 = 1\n");
    shadow.set_file("test", "from a import X\nX: i32 = 2\n");
    assert!(!shadow.check().is_empty(), "shadowed import must fail");

    // `nox` is reserved in `set_library`.
    let mut nox = metor_lang::Compiler::default();
    assert!(nox.set_library("nox", b"\0asm\x01\0\0\0").is_err());
}

/// Which list a call changes is known before its argument, but how long the
/// list is, only after.
#[test]
fn a_list_is_as_long_as_its_argument_leaves_it() {
    let source = "
from dataclasses import dataclass
from typing import Literal

@dataclass
class Box:
    items: FixedList[i32, Literal[4]]

    def push(self: mut[Self], x: i32) -> i32:
        self.items.append(x)
        return x

def appended() -> i32:
    b = Box(FixedList())
    b.items.append(b.push(1) + 1)
    return b.items[0] * 10 + b.items[1]

def indexed() -> i32:
    b = Box(FixedList())
    return b.items[usize(b.push(7)) - 7]

def removed() -> i32:
    b = Box(FixedList())
    b.items.remove_prefix(usize(b.push(1)))
    return i32(len(b.items))
";
    let mut host = compile(&[("test", source)], "test");
    for (name, want) in [("appended", 12), ("indexed", 7), ("removed", 0)] {
        let found = host.call(name, &[]).expect("no trap");
        assert_eq!(found.and_then(|value| value.i32()), Some(want), "{name}");
    }
}

/// Arithmetic on constants is done while compiling, before the backends part,
/// so comparing them would not find a mistake in it.
#[test]
fn constants_are_worked_out_as_values_are() {
    let floor = |a: i128, b: i128| a.div_euclid(b) - i128::from(b < 0 && a.rem_euclid(b) != 0);
    let mut checks = 0;
    for (ty, low, high) in [
        ("i8", i128::from(i8::MIN), i128::from(i8::MAX)),
        ("u8", 0, i128::from(u8::MAX)),
        ("i32", i128::from(i32::MIN), i128::from(i32::MAX)),
        ("i64", i128::from(i64::MIN), i128::from(i64::MAX)),
        ("u64", 0, i128::from(u64::MAX)),
    ] {
        let edges = [
            low,
            low + 1,
            -8,
            -7,
            -2,
            -1,
            0,
            1,
            2,
            3,
            7,
            8,
            100,
            high - 1,
            high,
        ];
        let edges: Vec<_> = edges
            .into_iter()
            .filter(|x| (low..=high).contains(x))
            .collect();
        let mut source = String::new();
        let mut wanted = Vec::new();
        let ops = ["+", "-", "*", "//", "%", "&", "|", "^", "<<", ">>"];
        let bits: i128 = ty[1..].parse().expect("a width");
        for (op, name) in ops.iter().zip(0..) {
            source += &format!("def r{name}(a: {ty}, b: {ty}) -> {ty}:\n    return a {op} b\n");
            for (i, a) in edges.iter().enumerate() {
                for (j, b) in edges.iter().enumerate() {
                    let want = match *op {
                        "+" => a + b,
                        "-" => a - b,
                        "*" => a.checked_mul(*b).unwrap_or(i128::MAX),
                        "//" | "%" if *b == 0 => continue,
                        "//" => floor(*a, *b),
                        "%" => a - b * floor(*a, *b),
                        "<<" | ">>" if !(0..bits).contains(b) => continue,
                        "<<" => a.checked_mul(1 << b).unwrap_or(i128::MAX),
                        ">>" => a >> b,
                        "&" => a & b,
                        "|" => a | b,
                        _ => a ^ b,
                    };
                    // One that does not fit is refused.
                    if !(low..=high).contains(&want) {
                        continue;
                    }
                    let folded = format!("k{name}_{i}_{j}");
                    source += &format!(
                        "A{folded}: {ty} = {a}\nB{folded}: {ty} = {b}\n\
                         def {folded}() -> {ty}:\n    return A{folded} {op} B{folded}\n"
                    );
                    wanted.push((folded, name, *a, *b, want));
                }
            }
        }
        let mut host = run_wasm(&source);
        let wide = ty.ends_with("64");
        let val = |x: i128| {
            if wide {
                Val::I64(x as i64)
            } else {
                Val::I32(x as i32)
            }
        };
        let number = |v: Option<Val>| match v.expect("a result") {
            Val::I32(x) if ty == "i8" => i128::from(x as i8),
            Val::I32(x) if ty == "u8" => i128::from(x as u8),
            Val::I32(x) => x.into(),
            Val::I64(x) if ty == "u64" => i128::from(x as u64),
            Val::I64(x) => x.into(),
            other => panic!("{other:?}"),
        };
        for (folded, name, a, b, want) in wanted {
            let constant = number(host.call(&folded, &[]).expect("no trap"));
            let value = host.call(&format!("r{name}"), &[val(a), val(b)]);
            let value = number(value.expect("no trap"));
            assert_eq!(
                (constant, value),
                (want, want),
                "{ty}: {a}, {b} in {folded}"
            );
            checks += 1;
        }
    }
    assert!(checks > 3_000, "{checks}");
}

#[test]
fn float_constants_are_worked_out_as_values_are() {
    let edges = [0.0, -0.0, 1.0, -1.5, 0.1, 3.0, 1e-30, 1e30, 16_777_217.0];
    let mut source = String::new();
    for ty in ["f32", "f64"] {
        for (op, name) in ["+", "-", "*", "/"].iter().zip(0..) {
            source += &format!("def r{name}{ty}(a: {ty}, b: {ty}) -> {ty}:\n    return a {op} b\n");
            for (i, a) in edges.iter().enumerate() {
                for (j, b) in edges.iter().enumerate() {
                    let id = format!("{name}{ty}_{i}_{j}");
                    source += &format!(
                        "A{id}: {ty} = {a:?}\nB{id}: {ty} = {b:?}\n\
                         def k{id}() -> {ty}:\n    return A{id} {op} B{id}\n"
                    );
                }
            }
        }
    }
    let mut host = run_wasm(&source);
    for (name, _) in ["+", "-", "*", "/"].iter().enumerate() {
        for (i, a) in edges.iter().enumerate() {
            for (j, b) in edges.iter().enumerate() {
                let want = [a + b, a - b, a * b, a / b][name];
                let mut call = |f: String, args: &[Val]| {
                    let result = host.call(&f, args).expect("no trap");
                    result.expect("a result")
                };
                let folded = call(format!("k{name}f64_{i}_{j}"), &[]).f64().expect("f64");
                let args = [Val::F64((*a).into()), Val::F64((*b).into())];
                let value = call(format!("r{name}f64"), &args).f64().expect("f64");
                for found in [f64::from(folded), f64::from(value)] {
                    let same = found.to_bits() == want.to_bits() || found.is_nan() && want.is_nan();
                    assert!(same, "{a} and {b} by {name}: {found}, not {want}");
                }
                let (a, b) = (*a as f32, *b as f32);
                let want = [a + b, a - b, a * b, a / b][name];
                let folded = call(format!("k{name}f32_{i}_{j}"), &[]).f32().expect("f32");
                let args = [Val::F32(a.into()), Val::F32(b.into())];
                let value = call(format!("r{name}f32"), &args).f32().expect("f32");
                for found in [f32::from(folded), f32::from(value)] {
                    let same = found.to_bits() == want.to_bits() || found.is_nan() && want.is_nan();
                    assert!(same, "f32 {a} and {b} by {name}: {found}, not {want}");
                }
            }
        }
    }
}

#[test]
fn values_are_equal_if_every_part_is() {
    let mut host = run("
from dataclasses import dataclass

@dataclass
class Inner:
    a: f64
    n: i32

@dataclass
class Outer:
    c: bool
    inner: Inner

def structs(a: f64, b: f64) -> bool:
    return Outer(True, Inner(a, 1)) == Outer(True, Inner(b, 1))
def other(a: f64, b: f64) -> bool:
    return Outer(True, Inner(a, 1)) != Outer(True, Inner(b, 1))
def tuples(a: f64, b: f64) -> bool:
    return (1.0, a, True) == (1.0, b, True)
def vectors(a: f64, b: f64) -> bool:
    return vec3(1.0, a, 2.0) == vec3(1.0, b, 2.0)
def last(a: f64, b: f64) -> bool:
    return vec3(1.0, 2.0, a) != vec3(1.0, 2.0, b)
def matrices(a: f64, b: f64) -> bool:
    m = diag(vec3(1.0, 1.0, a))
    return m == diag(vec3(1.0, 1.0, b))
");
    for (a, b) in [(1.0, 1.0), (1.0, 2.0), (0.0, -0.0), (f64::NAN, f64::NAN)] {
        for (name, want) in [
            ("vectors", a == b),
            ("last", a != b),
            ("matrices", a == b),
            ("structs", a == b),
            ("other", a != b),
            ("tuples", a == b),
        ] {
            let args = [Val::F64(f64::into(a)), Val::F64(f64::into(b))];
            let found = host.call(name, &args).expect("no trap");
            assert_eq!(
                found.and_then(|v| v.i32()),
                Some(want.into()),
                "{name} {a} {b}"
            );
        }
    }
}

/// An index is checked even where nothing reads what is there.
#[test]
fn an_index_that_is_not_used_still_traps() {
    let head = "
from dataclasses import dataclass
from typing import Literal

@derive(Copy)
@dataclass
class P:
    x: i64

@dataclass
class B:
    p: P
    maybe: P | None
    all: Array[i64, Literal[3]]

def test(i: usize) -> i64:
    v: FixedList[B, Literal[2]] = [B(P(1), None, [1, 2, 3])]
";
    for body in [
        "v[i].p = v[i].p",
        "v[i].maybe = v[i].maybe",
        "v[i].all = v[i].all",
        "n = len(v[i].all)",
        "v[i]",
        "v[i].p",
        "match v[i]:\n        case B():\n            pass",
        "v[0].all[i + 2]",
    ] {
        let source = format!("{head}    {body}\n    return 1\n");
        let mut host = compile(&[("test", &source)], "test");
        let inside = host.call("test", &[Val::I32(0)]).expect(body);
        assert_eq!(inside.and_then(|value| value.i64()), Some(1), "{body}");
        assert!(trap(host.call("test", &[Val::I32(1)])), "{body}");
    }
}
