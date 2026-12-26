//! `math`, and the functions on numbers that need no import.

mod common;

use common::{compile, errors};
use wasmi::Val;

const EDGES: [f64; 14] = [
    0.0,
    -0.0,
    0.5,
    -0.5,
    1.0,
    -1.0,
    1.5,
    2.5,
    -2.5,
    1e-310,
    1e300,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
];

/// To within two of the last place, which every libm manages.
fn near(ours: f64, want: f64) -> bool {
    ours == want && ours.is_sign_negative() == want.is_sign_negative()
        || ours.is_nan() && want.is_nan()
        || (ours - want).abs() <= want.abs() * 4.5e-16
}

/// The host runs each call as WASM, as machine code, and in the interpreter,
/// and compares the bits.
#[test]
fn functions_match_rust() {
    type One = (&'static str, fn(f64) -> f64);
    let one: [One; 20] = [
        ("sqrt", f64::sqrt),
        ("sin", f64::sin),
        ("cos", f64::cos),
        ("tan", f64::tan),
        ("asin", f64::asin),
        ("acos", f64::acos),
        ("atan", f64::atan),
        ("radians", |x| x * (std::f64::consts::PI / 180.0)),
        ("degrees", |x| x * (180.0 / std::f64::consts::PI)),
        ("exp", f64::exp),
        ("log", f64::ln),
        ("log2", f64::log2),
        ("log10", f64::log10),
        ("floor", f64::floor),
        ("ceil", f64::ceil),
        ("trunc", f64::trunc),
        ("round", f64::round_ties_even),
        ("abs", f64::abs),
        ("both", |x| x.sin() + x.cos()),
        ("twice", |x| 2.0 * std::f64::consts::PI + x),
    ];
    type Two = (&'static str, fn(f64, f64) -> f64);
    let two: [Two; 4] = [
        ("atan2", f64::atan2),
        ("pow", f64::powf),
        ("hypot", f64::hypot),
        ("copysign", f64::copysign),
    ];
    let mut source = String::from(
        "from math import (acos, asin, atan, atan2, ceil, copysign, cos, degrees, exp, floor,
    hypot, inf, isfinite, isinf, isnan, log, log2, log10, nan, pi, pow, radians, sin, sqrt, tan,
    trunc)
def is_nan(x: f64) -> bool:
    return isnan(x)
def is_inf(x: f64) -> bool:
    return isinf(x)
def is_finite(x: f64) -> bool:
    return isfinite(x)
def run_both(x: f64) -> f64:
    return sin(x) + cos(x)
def run_twice(x: f64) -> f64:
    return 2 * pi + x
",
    );
    for (name, _) in &one[..18] {
        source += &format!("def run_{name}(x: f64) -> f64:\n    return {name}(x)\n");
    }
    for (name, _) in two {
        source += &format!("def run_{name}(x: f64, y: f64) -> f64:\n    return {name}(x, y)\n");
    }
    let mut host = compile(&[("test", &source)], "test");
    let mut all = EDGES.to_vec();
    all.extend((0..40).map(|i| f64::from(i).mul_add(0.37, -7.0)));
    for x in all {
        for (name, want) in one {
            let ours = host.f64(&format!("run_{name}"), &[x]);
            let want = want(x);
            // A sum loses places where its parts cancel.
            let close = name == "both" && (ours - want).abs() < 1e-15;
            assert!(
                close || near(ours, want),
                "{name}({x}) is {want}, not {ours}"
            );
        }
        for (name, want) in [
            ("is_nan", x.is_nan()),
            ("is_inf", x.is_infinite()),
            ("is_finite", x.is_finite()),
        ] {
            let ours = host.call(name, &[Val::F64(x.into())]).expect("no trap");
            assert_eq!(ours.and_then(|x| x.i32()), Some(want.into()), "{name}({x})");
        }
        for y in EDGES {
            for (name, want) in two {
                let ours = host.f64(&format!("run_{name}"), &[x, y]);
                let want = want(x, y);
                assert!(near(ours, want), "{name}({x}, {y}) is {want}, not {ours}");
            }
        }
    }
}

#[test]
fn functions_work_on_every_kind_of_number() {
    let source = "
from math import e, floor, inf, nan, pi, sin, tau
from math import log as ln

def ints(a: i32, b: i32) -> i32:
    return min(a, b, 100) * 1000 + max(a, b) * 10 + abs(a - b) + clamp(a, -1, 1)

def small(a: i8) -> i8:
    return abs(a)

def single() -> f32:
    x: f32 = pi
    return max(sin(x / 2), 0.25) + abs(-x)

def nans(x: f64) -> bool:
    lost = min(x, nan)
    return lost != lost and max(nan, x) != max(nan, x) and round(2.5) == 2.0

def constants() -> f64:
    log.info(\"both logs work\")
    return ln(e) + tau / pi + (1.0 if inf > 1e300 else 0.0)

def arrays(v: Vec3) -> f64:
    m: Mat3 = [v, -v, v * 2.0]
    m = clamp(m, -1.0, vec3(1.0, 2.0, 3.0))
    found = max(abs(m), sin(v), 0.5)
    whole: Vec3 = floor([0.5, 1.5, 2.5])
    return found[2, 2] * 100.0 + found[0, 0] * 10.0 + dot(whole, vec3(1.0, 1.0, 1.0))

def larger() -> f64:
    m: Mat6 = eye()
    m = abs(m * -3.0)
    return m[5, 5] + m[0, 1]
";
    let mut host = compile(&[("test", source)], "test");
    let int = |x| Val::I32(x);
    let ran = host.call("ints", &[int(-3), int(7)]).expect("no trap");
    assert_eq!(ran.and_then(|x| x.i32()), Some(-3000 + 70 + 10 - 1));
    let ran = host.call("small", &[int(-128)]).expect("no trap");
    assert_eq!(ran.and_then(|x| x.i32()), Some(-128));
    let ran = host.call("single", &[]).expect("no trap");
    let ran: f32 = ran.and_then(|x| x.f32()).expect("an f32").into();
    assert_eq!(ran, 1.0 + std::f32::consts::PI);
    let ran = host.call("nans", &[Val::F64(1.0.into())]).expect("no trap");
    assert_eq!(ran.and_then(|x| x.i32()), Some(1));
    assert_eq!(host.f64("constants", &[]), 4.0);
    assert_eq!(host.f64("larger", &[]), 3.0);
    let v = host.put(&[0.25_f64, -8.0, 2.0].map(f64::to_le_bytes).concat());
    let ran = host.call("arrays", &[int(v as i32)]).expect("no trap");
    let ran: f64 = ran.and_then(|x| x.f64()).expect("an f64").into();
    assert_eq!(ran, 300.0 + 5.0 + 3.0);
}

#[test]
fn bad_calls_are_refused() {
    let head = "from math import log, pi, sin\ndef f(x: f64, n: i32, u: u8, v: Vec3) -> None:\n";
    for (line, message) in [
        (
            "y = cos(x)",
            "no function is named `cos`; write `from math import cos`",
        ),
        (
            "y = tau",
            "nothing is named `tau`; write `from math import tau`",
        ),
        ("y = sin(n)", "`sin` works on floats, not on `i32`"),
        ("y = round(n)", "`round` works on floats, not on `i32`"),
        ("y = sin(x, x)", "`sin` takes 1 unnamed argument"),
        ("y = min(x)", "`min` takes 2 or more unnamed arguments"),
        ("y = max(x, n)", "expected `f64`, found `i32`"),
        ("y = abs(u)", "a `u8` is never negative"),
        ("y = abs(True)", "`abs` does not work on `bool`"),
        ("y = pi(x)", "`pi` is a constant, not a function"),
        ("y = sin", "a function can only be called"),
        (
            "y = max(v, eye6())",
            "`max` does not work on `Vec3` and `Mat6`",
        ),
        (
            "log.info(\"x\")",
            "`log` is the logarithm here; to log too, write `from math import log as ln`",
        ),
    ] {
        let source = format!("{head}    {line}\ndef eye6() -> Mat6:\n    return eye()\n");
        assert_eq!(errors(&source), [format!("3: {message}")], "{line}");
    }
    assert_eq!(
        errors("from math import cbrt\n"),
        ["1: `math` has no `cbrt`"]
    );
    assert_eq!(
        errors("from math import sin\ndef sin() -> None:\n    pass\n"),
        ["1: `sin` is both imported and defined here"]
    );
}

/// One is not the compiler's.
#[test]
fn a_module_can_be_named_math() {
    let files = [
        ("math", "def sin(x: f64) -> f64:\n    return x + 1.0\n"),
        (
            "test",
            "from math import sin\ndef f(x: f64) -> f64:\n    return sin(x)\n",
        ),
    ];
    let mut host = compile(&files, "test");
    assert_eq!(host.f64("f", &[1.0]), 2.0);
}
