//! Systems that read every sample of an input, and loops over what is not
//! `Copy`.

mod common;

use common::{Host, Running, Step, compile, errors};

const FRAMES: &str = "

class In(Frame):
    n: i64

class Out(Frame):
    n: i64

class Block(Frame):
    xs: Array[i64, Literal[2]]
    tag: u8
";

fn run(source: &str) -> Host {
    compile(&[("test", &format!("{FRAMES}{source}"))], "test")
}

fn frame(now: i64, n: i64) -> Vec<u8> {
    [now, n].map(i64::to_le_bytes).concat()
}

fn block(xs: [i64; 2], tag: i64) -> Vec<u8> {
    [0, xs[0], xs[1], tag].map(i64::to_le_bytes).concat()
}

#[test]
fn drain_reads_every_sample_once() {
    let source = "
@system
def digits(ctx: Ctx, *, x: Mut[Input[In]], also: In | None, base: i64 = 10) -> Out:
    all: i64 = 0
    samples = x.drain()
    for sample in samples:
        all = all * base + sample.n
    if also is not None:
        all += also.n
    # There are none left.
    return Out(n=all * 100 + i64(len(samples)) * 10 + i64(len(x.drain())))
";
    let mut host = run(source);
    let system = host.system("digits");
    let inputs: Vec<_> = system
        .inputs
        .iter()
        .map(|i| (i.name.as_str(), i.queue, i.required))
        .collect();
    assert_eq!(inputs, [("x", true, false), ("also", false, false)]);
    assert_eq!(system.params.len(), 1, "an input is not a parameter");
    let running = Running::new(&mut host, "digits");
    for (now, sent, want) in [
        (1, &[][..], 0),
        (2, &[1, 2, 3], 12330),
        (3, &[], 0),
        (4, &[7], 710),
    ] {
        for n in sent {
            running.send(0, &frame(now, *n));
        }
        let step = running.step(&mut host, now, &[None, None]);
        assert_eq!(step, Step::Wrote(frame(now, want)));
        assert_eq!(running.unread(0), 0);
    }
    running.send(0, &frame(5, 1));
    let also = frame(5, 4);
    let step = running.step(&mut host, 5, &[None, Some(&also)]);
    assert_eq!(step, Step::Wrote(frame(5, 510)));
}

#[test]
fn samples_stay_until_they_are_read() {
    let source = "
class Count(State):
    n: i64 = 0

@system
def every_third(ctx: Mut[Ctx[Count]], *, x: Mut[Input[In]]) -> Out | None:
    ctx.state.n += 1
    if ctx.state.n % 3 != 0:
        return None
    return Out(n=i64(len(x.drain())))
";
    let mut host = run(source);
    let running = Running::new(&mut host, "every_third");
    for now in 1..=6 {
        running.send(0, &frame(now, now));
        let want = match now % 3 {
            0 => Step::Wrote(frame(now, 3)),
            _ => Step::Silent,
        };
        assert_eq!(running.step(&mut host, now, &[None]), want);
        assert_eq!(running.unread(0), (now % 3) as usize);
    }
}

#[test]
fn latest_leaves_the_newest_unread() {
    let source = "
@system
def newest(ctx: Ctx, *, x: Mut[Input[In]], all: bool = False) -> Out:
    n: i64 = -1
    last = x.latest()
    if last is not None:
        n = last.n * 10
    again = x.latest()
    if again is not None:
        n += 1
    if all:
        n += i64(len(x.drain())) * 5
        if x.latest() is None:
            n += 1000
    return Out(n=n)
";
    let mut host = run(source);
    let running = Running::new(&mut host, "newest");
    let mut step = |now, want| {
        let step = running.step(&mut host, now, &[None]);
        assert_eq!(step, Step::Wrote(frame(now, want)));
    };
    step(1, -1);
    for n in [3, 4, 5] {
        running.send(0, &frame(2, n));
    }
    step(2, 51);
    assert_eq!(running.unread(0), 1);
    step(3, 51);
    running.set_param(&mut host, "all", &[1]);
    let step = running.step(&mut host, 4, &[None]);
    assert_eq!(step, Step::Wrote(frame(4, 1056)));
    assert_eq!(running.unread(0), 0);
}

#[test]
fn functions_take_inputs() {
    let source = "
def fresh(x: Mut[Input[In]]) -> Slice[In]:
    return x.drain()

def size[T](x: Mut[Input[T]]) -> usize:
    return len(x.drain())

@system
def f(ctx: Ctx, *, x: Mut[Input[In]], y: Mut[Input[Block]]) -> Out:
    all = fresh(x)
    return Out(n=all[0].n * 100 + all[-1].n * 10 + i64(size(y)))
";
    let mut host = run(source);
    let running = Running::new(&mut host, "f");
    running.send(0, &frame(1, 4));
    running.send(0, &frame(1, 2));
    running.send(1, &block([1, 2], 3));
    let step = running.step(&mut host, 1, &[None, None]);
    assert_eq!(step, Step::Wrote(frame(1, 421)));
    // Indexing what is not there traps.
    assert_eq!(running.step(&mut host, 2, &[None, None]), Step::Trapped);
}

