//! What turns one type into another: enums, bytes, times, and whole arrays.

mod common;

use common::{Host, Running, Step, compile, errors};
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

/// Calls a function that returns through memory, and reads `size` bytes.
fn bytes(host: &mut Host, name: &str, args: &[Val], size: usize) -> Vec<u8> {
    let to = host.alloc(size);
    let args = [&[Val::I32(to as i32)], args].concat();
    host.call(name, &args).expect("no trap");
    host.read(to, size)
}

#[test]
fn enums_and_numbers() {
    let source = "
class Mode(Enum):
    SAFE = auto()
    DETUMBLE = auto()
    POINT = 7
    BURN = auto()

class Wide(Enum):
    A = 3
    B = 300

def number(m: Mode) -> i32:
    return i32(m) * 10

def constant() -> u8:
    return u8(Mode.BURN)

def mode(x: i32) -> i64:
    m = Mode(x)
    if m is None:
        return -1
    return i64(m)

def wide(x: u8) -> i64:
    match Wide(x):
        case None:
            return -1
        case m:
            return i64(m)

def flag(x: bool) -> u16:
    return u16(x) + u16(True)
";
    let mut host = run(source);
    assert_eq!(int(&mut host, "number", &[Val::I32(7)]), 70);
    assert_eq!(int(&mut host, "constant", &[]), 8);
    for x in [i32::MIN, -1, 0, 1, 2, 3, 6, 7, 8, 9, 257, i32::MAX] {
        let want = if [1, 2, 7, 8].contains(&x) { x } else { -1 };
        assert_eq!(
            int(&mut host, "mode", &[Val::I32(x)]),
            i64::from(want),
            "{x}"
        );
    }
    // 300 is 44 in a `u8`, which must not find it.
    for (x, want) in [(3, 3), (44, -1), (0, -1)] {
        assert_eq!(int(&mut host, "wide", &[Val::I32(x)]), want, "{x}");
    }
    assert_eq!(int(&mut host, "flag", &[Val::I32(1)]), 2);
    assert_eq!(int(&mut host, "flag", &[Val::I32(0)]), 1);
}

#[test]
fn an_enum_can_have_many_members() {
    let members: String = (0..500)
        .map(|i| format!("    M{i} = {}\n", i * 3))
        .collect();
    let source = format!(
        "class Many(Enum):\n{members}\ndef f(x: u32) -> bool:\n    return Many(x) is not None\n"
    );
    let mut host = run(&source);
    for x in [0, 1, 2, 3, 750, 1496, 1497, 1498, 1500] {
        let want = x < 1500 && x % 3 == 0;
        assert_eq!(int(&mut host, "f", &[Val::I32(x)]), i64::from(want), "{x}");
    }
}

