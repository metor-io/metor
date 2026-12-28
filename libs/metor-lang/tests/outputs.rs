//! Systems that publish several frames.

mod common;

use common::{Host, Running, Step, compile, errors};

const FRAMES: &str = "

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

fn small(now: i64, n: i64) -> Vec<u8> {
    [now, n].map(i64::to_le_bytes).concat()
}

fn large(now: i64, v: [f64; 3], flag: bool) -> Vec<u8> {
    let mut bytes = now.to_le_bytes().to_vec();
    bytes.extend(v.map(f64::to_le_bytes).concat());
    bytes.extend(u64::from(flag).to_le_bytes());
    bytes
}

#[test]
fn outputs_publish_at_their_own_rates() {
    let source = "
class Count(State):
    n: i64 = 0

@system
def split(
    ctx: Mut[Ctx[Count]],
    left: Mut[Output[Small]],
    slow: Mut[Output[Large]],
    burst: Mut[Output[Small, Literal[3]]],
    *,
    x: In,
    scale: i64 = 2,
) -> None:
    ctx.state.n += 1
    left.write(Small(n=x.n * scale))
    if ctx.state.n % 2 == 0:
        slow.write(Large(v=[1.0, 2.0, 3.0], flag=True))
    for i in range(x.n):
        burst.write(Small(n=i))
";
    let mut host = run(source);
    let system = host.system("split");
    let outputs: Vec<_> = system
        .outputs
        .iter()
        .map(|o| (o.name.as_deref(), o.frame.name.as_str(), o.depth))
        .collect();
    let want = [
        (Some("left"), "Small", 1),
        (Some("slow"), "Large", 1),
        (Some("burst"), "Small", 3),
    ];
    assert_eq!(outputs, want);
    assert_eq!(system.params.len(), 1, "outputs are not parameters");
    let running = Running::new(&mut host, "split");
    assert_eq!(running.step(&mut host, 1, &[None]), Step::Waiting);
    // What an earlier step wrote must not be published again.
    for (now, n, dropped) in [(2, 5, 2), (3, 2, 0), (4, 0, 0), (5, 3, 0)] {
        let slow = match now % 2 {
            1 => vec![large(now, [1.0, 2.0, 3.0], true)],
            _ => vec![],
        };
        let burst = (0..n.min(3)).map(|i| small(now, i)).collect();
        let want = vec![vec![small(now, n * 2)], slow, burst];
        let step = running.step(&mut host, now, &[Some(&input(n))]);
        assert_eq!(step, Step::WroteEach(want), "{now}");
        assert_eq!(running.dropped(&host), [0, 0, dropped], "{now}");
    }
}

#[test]
fn write_copies_the_frame_and_says_if_it_fit() {
    let source = "
def fill[N: int](out: Mut[Output[Small, N]], first: Small) -> i64:
    n: i64 = 0
    while out.write(first):
        n += 1
    return n

def one(out: Mut[Output[Small]], now: Timestamp) -> bool:
    return out.write(Small(timestamp=now, n=7))

@system
def f(
    ctx: Ctx, a: Mut[Output[Small, Literal[4]]], b: Mut[Output[Small]], c: Mut[Output[In]], *, x: In, y: In | None
) -> None:
    frame = Small(n=x.n)
    b.write(frame)
    frame.n += 1
    a.write(frame)
    count = fill(a, frame)
    if y is not None:
        c.write(y)
    else:
        c.write(In(n=count))
    if not one(b, ctx.now):
        c.write(In(n=99))
";
    let mut host = run(source);
    let running = Running::new(&mut host, "f");
    let a = vec![small(9, 6); 4];
    let step = running.step(&mut host, 9, &[Some(&input(5)), None]);
    let want = vec![a.clone(), vec![small(9, 5)], vec![small(9, 3)]];
    assert_eq!(step, Step::WroteEach(want));
    // `fill` tries once more than there is room for.
    assert_eq!(running.dropped(&host), [1, 1, 1]);
    let y = small(4, 8);
    let step = running.step(&mut host, 9, &[Some(&input(5)), Some(&y)]);
    assert_eq!(step, Step::WroteEach(vec![a, vec![small(9, 5)], vec![y]]));
}

#[test]
fn a_returned_frame_is_an_output_too() {
    let source = "
@system
def maybe(ctx: Ctx, *, x: In) -> Small | None:
    return Small(n=x.n) if x.n > 0 else None
";
    let mut host = run(source);
    let system = host.system("maybe");
    assert_eq!(
        (&system.outputs[0].name, system.outputs[0].depth),
        (&None, 1)
    );
    let running = Running::new(&mut host, "maybe");
    for (n, want) in [(4, Step::Wrote(small(9, 4))), (0, Step::Silent)] {
        assert_eq!(running.step(&mut host, 9, &[Some(&input(n))]), want);
    }
}