#[test]
fn a_waiting_system_keeps_its_samples() {
    let source = "
@system
def f(ctx: Ctx, *, x: Mut[Input[In]], go: In) -> Out:
    return Out(n=i64(len(x.drain())) + go.n)
";
    let mut host = run(source);
    let running = Running::new(&mut host, "f");
    let go = frame(3, 10);
    for now in 1..3 {
        running.send(0, &frame(now, 1));
        assert_eq!(running.step(&mut host, now, &[None, None]), Step::Waiting);
    }
    let step = running.step(&mut host, 3, &[None, Some(&go)]);
    assert_eq!(step, Step::Wrote(frame(3, 12)));
}

#[test]
fn loops_borrow_what_is_not_copy() {
    let source = "
from dataclasses import dataclass

@dataclass
class Item:
    n: i64
    xs: FixedList[i64, Literal[4]]

    def total(self) -> i64:
        t = self.n
        for x in self.xs:
            t += x
        return t

def item(n: i64) -> Item:
    xs: FixedList[i64, Literal[4]] = FixedList()
    for i in range(n):
        xs.append(i)
    return Item(n, xs)

def read(it: Item) -> i64:
    return it.total() * 2

def f() -> f64:
    items: FixedList[Item, Literal[4]] = FixedList()
    for n in range(i64(1), i64(4)):
        items.append(item(n))
    t: i64 = 0
    for it in items:
        t += it.n
    for i, it in enumerate(items):
        if it.n == 2:
            continue
        t = t * 10 + read(it) + i64(i)
    for a, b in zip(items, items[1:]):
        t = t * 10 + a.n * b.n
        c = copy(b)
        c.n = 0
        t += c.total()
    return f64(t)

@system
def g(ctx: Ctx, *, b: Mut[Input[Block]]) -> Out:
    t: i64 = 0
    for one in b.drain():
        for x in one.xs:
            t = t * 10 + x
        t += i64(one.tag)
    return Out(n=t)
";
    let mut host = run(source);
    // 6, then 6·10+2, then 62·10+12+2; then ·10+2+1, and ·10+6+3.
    assert_eq!(host.f64("f", &[]), 63_439.0);
    let running = Running::new(&mut host, "g");
    running.send(0, &block([1, 2], 100));
    running.send(0, &block([3, 4], 200));
    let step = running.step(&mut host, 1, &[None]);
    assert_eq!(step, Step::Wrote(frame(1, 11_434)));
}

#[test]
fn bad_inputs_are_refused() {
    let cases = [
        (
            "x: Input[In]) -> None:\n    pass",
            "an input that is read is a `Mut[Input[In]]`",
        ),
        (
            "x: Mut[Input[i64]]) -> None:\n    pass",
            "an `Input` holds a `Frame`, and `i64` is not one",
        ),
        (
            "x: Mut[In]) -> None:\n    pass",
            "a system's inputs are read-only",
        ),
        (
            "x: Mut[Input[In]]) -> None:\n    x.read()",
            "`Input[In]` has no `read`",
        ),
        (
            "x: Mut[Input[In]]) -> None:\n    x.drain(1)",
            "`drain` takes no arguments",
        ),
        (
            "x: Mut[Input[In]]) -> None:\n    y = x",
            "cannot move out of a borrow",
        ),
        (
            "x: Mut[Input[In]]) -> None:\n    y = copy(x)",
            "an `Input[In]` belongs to the host, so it cannot be copied",
        ),
        (
            "x: Mut[Input[In]]) -> None:\n    a = x.drain()\n    b = x.drain()\n    c = len(a)",
            "`a` still borrows `x`",
        ),
        (
            "x: Mut[Input[In]]) -> None:\n    for a in x.drain():\n        b = x.latest()",
            "the loop borrows `x`",
        ),
    ];
    for (rest, want) in cases {
        let source = format!("{FRAMES}\n@system\ndef f(ctx: Ctx, *, {rest}\n");
        let found = errors(&source);
        assert!(
            found.len() == 1 && found[0].ends_with(want),
            "{rest}\n{found:#?}"
        );
    }
    let early = "\n@system\ndef f(ctx: Ctx, x: Mut[Input[In]]) -> None:\n    pass\n";
    let found = errors(&format!("{FRAMES}{early}"));
    assert_eq!(found.len(), 1, "{found:?}");
    let helper = "\ndef f(x: Input[In]) -> usize:\n    return len(x.drain())\n";
    let found = errors(&format!("{FRAMES}{helper}"));
    assert!(
        found.len() == 1 && found[0].contains("declare it `Mut[Input[In]]`"),
        "{found:?}"
    );
}

#[test]
fn a_loops_element_is_only_borrowed() {
    let cases = [
        ("b.tag = 1", "read-only borrow of an element"),
        ("b = make()", "`b` borrows an element"),
        ("c = b", "cannot move out of a borrow"),
        ("own(b)", "cannot move out of a borrow"),
        ("bs[0] = make()", "the loop borrows `bs`"),
        ("return b", "cannot move out of a borrow"),
    ];
    for (body, want) in cases {
        let source = format!(
            "
class Block:
    tag: i64

    def __init__(self, tag: i64) -> None:
        self.tag = tag

def make() -> Block:
    return Block(1)

def own(b: Own[Block]) -> None:
    pass

def f() -> Block:
    bs: Array[Block, Literal[2]] = [make(), make()]
    for b in bs:
        {body}
    return make()
"
        );
        let found = errors(&source);
        assert!(
            found.len() == 1 && found[0].contains(want),
            "{body}\n{found:#?}"
        );
    }
}
