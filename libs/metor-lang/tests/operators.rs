//! Shifts, powers, `~`, unary `+`, chained comparisons, and `//` and `%` on
//! floats.

mod common;

use common::{Host, compile, errors, oracle};
use wasmi::Val;

fn run(source: &str) -> Host {
    compile(&[("test", source)], "test")
}

fn int(host: &mut Host, name: &str, args: &[Val]) -> i64 {
    match host.call(name, args).expect("no trap").expect("a result") {
        Val::I32(x) => x.into(),
        Val::I64(x) => x,
        other => panic!("{other:?}"),
    }
}

#[test]
fn floats_divide_as_in_python() {
    let source = "def div(a: f64, b: f64) -> f64:\n    return a // b\n\
                  def mod(a: f64, b: f64) -> f64:\n    return a % b\n";
    let narrow = "def div(a: f32, b: f32) -> f32:\n    return a // b\n\
                  def mod(a: f32, b: f32) -> f32:\n    return a % b\n";
    let edges = [
        0.0,
        -0.0,
        0.1,
        -0.1,
        0.3,
        1.0,
        -1.0,
        2.5,
        -2.5,
        3.0,
        -7.0,
        1e-300,
        1e17,
        -1e300,
        123_456.789,
    ];
    let pairs = edges.iter().flat_map(|a: &f64| edges.map(|b| (*a, b)));
    // CPython raises an exception for 0.
    let pairs: Vec<(f64, f64)> = pairs.filter(|(_, b)| *b != 0.0).collect();
    let mut hosts = [run(source), run(narrow)];
    for (name, op) in [("div", "//"), ("mod", "%")] {
        let asked: Vec<_> = pairs
            .iter()
            .map(|(a, b)| (op, a.to_bits(), b.to_bits()))
            .collect();
        for ((a, b), want) in pairs.iter().zip(oracle::divide(&asked)) {
            let ours = hosts[0].f64(name, &[*a, *b]);
            let theirs = f64::from_bits(want);
            assert_eq!(ours.to_bits(), want, "{a} {op} {b} is {theirs}, not {ours}");
        }
    }
    for (a, b) in pairs.iter().map(|(a, b)| (*a as f32, *b as f32)) {
        if b == 0.0 || !a.is_finite() || !b.is_finite() {
            continue;
        }
        let args = [Val::F32(a.into()), Val::F32(b.into())];
        let mut call = |name| -> f32 {
            let result = hosts[1]
                .call(name, &args)
                .expect("no trap")
                .expect("a result");
            result.f32().expect("an f32").into()
        };
        let rest = call("mod");
        let mut want = a % b;
        if want == 0.0 {
            want = 0.0_f32.copysign(b);
        } else if (want < 0.0) != (b < 0.0) {
            want += b;
        }
        assert_eq!(rest.to_bits(), want.to_bits(), "{a} % {b}");
        assert_eq!(call("div").fract(), 0.0, "{a} // {b}");
    }
    let host = &mut hosts[0];
    assert_eq!(host.f64("div", &[1.0, 0.0]), f64::INFINITY);
    assert_eq!(host.f64("div", &[1.0, -0.0]), f64::NEG_INFINITY);
    assert!(host.f64("div", &[0.0, 0.0]).is_nan());
    assert!(host.f64("mod", &[1.0, 0.0]).is_nan());
}

#[test]
fn powers() {
    let source = "
from math import pow

SQUARED: i32 = 7 ** 2
KILO = 10 ** 3

def whole(x: f64) -> f64:
    return x ** 0 + x ** 1 + x ** 2 + x ** 3 + x ** 7

def inverse(x: f64) -> f64:
    return x ** -2

def root(x: f64) -> f64:
    return x ** 0.5 - pow(x, 0.5)

def varying(x: f64, y: f64) -> f64:
    return x ** y

def exponential(y: f32) -> f32:
    return 2 ** y

def narrow(x: f32) -> f32:
    x_ = x
    x_ **= 0.5
    return x_ ** 2

def wraps(x: i32) -> i32:
    return x ** 5

def signs(x: i32) -> i32:
    return -x ** 2

def constants() -> i64:
    return i64(SQUARED) * KILO

def arrays(v: Vec3) -> f64:
    w = v ** 2
    w **= 1.0
    u = v ** v
    return w[0] + w[1] + w[2] + u[1]
";
    let mut host = run(source);
    for x in [0.0, 1.0, -1.5, 3.0, 1e10] {
        let want = 1.0 + x + x * x + x * x * x + (x * x * x) * ((x * x) * (x * x));
        let ours = host.f64("whole", &[x]);
        assert!(
            (ours - want).abs() <= want.abs() * 1e-15,
            "{x}: {ours}, not {want}"
        );
        assert_eq!(host.f64("inverse", &[x]), 1.0 / (x * x));
    }
    assert_eq!(host.f64("root", &[2.0]), 0.0);
    assert_eq!(host.f64("varying", &[2.0, 10.0]), 1024.0);
    let f32s = |host: &mut Host, name, x: f32| -> f32 {
        let result = host.call(name, &[Val::F32(x.into())]).expect("no trap");
        result.and_then(|x| x.f32()).expect("an f32").into()
    };
    assert_eq!(f32s(&mut host, "exponential", 3.0), 8.0);
    assert_eq!(f32s(&mut host, "narrow", 4.0), 4.0);
    for x in [0, 3, -3, 1000, i32::MIN] {
        assert_eq!(
            int(&mut host, "wraps", &[Val::I32(x)]),
            i64::from(x.wrapping_pow(5))
        );
    }
    assert_eq!(int(&mut host, "signs", &[Val::I32(3)]), -9);
    assert_eq!(int(&mut host, "constants", &[]), 49_000);
    let v = host.put(&[1.0_f64, 2.0, 3.0].map(f64::to_le_bytes).concat());
    let ran = host.call("arrays", &[Val::I32(v as i32)]).expect("no trap");
    assert_eq!(ran.and_then(|x| x.f64()).map(f64::from), Some(14.0 + 4.0));
}

