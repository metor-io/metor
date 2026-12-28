//! Systems that publish several frames.

mod common;

use common::{Host, Running, Step, compile, errors};

const FRAMES: &str = "
from dataclasses import dataclass

class In(Frame):
    n: i64

class Small(Frame):
    n: i64

class Large(Frame):
    v: Vec3
    flag: bool
";

fn run(source: &str) -> Host {
    compile(&[("test", &format!("{FRAMES}{source}"))], "test")
}

fn input(n: i64) -> Vec<u8> {
    [0, n].map(i64::to_le_bytes).concat()
}

fn small(now: i64, n: i64) -> Option<Vec<u8>> {
    Some([now, n].map(i64::to_le_bytes).concat())
}

fn large(now: i64, v: [f64; 3], flag: bool) -> Option<Vec<u8>> {
    let mut bytes = now.to_le_bytes().to_vec();
    bytes.extend(v.map(f64::to_le_bytes).concat());
    bytes.extend(u64::from(flag).to_le_bytes());
    Some(bytes)
}

#[test]
fn a_dataclass_publishes_each_frame() {
    let source = "
class Count(State):
    n: i64 = 0

@dataclass
class Out:
    left: Small
    slow: Large | None
    right: Small

@system
def split(ctx: Mut[Ctx[Count]], *, x: In) -> Out:
    ctx.state.n += 1
    slow: Large | None = None
    if ctx.state.n % 2 == 0:
        slow = Large(v=[1.0, 2.0, 3.0], flag=True)
    return Out(Small(n=x.n), slow, right=Small(n=-x.n))
";
    let mut host = run(source);
    let system = host.system("split");
    let names: Vec<_> = system
        .outputs
        .iter()
        .map(|output| (output.name.as_deref(), output.frame.name.as_str()))
        .collect();
    let want = [
        (Some("left"), "Small"),
        (Some("slow"), "Large"),
        (Some("right"), "Small"),
    ];
    assert_eq!(names, want);
    let running = Running::new(&mut host, "split");
    assert_eq!(running.step(&mut host, 1, &[None]), Step::Waiting);
    for (now, n) in [(2, 5), (3, 6), (4, 7)] {
        let slow = match now {
            3 => large(now, [1.0, 2.0, 3.0], true),
            _ => None,
        };
        let want = vec![small(now, n), slow, small(now, -n)];
        let step = running.step(&mut host, now, &[Some(&input(n))]);
        assert_eq!(step, Step::WroteEach(want), "{now}");
    }
}

#[test]
fn the_whole_result_can_be_none() {
    let source = "
@dataclass
class Out:
    a: Small | None = None
    b: Large | None = None

@system
def pick(ctx: Ctx, *, x: In) -> Out | None:
    if x.n < 0:
        return None
    out = Out()
    if x.n % 2 == 1:
        out.a = Small(n=x.n)
    if x.n >= 2:
        out.b = Large(v=[0.0, 0.0, 1.0], flag=False)
    return out

@dataclass
class One:
    only: Small

@system
def one(ctx: Ctx, *, x: In) -> One | None:
    return One(Small(n=x.n)) if x.n > 0 else None
";
    let mut host = run(source);
    let running = Running::new(&mut host, "pick");
    let b = large(9, [0.0, 0.0, 1.0], false);
    // What an earlier step wrote must not be published again.
    for (n, want) in [
        (3, [small(9, 3), b.clone()]),
        (-1, [None, None]),
        (0, [None, None]),
        (1, [small(9, 1), None]),
        (2, [None, b]),
    ] {
        let step = running.step(&mut host, 9, &[Some(&input(n))]);
        assert_eq!(step, Step::WroteEach(want.to_vec()), "{n}");
    }
    let running = Running::new(&mut host, "one");
    for (n, want) in [(4, small(9, 4)), (0, None)] {
        let step = running.step(&mut host, 9, &[Some(&input(n))]);
        assert_eq!(step, Step::WroteEach(vec![want]), "{n}");
    }
}

#[test]
fn a_trap_publishes_nothing() {
    let source = "
@dataclass
class Out:
    a: Small
    b: Small

@system
def divide(ctx: Ctx, *, x: In) -> Out:
    return Out(Small(n=1), Small(n=1 // x.n))
";
    let mut host = run(source);
    let running = Running::new(&mut host, "divide");
    let step = running.step(&mut host, 1, &[Some(&input(0))]);
    assert_eq!(step, Step::Trapped);
}

/// Declares a system with `count` outputs, which publishes every third.
fn many(count: usize) -> String {
    let fields: String = (0..count)
        .map(|i| format!("    f{i}: Small | None = None\n"))
        .collect();
    let sets: String = (0..count)
        .step_by(3)
        .map(|i| format!("    out.f{i} = Small(n={i})\n"))
        .collect();
    format!(
        "\n@dataclass\nclass Out:\n{fields}\n\
         @system\ndef many(ctx: Ctx) -> Out:\n    out = Out()\n{sets}    return out\n"
    )
}

#[test]
fn a_system_can_have_32_outputs() {
    let mut host = run(&many(32));
    let running = Running::new(&mut host, "many");
    let want = (0..32).map(|i| if i % 3 == 0 { small(5, i) } else { None });
    let step = running.step(&mut host, 5, &[]);
    assert_eq!(step, Step::WroteEach(want.collect()));
    let found = errors(&format!("{FRAMES}{}", many(33)));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(found[0].contains("1 to 32 outputs"), "{found:#?}");
}

#[test]
fn other_results_are_refused() {
    for (class, returns, text) in [
        ("    a: Small\n    n: i32", "Out", "`Out.n` is a `i32`"),
        (
            "    a: Small\n    n: i32",
            "Out | None",
            "`Out.n` is a `i32`",
        ),
        (
            "    a: Small\n    more: Inner",
            "Out",
            "`Out.more` is a `Inner`",
        ),
        ("    log: Small", "Out", "a port that metor adds"),
        ("    pass", "Out", "1 to 32 outputs"),
        ("    a: Small", "tuple[Small, Small]", "a dataclass of them"),
        (
            "    a: Small",
            "Array[Small, Literal[2]]",
            "a dataclass of them",
        ),
        ("    a: Small", "Quat", "is a `f64`"),
        ("    a: Small", "Kept", "a dataclass of them"),
        ("    a: Small", "i32", "a dataclass of them"),
    ] {
        let source = format!(
            "{FRAMES}
class Kept(State):
    n: i32 = 0

@dataclass
class Inner:
    a: Small

@dataclass
class Out:
{class}

@system
def f(ctx: Ctx, *, x: In) -> {returns}:
    while True:
        pass
"
        );
        let found = errors(&source);
        assert_eq!(found.len(), 1, "{class} {returns}: {found:#?}");
        assert!(found[0].contains(text), "{class} {returns}: {found:#?}");
    }
}