#[test]
fn numbers_and_their_bytes() {
    let mut source = String::new();
    for (ty, size) in [("u16", 2), ("i32", 4), ("u64", 8), ("f32", 4), ("f64", 8)] {
        for order in ["le", "be"] {
            source += &format!(
                "def to_{order}_{ty}(x: {ty}) -> Array[u8, Literal[{size}]]:\n    \
                     return x.to_{order}_bytes()\n\
                 def from_{order}_{ty}(b: Slice[u8]) -> {ty}:\n    \
                     return {ty}.from_{order}_bytes(b[1:])\n"
            );
        }
    }
    source += "
def bits(x: f32) -> u32:
    return x.to_bits() ^ 1

def again(x: f64) -> f64:
    return f64.from_bits(x.to_bits() + 1)

def packet(id: u8, x: i16) -> Array[u8, Literal[4]]:
    out: Array[u8, Literal[4]] = [id, 0, 0, 0]
    b = x.to_be_bytes()
    out[1] = b[0]
    out[2] = b[1]
    out[-1] = out[0] ^ out[1] ^ out[2]
    return out
";
    let mut host = run(&source);
    let mut check = |ty: &str, x: Val, le: &[u8]| {
        let be: Vec<u8> = le.iter().rev().copied().collect();
        for (order, want) in [("le", le), ("be", &be[..])] {
            let found = bytes(
                &mut host,
                &format!("to_{order}_{ty}"),
                std::slice::from_ref(&x),
                le.len(),
            );
            assert_eq!(found, want, "{ty}.to_{order}_bytes");
            // One byte along, so that nothing is aligned.
            let at = host.put(&[&[9], want].concat());
            let args = [Val::I32(at as i32), Val::I32(want.len() as i32 + 1)];
            let name = format!("from_{order}_{ty}");
            let found = host.call(&name, &args).expect("no trap").expect("a result");
            assert_eq!(format!("{found:?}"), format!("{x:?}"), "{name}");
            let short = [Val::I32(at as i32), Val::I32(want.len() as i32)];
            assert!(host.call(&name, &short).is_err(), "{name} of too few");
        }
    };
    check("u16", Val::I32(0xABCD), &0xABCD_u16.to_le_bytes());
    check("i32", Val::I32(-123_456), &(-123_456_i32).to_le_bytes());
    check("u64", Val::I64(-2), &(u64::MAX - 1).to_le_bytes());
    check("f32", Val::F32(1.1_f32.into()), &1.1_f32.to_le_bytes());
    check("f64", Val::F64((-1e-9).into()), &(-1e-9_f64).to_le_bytes());
    let found = int(&mut host, "bits", &[Val::F32(1.5_f32.into())]);
    assert_eq!(found as u32, 1.5_f32.to_bits() ^ 1);
    assert_eq!(host.f64("again", &[1.0]), 1.0 + f64::EPSILON);
    let found = bytes(&mut host, "packet", &[Val::I32(5), Val::I32(-2)], 4);
    assert_eq!(found, [5, 0xFF, 0xFE, 5 ^ 0xFF ^ 0xFE]);
}

#[test]
fn whole_arrays_convert() {
    let source = "
def narrow(v: Vec3) -> Array[f32, Literal[3]]:
    return f32(v)

def round_trip(v: Vec3) -> f64:
    w = f64(i8(v * 2.0))
    m: Mat3 = [w, w, w]
    return f64(f32(m))[2, 0] + w[1] + f64(v)[2]
";
    let mut host = run(source);
    let v = host.put(&[0.1_f64, -200.0, 3.0].map(f64::to_le_bytes).concat());
    let found = bytes(&mut host, "narrow", &[Val::I32(v as i32)], 12);
    assert_eq!(found, [0.1_f32, -200.0, 3.0].map(f32::to_le_bytes).concat());
    let found = host
        .call("round_trip", &[Val::I32(v as i32)])
        .expect("no trap");
    let found = found.and_then(|x| x.f64()).map(f64::from);
    assert_eq!(found, Some(0.0 - 128.0 + 3.0));
}

#[test]
fn times() {
    let source = "
SHORT: Duration = millis(20)
LONG = seconds(1.5) + SHORT

def passed(now: Timestamp, last: Timestamp) -> f64:
    return (now - last).seconds()

def later(now: Timestamp, x: f64) -> Timestamp:
    return seconds(x) + now

def is_late(now: Timestamp, last: Timestamp) -> bool:
    return seconds(0) <= now - last > LONG

def parts(x: i64) -> i64:
    d = -micros(x)
    d -= millis(1)
    return d.millis() * 1000000 + (d - millis(d.millis())).micros()

def constant() -> i64:
    return LONG.micros()
";
    let mut host = run(source);
    let i64_ = |x: i64| Val::I64(x);
    let late = [i64_(3_000_000), i64_(1_000_000)];
    let passed = host.call("passed", &late).expect("no trap");
    assert_eq!(passed.and_then(|x| x.f64()).map(f64::from), Some(2.0));
    assert_eq!(int(&mut host, "is_late", &late), 1);
    assert_eq!(int(&mut host, "is_late", &[i64_(1_520_000), i64_(0)]), 0);
    for (x, micros) in [
        (0.5, 500_000),
        (-0.000_001_4, -1),
        (0.000_002_5, 2),
        (f64::NAN, 0),
        (1e300, i64::MAX),
    ] {
        let want = 7_i64.wrapping_add(micros);
        let ours = int(&mut host, "later", &[i64_(7), Val::F64(x.into())]);
        assert_eq!(ours, want, "{x}");
    }
    // Both round down.
    assert_eq!(int(&mut host, "parts", &[i64_(1_500)]), -3_000_000 + 500);
    assert_eq!(int(&mut host, "constant", &[]), 1_520_000);
}