#[test]
fn bits() {
    let source = "
MASK: u8 = ~0x0F
TOP = 1 << 40

def clear(x: u8) -> u8:
    return x & ~0x0F | MASK >> 7

def pack(hi: u8, lo: u8) -> u16:
    return u16(hi) << 8 | u16(lo)

def by_any(x: u8, n: u64) -> u8:
    y = x
    y <<= n
    y >>= 1
    return y

def top() -> i64:
    return TOP

def want(n: u32) -> u16:
    return 1 << n

def differ(a: bool, b: bool) -> bool:
    return a ^ b

def plus(x: i32) -> i32:
    return +x + +1
";
    let mut host = run(source);
    assert_eq!(int(&mut host, "clear", &[Val::I32(0xAB)]), 0xA1);
    assert_eq!(
        int(&mut host, "pack", &[Val::I32(0xAB), Val::I32(0xCD)]),
        0xABCD
    );
    for n in [0, 1, 7, 8, 9, 256, u64::MAX] {
        let want = 0xABu8.wrapping_shl(n as u32 % 8) >> 1;
        let ours = int(&mut host, "by_any", &[Val::I32(0xAB), Val::I64(n as i64)]);
        assert_eq!(ours, i64::from(want), "by {n}");
    }
    assert_eq!(int(&mut host, "top", &[]), 1 << 40);
    assert_eq!(int(&mut host, "want", &[Val::I32(15)]), 1 << 15);
    for (a, b) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        assert_eq!(
            int(&mut host, "differ", &[Val::I32(a), Val::I32(b)]),
            i64::from(a ^ b)
        );
    }
    assert_eq!(int(&mut host, "plus", &[Val::I32(-5)]), -4);
}

#[test]
fn chains() {
    let source = "
@dataclass
class Count:
    n: i32

    def next(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

def between(x: f64) -> bool:
    return 0.0 < x <= 1.0

def literals(x: i32) -> bool:
    return 0 <= x < 10 != 11

def times(first: i32) -> i32:
    # The middle runs once, and the last only if the first test is true.
    c = Count(0)
    found = first < c.next() < c.next() == c.next()
    return c.n * 10 + (1 if found else 0)

def items(v: Array[i32, Literal[3]], i: usize) -> bool:
    return v[0] < v[i] < v[2]
";
    let mut host = run(source);
    for (x, want) in [(0.0, 0), (0.5, 1), (1.0, 1), (1.5, 0), (f64::NAN, 0)] {
        assert_eq!(
            int(&mut host, "between", &[Val::F64(x.into())]),
            want,
            "{x}"
        );
    }
    for (x, want) in [(-1, 0), (0, 1), (9, 1), (10, 0)] {
        assert_eq!(int(&mut host, "literals", &[Val::I32(x)]), want, "{x}");
    }
    assert_eq!(int(&mut host, "times", &[Val::I32(5)]), 10);
    assert_eq!(int(&mut host, "times", &[Val::I32(0)]), 30);
    let v = host.put(&[1_i32, 2, 3].map(i32::to_le_bytes).concat()) as i32;
    assert_eq!(int(&mut host, "items", &[Val::I32(v), Val::I32(1)]), 1);
    // The middle can still trap if nothing comes after it.
    assert!(host.call("items", &[Val::I32(v), Val::I32(3)]).is_err());
}

#[test]
fn bad_operators_are_refused() {
    for (code, text) in [
        (
            "x: u8 = 1\n    y = x << 8",
            "a `u8` shifts by 0 to 7, not by 8",
        ),
        ("x: u8 = 1\n    y = x >> -1", "not by -1"),
        ("x: u8 = 255 << 1", "does not fit `u8`"),
        ("x = 1.0 << 2", "`<<` does not work on `f64` and `i64`"),
        ("x = 1 << 2.0", "`<<` does not work on `i64` and `f64`"),
        ("x = ~1.5", "`~` does not work on `f64`"),
        ("x = ~True", "write `not`"),
        ("x = True & False", "write `and`"),
        ("x = True | False", "write `or`"),
        ("x = +True", "`+` does not work on `bool`"),
        ("x = 2 ** -1", "no negative power"),
        ("x = 10 ** 30", "does not fit `i64`"),
        ("n = 2\n    x = 3 ** n", "has to be a constant"),
        ("n = 2\n    x = 3.0 ** n", "has to be a constant"),
        (
            "n = 2\n    x = n ** 0.5",
            "`**` does not work on `i64` and `f64`",
        ),
        ("x = True ** 2", "`**` does not work on `bool`"),
        ("x = b\"a\" < b\"b\" < b\"c\"", "only numbers chain"),
        ("x = 1 < 2 is None", "do not chain"),
    ] {
        let found = errors(&format!("def f() -> None:\n    {code}\n"));
        assert_eq!(found.len(), 1, "{code}: {found:#?}");
        assert!(found[0].contains(text), "{code}: {found:#?}");
    }
}