#[test]
fn a_trap_ends_the_step() {
    let source = "
@system
def divide(ctx: Ctx, a: Mut[Output[Small]], *, x: In) -> None:
    a.write(Small(n=1))
    a.write(Small(n=1 // x.n))
";
    let mut host = run(source);
    let running = Running::new(&mut host, "divide");
    let step = running.step(&mut host, 1, &[Some(&input(0))]);
    assert_eq!(step, Step::Trapped);
}

/// Declares a system with `count` outputs, which writes to every third.
fn many(count: usize) -> String {
    let params: String = (0..count)
        .map(|i| format!(", o{i}: Mut[Output[Small]]"))
        .collect();
    let writes: String = (0..count)
        .step_by(3)
        .map(|i| format!("    o{i}.write(Small(n={i}))\n"))
        .collect();
    format!("\n@system\ndef many(ctx: Ctx{params}) -> None:\n{writes}")
}

#[test]
fn a_system_can_have_16_outputs() {
    let mut host = run(&many(16));
    let running = Running::new(&mut host, "many");
    let want = (0..16).map(|i| match i % 3 {
        0 => vec![small(5, i)],
        _ => vec![],
    });
    let step = running.step(&mut host, 5, &[]);
    assert_eq!(step, Step::WroteEach(want.collect()));
    let found = errors(&format!("{FRAMES}{}", many(17)));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(found[0].contains("at most 16 outputs"), "{found:#?}");
}

#[test]
fn bad_outputs_are_refused() {
    let system = |params: &str, returns: &str, body: &str| {
        format!("{FRAMES}\n@system\ndef f(ctx: Ctx, {params}) -> {returns}:\n    {body}\n")
    };
    for (params, returns, body, text) in [
        (
            "a: Output[Small]",
            "None",
            "pass",
            "an output is a `Mut[Output[Small]]`",
        ),
        (
            "a: Own[Output[Small]]",
            "None",
            "pass",
            "an output is a `Mut[",
        ),
        (
            "*, a: Mut[Output[Small]]",
            "None",
            "pass",
            "come before the `*`",
        ),
        ("a: Mut[Output[i32]]", "None", "pass", "`i32` is not one"),
        (
            "a: Mut[Output[Small | None]]",
            "None",
            "pass",
            "`Small | None` is not one",
        ),
        (
            "log: Mut[Output[Small]]",
            "None",
            "pass",
            "metor adds a port",
        ),
        (
            "a: Mut[Output[Small, Literal[0]]]",
            "None",
            "pass",
            "expected a size",
        ),
        (
            "a: Mut[Output[Small]]",
            "Small",
            "return Small(n=1)",
            "returns nothing",
        ),
        ("x: In", "None", "pass", "follow a `*`"),
        (
            "*, x: In",
            "tuple[Small, Small]",
            "return (Small(n=1), Small(n=1))",
            "take `Mut[Output[..]]`",
        ),
        (
            "a: Mut[Output[Small]]",
            "None",
            "a.write(Large(v=[1.0, 2.0, 3.0], flag=True))",
            "expected `Small`",
        ),
        (
            "a: Mut[Output[Small]]",
            "None",
            "a.write()",
            "takes one unnamed argument",
        ),
        (
            "a: Mut[Output[Small]]",
            "None",
            "a.send(Small(n=1))",
            "has no `send`",
        ),
        (
            "a: Mut[Output[Small]]",
            "None",
            "b = copy(a)",
            "cannot be copied",
        ),
        ("a: Mut[Output[Small]]", "None", "b = a", "borrow"),
        (
            "a: Mut[Output[Small]]",
            "None",
            "n = len(a)",
            "`Output[Small]`",
        ),
    ] {
        let found = errors(&system(params, returns, body));
        assert_eq!(found.len(), 1, "{params} {body}: {found:#?}");
        assert!(found[0].contains(text), "{params} {body}: {found:#?}");
    }
    let helper = format!(
        "{FRAMES}\ndef f(a: Output[Small]) -> None:\n    a.write(Small(timestamp=Timestamp(0), n=1))\n"
    );
    let found = errors(&helper);
    assert!(
        found[0].contains("declare it `Mut[Output[Small]]`"),
        "{found:#?}"
    );
}
