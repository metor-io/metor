//! What programs do, and which are refused.

mod common;

use std::fmt::Write;

use common::{Host, Program, compile, errors, exported};
use metor_lang_next::Compiler;
use wasmi::Val;

fn run(source: &str) -> Host {
    compile(&exported(source))
}

fn int(host: &mut Host, name: &str, args: &[Val]) -> i64 {
    match host.call(name, args).expect("no trap").expect("a result") {
        Val::I32(value) => value.into(),
        Val::I64(value) => value,
        other => panic!("not an integer: {other:?}"),
    }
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
        [3.0, -2.0, 0.0].map(|x| host
            .call("sign", &[Val::F64(x.into())])
            .expect("no trap")
            .and_then(|v| v.f64())
            .map(f64::from)),
        [1.0, -1.0, 0.0].map(Some)
    );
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
    let mut source = String::new();
    for ty in ["f64", "f32"] {
        for (i, op) in ops.iter().enumerate() {
            source += &format!("def c{i}_{ty}(a: {ty}, b: {ty}) -> bool:\n    return a {op} b\n");
        }
        for (name, op) in [("add", "+"), ("sub", "-"), ("mul", "*"), ("div", "/")] {
            source += &format!("def {name}_{ty}(a: {ty}, b: {ty}) -> {ty}:\n    return a {op} b\n");
        }
    }
    source += "def narrow(a: f64) -> f32:\n    return f32(a)\n\
               def widen(a: f32) -> f64:\n    return f64(a)\n";
    let mut host = run(&source);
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
                    for (name, want) in [
                        ("add", a + b),
                        ("sub", a - b),
                        ("mul", a * b),
                        ("div", a / b),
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
        let mut host = run(&source);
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
    let mut host = run(&source);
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

/// Arguments run in the order that they are written, and all of them before a
/// call that they are for.
#[test]
fn calls() {
    let mut host = run("
def pair(a: i32, /, b: i32, *, c: i32 = 4) -> i32:
    return a * 100 + b * 10 + c

def nothing() -> None:
    return

def also_nothing(x: bool) -> None:
    if x:
        return nothing()
    nothing() if x else also_nothing(True)

def f() -> i32:
    also_nothing(False)
    pair(1, 2)
    return pair(1, c=3, b=2)

def g() -> i32:
    return pair(1 // 1, b=pair(0, 0, c=1))

def even(n: u32) -> bool:
    return n == 0 or odd(n - 1)

def odd(n: u32) -> bool:
    return n != 0 and even(n - 1)
");
    assert_eq!(int(&mut host, "f", &[]), 123);
    assert_eq!(int(&mut host, "g", &[]), 114);
    assert_eq!(
        [4, 7].map(|n| int(&mut host, "even", &[Val::I32(n)])),
        [1, 0]
    );
}

#[test]
fn chains() {
    let mut host = run("
def below(x: i32, by: i32) -> i32:
    # Traps if `by` is 0, to show that it ran.
    return x // by

def chain(a: i32, b: i32, by: i32) -> bool:
    return a < below(b, 1) < below(100, by) != 7

def between(x: f64) -> bool:
    return 0.0 < x <= 1.0

def literals(x: i32) -> bool:
    return 0 <= x < 10 != 11

def longer(x: i32, c: bool) -> bool:
    return 0 < x < (3 if c else 5)
");
    let mut chain = |a, b, by| host.call("chain", &[a, b, by].map(Val::I32)).ok().flatten();
    assert_eq!(chain(1, 2, 1).and_then(|v| v.i32()), Some(1));
    assert_eq!(chain(1, 2, 60).and_then(|v| v.i32()), Some(0));
    assert_eq!(
        chain(2, 2, 0).and_then(|v| v.i32()),
        Some(0),
        "the last does not run"
    );
    assert!(chain(1, 2, 0).is_none(), "the last runs");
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
    assert_eq!(int(&mut host, "longer", &[Val::I32(4), Val::I32(0)]), 1);
}

/// What sets a variable, and which paths there are.
#[test]
fn flow() {
    for body in [
        "if c:\n        x = 1\n    else:\n        x = 2\n    return x",
        "if c:\n        return 0\n    else:\n        x = 2\n    return x",
        "while True:\n        x = 1\n        if c:\n            break\n    return x",
        "while True:\n        if c:\n            continue\n        return 1",
        "while True:\n        if c:\n            continue\n        else:\n            x = 1\n        return x",
        // Nothing gets here, so it does not matter that `x` has no value.
        "while True:\n        x = 1\n    return x",
        "return 1\n    x: i64\n    y = x",
    ] {
        let source = format!("def f(c: bool) -> i64:\n    {body}\n");
        assert_eq!(errors(&source), [""; 0], "{source}");
        run(&source);
    }
    for body in [
        "if c:\n        x = 1\n    return x",
        "while c:\n        x = 1\n    return x",
        "while True:\n        if c:\n            break\n        x = 1\n    return x",
        "x: i64\n    return x",
        "x: i64\n    x += 1\n    return 1",
        "x: i64\n    x\n    return 1",
        "x: i64\n    return 1 if c or x < 2 else 3",
    ] {
        let source = format!("def f(c: bool) -> i64:\n    {body}\n");
        let found = errors(&source);
        assert_eq!(found.len(), 1, "{source}\n{found:#?}");
        assert!(
            found[0].ends_with("`x` may not have a value here"),
            "{found:#?}"
        );
    }
}

#[test]
fn an_empty_if_still_checks_its_test() {
    let mut host = run("
def f(n: i32) -> i32:
    if 1 // n > 0:
        pass
    1 // n
    return 1

def g(n: i32) -> i32:
    1 // n
    return 1
");
    for name in ["f", "g"] {
        assert!(host.call(name, &[Val::I32(1)]).is_ok());
        assert!(host.call(name, &[Val::I32(0)]).is_err());
    }
}

/// A literal is whatever is wanted of it.
#[test]
fn literals_take_a_type() {
    let mut host = run("
type Small = u8
SMALL: Small = 250 + 5
NEGATED = -SMALLER  # ty: ignore[unresolved-reference]
SMALLER: i8 = 127

def shifted(c: bool, n: u32) -> u16:
    return (1 if c else 3) << n

def lowest() -> i8:
    return -128

def twice_negative() -> i8:
    return -(-127)

def negated() -> i8:
    return NEGATED

@export
def small(x: Small) -> Small:
    return x // SMALL

def of_other(x: f32) -> bool:
    return 1 + 0.5 < x

def folded() -> i32:
    return i32(1.0 / 4.0 * 16.0)
");
    assert_eq!(
        int(&mut host, "shifted", &[Val::I32(0), Val::I32(15)]),
        1 << 15
    );
    assert_eq!(int(&mut host, "lowest", &[]), -128);
    assert_eq!(int(&mut host, "twice_negative", &[]), 127);
    assert_eq!(int(&mut host, "negated", &[]), -127);
    assert_eq!(int(&mut host, "small", &[Val::I32(255)]), 1);
    assert_eq!(int(&mut host, "of_other", &[Val::F32(1.75_f32.into())]), 1);
    assert_eq!(int(&mut host, "folded", &[]), 4);
}

#[test]
fn names_cross_files() {
    let mut compiler = Compiler::default();
    let settings = "STEP: f64 = 0.5\nBASE = STEP * 4.0\ntype Real = f64\n\n\
                    def scale(x: Real, by: Real = BASE) -> Real:\n    return x * by\n";
    compiler.set_file("settings", settings);
    let test = "from between import scale as scaled, Real\nSTEP: Real = 1000.0\n\n\
                @export\ndef f(x: Real) -> Real:\n    return scaled(x)\n";
    compiler.set_file("test", test);
    compiler.set_file("between", "from settings import scale, Real\n");
    let module = compiler.compile().expect("no errors");
    let mut host = Host::new(&module.wasm, None);
    let result = host.call("f", &[Val::F64(4.0.into())]).expect("no trap");
    assert_eq!(result.and_then(|v| v.f64()).map(f64::from), Some(8.0));

    let check = |compiler: &Compiler| -> Vec<_> {
        let errors = compiler.check();
        let show =
            |e: &metor_lang_next::Diagnostic| format!("{}.py:{}:{}: {e}", e.file, e.line, e.column);
        errors.iter().map(show).collect()
    };
    compiler.remove_file("settings");
    let missing = ["scale", "Real"].map(|_| "between.py:1:1: no module is named `settings`");
    let found = check(&compiler);
    assert!(
        found.iter().any(|error| error.contains(&missing[0][16..])),
        "{found:?}"
    );

    let mut compiler = Compiler::default();
    compiler.set_file("a", "X = 1\n@export\ndef f() -> None:\n    pass\n");
    compiler.set_file(
        "b",
        "from a import X, X\n@export\ndef f() -> None:\n    pass\n",
    );
    compiler.set_file("c", "from a import X, Y\nX = 2\n");
    compiler.set_file("d", "from e import Z\n");
    compiler.set_file("e", "from d import Z\n");
    let found = check(&compiler);
    let wanted = [
        ("b.py:1", "`X` is imported twice"),
        ("b.py:3:5", "`a` already exports `f`"),
        ("c.py:1", "`X` is both imported and defined here"),
        ("c.py:1", "`a` has no `Y`"),
        ("d.py:1", "`e` has no `Z`"),
        ("e.py:1", "`d` has no `Z`"),
    ];
    assert_eq!(found.len(), wanted.len(), "{found:#?}");
    for (found, (at, text)) in found.iter().zip(wanted) {
        assert!(
            found.starts_with(at) && found.contains(text),
            "{found}, not {text}"
        );
    }
}

/// A host's module can name its own `@export`, and the manifest says which.
#[test]
fn exports() {
    let mut compiler = Compiler::default();
    compiler.set_file("host", "system = export(\"system\")\n");
    let test = "from host import system\n\n@system\ndef step(x: f32, /, n: u16) -> bool:\n    \
                \"\"\"Steps.\"\"\"\n    return x > f32(n)\n\ndef hidden() -> None:\n    pass\n";
    compiler.set_file("test", test);
    let module = compiler.compile().expect("no errors");
    let [step] = &module.manifest.functions[..] else {
        panic!("{:?}", module.manifest);
    };
    assert_eq!(
        (&*step.name, step.tag.as_deref(), &*step.doc),
        ("step", Some("system"), "Steps.")
    );
    assert_eq!((step.at.line, step.at.column), (4, 5));
    let ty = |id| &*module.manifest.ty(id).name;
    let params: Vec<_> = step
        .params
        .iter()
        .map(|p| (&*p.name, ty(p.ty), p.positional_only))
        .collect();
    assert_eq!(params, [("x", "f32", true), ("n", "u16", false)]);
    assert_eq!(step.returns.map(ty), Some("bool"));
}

#[test]
fn bad_programs_are_refused() {
    let cases = [
        "def f(x: f64) -> f64:\n    return x + y  # ERR nothing is named `y`",
        "def f(x: i32) -> i64:\n    return x  # ERR expected `i64`, found `i32`",
        "def f(x: u8, y: u16) -> u16:\n    return x + y  # ERR `+` does not work on `u8` and `u16`",
        "def f() -> u8:\n    return 300  # ERR 300 does not fit `u8`",
        "def f() -> u8:\n    return 200 + 100  # ERR does not fit `u8`",
        "def f(n: int) -> i32:  # ERR `int` exists only at compile time\n    return 0",
        "def f(n: u16) -> i32:\n    x = 0\n    if x < n:\n        x += 1\n    return x  # ERR expected `i32`, found `u16`",
        "def f(n: u16, m: i32) -> bool:\n    x = 0\n    return x < n and x < m  # ERR expected `u16`, found `i32`",
        "def f(n: u16, m: i32) -> i32:\n    x = 0\n    y: u16 = x\n    return x + m  # ERR `+` does not work on `u16` and `i32`",
        "def f() -> i32:\n    x = 0.5\n    return x  # ERR expected `i32`, found `f64`",
        "def f() -> bool:\n    x = 0\n    return x  # ERR expected `bool`, found an integer",
        "def f() -> u8:\n    x = 300  # ERR 300 does not fit `u8`\n    return x",
        "def f() -> f64:\n    x = 1\n    return x  # ERR expected `f64`, found an integer",
        "def f(x: f32) -> f32:\n    total = 0\n    total += x  # ERR `+` does not work on `i64` and `f32`\n    return x",
        "def f() -> None:\n    x = 0\n    x = 0.5  # ERR expected `i64`, found `f64`",
        "def f() -> None:\n    x = 1 / 2  # ERR use `//`",
        "def f() -> f32:\n    x = 1.0\n    y = x << 2  # ERR `<<` does not work on `f32`\n    return x",
        "def f() -> None:\n    x = 1\n    y = x / 2  # ERR use `//`",
        "def f() -> u8:\n    x = 1\n    y = -x  # ERR `-` does not work on `u8`\n    return x",
        "def f() -> None:\n    x = 9223372036854775808  # ERR does not fit `i64`",
        "def f(x: i32) -> i32:\n    return x / 2  # ERR use `//`",
        "def f(x: i32) -> i32:\n    return x // 0  # ERR divides by zero",
        "def f(x: u8) -> u8:\n    return -x  # ERR `-` does not work on `u8`",
        "def f(x: f64) -> None:\n    if x:  # ERR expected `bool`, found `f64`\n        pass",
        "def f(x: f64) -> f64:  # ERR not every path returns\n    if x > 0.0:\n        return x",
        "def f(x: f64) -> f64:\n    if x > 0.0:\n        y = x\n    return y  # ERR `y` may not have a value here",
        "def f(x: f64) -> f64:\n    y = x\n    y = True  # ERR expected `f64`, found `bool`\n    return y",
        "def f(x: ref[f64]) -> f64:\n    x = 1.0  # ERR `x` is a read-only borrow\n    return x",
        "def f(x: f64) -> f64:\n    return f(x, x)  # ERR too many arguments",
        "def f(x: f64) -> f64:\n    return f()  # ERR `x` is missing",
        "def f(x: f64) -> f64:\n    return f(z=x, x=x)  # ERR there is no `z`",
        "def f() -> None:\n    break  # ERR not inside a loop",
        "A: f64 = A + 1.0  # ERR needs its own value",
        "from other import x  # ERR no module is named `other`",
        "def f(x: f64) -> f64  # ERR Expected `:`\n    return x",
        "@task  # ERR unknown decorator\ndef f() -> None:\n    pass",
        "@export\n@export  # ERR exported already\ndef f() -> None:\n    pass",
        "@export(3)  # ERR say what this is\ndef f() -> None:\n    pass",
        "e = export(\"e\")\ndef f() -> None:\n    x = e  # ERR `e` is a decorator, not a value",
        "class A:\n    x = 1  # ERR a class body holds only fields",
        "def f() -> None:\n    x = 2 ** 3  # ERR `**` is not in metor-lang-next yet",
        "def f() -> None:\n    x = [y for y in z]  # ERR this expression is not in metor-lang-next yet",
        "def f() -> None:\n    for i in 3:  # ERR a `for` cannot go through a `i64`\n        pass",
        "def f() -> None:\n    raise f  # ERR there are no exceptions",
        "def f(*a: i32) -> None:  # ERR `*args` and `**kwargs`\n    pass",
        "def f(n: usize) -> None:  # ERR there is no `usize`\n    pass",
        "import a  # ERR no module is named `a`",
        "import math as m, math as m  # ERR `m` is imported twice",
        "import a.b  # ERR give this a name, as in `import a.b as name`",
        "import math\ndef f() -> None:\n    x = math  # ERR `math` is a module; name what is in it, as in `math.x`",
        "import math\ndef f() -> None:\n    x = math.nope  # ERR `math` has no `nope`",
        "import math\ndef f() -> None:\n    x = math.sin  # ERR nothing here says what `T` is in `sin`",
        "import math\ndef f() -> None:\n    math.nope(1)  # ERR `math` has no `nope`",
        "import math\ndef f() -> None:\n    math.pi(1)  # ERR `pi` is a constant, not a function",
        "import math\ndef f(x: math.Nope) -> None:  # ERR no type is named `Nope` there\n    pass",
        "import log\ndef f() -> None:\n    log._write(1)  # ERR `log` has no `_write`",
        "@export\ndef heap_base() -> None:  # ERR reserved export name\n    pass",
        "def f() -> None:\n    x: u8 = 1\n    y = x << 8  # ERR a `u8` shifts by 0 to 7, not by 8",
        "def f() -> None:\n    x: u8 = 1\n    y = x >> -1  # ERR not by -1",
        "def f() -> None:\n    x: u8 = 255 << 1  # ERR does not fit `u8`",
        "def f() -> None:\n    x = 1.0 << 2  # ERR `<<` does not work on `f64` and `i64`",
        "def f() -> None:\n    x = 1 << 2.0  # ERR `<<` does not work on `i64` and `f64`",
        "def f() -> None:\n    x = ~1.5  # ERR `~` does not work on `f64`",
        "def f() -> None:\n    x = ~True  # ERR write `not`",
        "def f() -> None:\n    x = True & False  # ERR write `and`",
        "def f() -> None:\n    x = True | False  # ERR write `or`",
        "def f() -> None:\n    x = +True  # ERR `+` does not work on `bool`",
        "def f(a: i32, a: i32) -> None:  # ERR `a` is declared twice\n    pass",
        "def f(a) -> None:  # ERR `a` needs a type\n    pass",
        "def f(a: None) -> None:  # ERR cannot be only `None`\n    pass",
        "def f(a: K) -> None:  # ERR `K` is not a type\n    pass\nK = 1",
        "def f(a: Q) -> None:  # ERR no type is named `Q`\n    pass",
        "type A = A  # ERR `A` names itself",
        "def f(x: i32, /) -> i32:\n    return f(x=x)  # ERR `x` is positional-only",
        "def f(*, x: i32) -> i32:\n    return f(x)  # ERR write `x=`",
        "def f(x: i32) -> i32:\n    return f(x, x=x)  # ERR `x` is given twice",
        "def f(x: i32) -> i32:\n    return x()  # ERR a `i32` cannot be called",
        "def f(x: i32) -> i32:\n    return g(x)  # ERR no function is named `g`",
        "def f() -> None:\n    x: i32 = f  # ERR expected `i32`, found `f`",
        "def f() -> None:\n    x = f()  # ERR `x` needs a type",
        "def f(x: f64) -> bool:\n    return bool(x)  # ERR no function is named `bool`",
        "def f(x: bool) -> f64:\n    return f64(x)  # ERR a `bool` does not convert to `f64`",
        "def f() -> i32:\n    return i32()  # ERR `i32` takes one value",
        "def f(n: i64) -> None:\n    x = n\n    x: i32 = 2  # ERR `x` is already a `i64`",
        "def f() -> i8:\n    return -(-128)  # ERR 128 does not fit `i8`",
        "K: i8 = -128\ndef f() -> i8:\n    return -K  # ERR the result does not fit `i8`",
        "def f(x: bool) -> bool:\n    return x < True  # ERR cannot be compared",
        "def f() -> i32:  # ERR not every path\n    while f() > 1:\n        return 1",
    ];
    for source in cases {
        let mut lines = source.lines().enumerate();
        let marked = lines.find_map(|(i, l)| Some((i + 1, l.split_once("# ERR")?.1)));
        let (line, text) = marked.expect("a mark");
        let found = errors(source);
        assert_eq!(found.len(), 1, "{source}\n{found:#?}");
        let ok = found[0].contains(text.trim()) && found[0].starts_with(&format!("{line}: "));
        assert!(ok, "{source}\n{found:#?}");
    }
}

/// Any piece of a program is checked without a panic, and so is one with a
/// character changed.
#[test]
fn mangled_source_does_not_panic() {
    let source = "from a import b\nK: u8 = ~1 << 2\n@export\ndef f(x: i32, y: f64 = -1.5) -> bool:\n    \
                  z = f(y=y, x=2) if 0 < x <= K else not True\n    while z and x ^ 3 != 1:\n        \
                  z ^= True\n        break\n    return z\n";
    let mut compiler = Compiler::default();
    for i in 0..source.len() {
        for text in [
            source[..i].to_string(),
            source[i..].to_string(),
            format!("{}{}", &source[..i], &source[i + 1..]),
            format!("{}({}", &source[..i], &source[i..]),
            format!("{} 0 {}", &source[..i], &source[i..]),
        ] {
            compiler.set_file("test", text);
            let _ = compiler.compile();
        }
    }
}

/// As deep as a program can be. Tests have small stacks, so this also checks
/// that the compiler makes room for itself.
#[test]
fn large_programs() {
    let sum = |n: usize| {
        format!(
            "def f(x: i32) -> i32:\n    return x{}\n",
            " + x".repeat(n - 1)
        )
    };
    let both = |n: usize| {
        let more = " and x > 0".repeat(n - 1);
        format!("def f(x: i32) -> i32:\n    return 1 if x > 0{more} else 0\n")
    };
    let elifs = |n| {
        let mut text = String::from("def f(x: i32) -> i32:\n    if x == 0:\n        return 1\n");
        for i in 1..n {
            let _ = write!(text, "    elif x == {i}:\n        return {}\n", i + 1);
        }
        text + "    return -1\n"
    };
    assert_eq!(int(&mut run(&sum(3_900)), "f", &[Val::I32(3)]), 11_700);
    assert_eq!(int(&mut run(&both(1_900)), "f", &[Val::I32(3)]), 1);
    assert_eq!(int(&mut run(&elifs(3_900)), "f", &[Val::I32(3_899)]), 3_900);
    for source in [sum(100_000), both(100_000), elifs(20_000)] {
        let found = errors(&source);
        let deep = found
            .iter()
            .filter(|error| error.contains("nested too deeply"));
        assert_eq!(deep.count(), 1, "{found:?}");
    }
}

/// Each constant or default can use another twice.
#[test]
fn constants_do_not_double_the_work() {
    let doubled = |first: &str| {
        let mut text = format!("def one() -> f64:\n    return 1.0\nK0: f64 = {first}\n");
        for i in 1..200 {
            let _ = writeln!(text, "K{i}: f64 = K{0} + K{0}", i - 1);
        }
        text + "def f(x: i32) -> i32:\n    return x + i32(K199 * 0.0)\n"
    };
    assert_eq!(int(&mut run(&doubled("1.0")), "f", &[Val::I32(3)]), 3);
    let mut defaults = String::from("def f0(x: i32 = 1) -> i32:\n    return x\n");
    for i in 1..60 {
        let _ = writeln!(
            defaults,
            "def f{i}(x: i32 = f{0}() + f{0}()) -> i32:\n    return x",
            i - 1
        );
    }
    for source in [doubled("one()"), defaults] {
        let found = errors(&source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("inside one another"), "{found:?}");
    }
    let mut chain = String::from("K0: i32 = 0\n");
    for i in 1..3_000 {
        let _ = writeln!(chain, "K{i}: i32 = K{} + 1", i - 1);
    }
    chain += "def f(x: i32) -> i32:\n    return x + K2999\n";
    assert_eq!(int(&mut run(&chain), "f", &[Val::I32(1)]), 3_000);
}

/// Zeros are equal to each other, and a NaN to nothing. Neither may decide
/// whether to compile a function again.
#[test]
fn an_edit_to_any_float_compiles_again() {
    let values = [
        "0.0",
        "-0.0",
        "1.0",
        "(0.0 * -1.0)",
        "(1e999 - 1e999)",
        "1e999",
    ];
    let source = |value: &str| {
        exported(&format!(
            "K: f64 = {value}\ndef constant() -> f64:\n    return K\n\
             def literal(x: f64) -> f64:\n    return x * {value}\n\
             def default(x: f64, /, y: f64) -> f64:\n    return x\n"
        ))
    };
    let compile = |compiler: &Compiler| compiler.compile().expect("no errors").wasm;
    let mut edited = Compiler::default();
    for from in values {
        for to in values {
            for value in [from, to] {
                edited.set_file("test", source(value));
                let mut clean = Compiler::default();
                clean.set_file("test", source(value));
                assert!(compile(&edited) == compile(&clean), "{from} to {to}");
            }
        }
    }
}

/// A variable that a literal began has whatever type it is used as.
#[test]
fn uses_settle_a_type() {
    let source = "
def counted(n: i32) -> i32:
    i = 0
    while i < n:
        i += 1
    return i

def later(n: u8) -> u8:
    a = 250
    b = a
    c = b + 1
    d = c + n
    return d

def summed(x: f32) -> f32:
    total = 0.0
    total += x * 1
    half = 1 / 2.0
    return total * half

def backward(c: bool) -> u16:
    big = 65535
    small = 1 if c else big
    return small + big

def shifted(x: u8) -> i64:
    by = 3
    y = x << by
    return by * 1000 + i64(y)

def alone() -> i64:
    a = 255
    b = u8(a) + 1
    return a + 1 + i64(b)

def optional(n: i32) -> i32:
    a = 7
    b: i32 | None = a
    if n > 0:
        b = None
    return -1 if b is None else b + a

def flipped(x: u16) -> u16:
    ones = ~0
    low = 2 - 1
    return (ones ^ x) + low

def no_sign() -> f64:
    return 1.0 / -(-0)
";
    let mut host = run(source);
    assert_eq!(int(&mut host, "counted", &[Val::I32(7)]), 7);
    assert_eq!(int(&mut host, "later", &[Val::I32(10)]), 5);
    assert_eq!(int(&mut host, "backward", &[Val::I32(1)]), 0);
    assert_eq!(int(&mut host, "shifted", &[Val::I32(33)]), 3008);
    assert_eq!(int(&mut host, "alone", &[]), 256);
    assert_eq!(int(&mut host, "optional", &[Val::I32(0)]), 14);
    assert_eq!(int(&mut host, "optional", &[Val::I32(1)]), -1);
    assert_eq!(int(&mut host, "flipped", &[Val::I32(5)]), 65531);
    let sum = host.call("summed", &[Val::F32(3.0_f32.into())]);
    let sum = sum.expect("no trap").and_then(|value| value.f32());
    assert_eq!(sum.map(f32::from), Some(1.5));

    let infinity = host.call("no_sign", &[]).expect("no trap");
    let infinity = infinity.and_then(|value| value.f64()).map(f64::from);
    assert_eq!(infinity, Some(f64::INFINITY));

    let mut compiler = Compiler::default();
    let source = "def f(n: u16) -> i32:\n    x = 0\n    x += n\n    return x\n";
    compiler.set_file("test", source);
    let error = compiler.check().remove(0);
    let label = &error.labels[0];
    assert_eq!(label.message, "this makes `x` a `u16`");
    assert_eq!(&source[label.start as usize..label.end as usize], "n");
}

/// miette shows both what is wrong and what it has to do with.
#[test]
fn errors_show_the_source() {
    let source = "@dataclass
class A:
    n: i32

def f(a: A) -> i32:
    b = a
    return a.n
";
    let mut compiler = metor_lang_next::Compiler::default();
    compiler.set_file("test", source);
    let error = compiler.check().remove(0);
    let report = miette::Report::new(error).with_source_code(source);
    let mut text = String::new();
    let theme = miette::GraphicalTheme::unicode_nocolor();
    miette::GraphicalReportHandler::new_themed(theme)
        .render_report(&mut text, &*report)
        .expect("a string has room");
    for part in [
        "`a` was moved to `b`",
        "    b = a",
        "it was moved here",
        "    return a.n",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    println!("{text}");
}

#[test]
fn signed_division_rounds_down() {
    let source = "
def quotient(a: i32, b: i32) -> i32:
    return i32(i8(a) // i8(b))

def rest(a: i32, b: i32) -> i32:
    return i32(i8(a) % i8(b))
";
    let mut program = Program::new(source);
    let all = [-128, -127, -8, -7, -1, 0, 1, 7, 8, 127];
    for (a, b) in all.iter().flat_map(|a| all.map(|b| (*a, b))) {
        if b == 0 {
            assert!(program.traps("quotient", &[a, b]) && program.traps("rest", &[a, b]));
            continue;
        }
        let exact = (f64::from(a) / f64::from(b)).floor() as i64;
        let rest = i64::from(a) - exact * i64::from(b);
        // Only the lowest divided by -1 does not fit.
        let wrapped = i64::from(exact as i8);
        assert_eq!(program.int("quotient", &[a, b]), wrapped, "{a} // {b}");
        assert_eq!(program.int("rest", &[a, b]), rest, "{a} % {b}");
    }
}