#[test]
fn a_system_uses_durations() {
    let source = "
class In(Frame):
    n: u32

class Out(Frame):
    waited: Duration
    late: bool

class Memory(State):
    first: Timestamp | None = None
    longest: Duration = seconds(0)

@system
def watch(ctx: Mut[Ctx[Memory]], *, x: In, timeout: Duration = seconds(0.25)) -> Out:
    first = ctx.state.first
    if first is None:
        first = ctx.now
        ctx.state.first = first
    waited = ctx.now - first
    if waited > ctx.state.longest:
        ctx.state.longest = waited
    log.info(\"waited\", time=waited)
    return Out(waited=waited, late=waited > timeout)
";
    let mut host = run(source);
    let running = Running::new(&mut host, "watch");
    let sample = [0_u8; 16];
    for (now, waited, late) in [
        (1_000, 0_i64, 0_u8),
        (251_000, 250_000, 0),
        (251_001, 250_001, 1),
    ] {
        let Step::Wrote(out) = running.step(&mut host, now, &[Some(&sample)]) else {
            panic!("it publishes a frame");
        };
        assert_eq!(out[8..16], waited.to_le_bytes());
        assert_eq!(out[16], late);
    }
    let system = host.system("watch");
    let ty = |field: &str| {
        let output = system.output.as_ref().expect("an output");
        let mut fields = output.fields.iter();
        let field = fields.find(|found| found.name == field).expect("the field");
        format!("{:?}", field.ty)
    };
    assert_eq!(ty("waited"), "Scalar(\"i64\")");
}

#[test]
fn bad_conversions_are_refused() {
    let head = "class Mode(Enum):\n    A = 1\n\n";
    for (code, text) in [
        ("x = Mode(1.5)", "takes an integer, not a `f64`"),
        ("x = Mode()", "takes one unnamed argument"),
        ("x: Mode = Mode(1)", "expected `Mode`, found `Mode | None`"),
        ("x = f64(Mode.A)", "does not convert"),
        ("x = f64(True)", "does not convert"),
        ("x = u8(\"1\")", "does not convert"),
        ("x = u16.from_be_bytes(b\"abc\")", "a `u16` is 2 bytes"),
        ("x = u16.from_bits(1)", "`u16` has no `from_bits`"),
        ("x = f32.from_bits(u64(1))", "expected `u32`"),
        ("x = (1).to_bits()", "`i64` has no `to_bits`"),
        ("x = (1.5).to_le_bytes(2)", "takes no arguments"),
        (
            "x = seconds(1) * 2",
            "expected `Duration`, found an integer",
        ),
        (
            "n = 2.0\n    x = seconds(1) * n",
            "does not work on `Duration` and `f64`",
        ),
        (
            "x = seconds(1) / seconds(2)",
            "`/` does not work on `Duration`",
        ),
        ("x = millis(0.5)", "expected `i64`"),
        ("x = f\"{seconds(1)}\"", "cannot go in text"),
        ("x = seconds(1).hours()", "`Duration` has no `hours`"),
        ("x = seconds(1) + 5", "expected `Duration`"),
    ] {
        let found = errors(&format!("{head}def f() -> None:\n    {code}\n"));
        assert_eq!(found.len(), 1, "{code}: {found:#?}");
        assert!(found[0].contains(text), "{code}: {found:#?}");
    }
    for (body, text) in [
        ("A = 1\n    B = -1", "an unsigned integer or `auto()`"),
        ("A = 2\n    B = 1\n    C = auto()\n    D = 3", "two members"),
    ] {
        let found = errors(&format!("class E(Enum):\n    {body}\n"));
        assert_eq!(found.len(), 1, "{body}: {found:#?}");
        assert!(found[0].contains(text), "{body}: {found:#?}");
    }
}
