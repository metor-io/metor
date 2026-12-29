//! `@node`: functions that remember, and who keeps what they do.

mod common;

use common::{Host, Running, Step, compile, errors};
use metor_lang::manifest::{MemoryValue, Type};
use wasmi::Val;

const HEAD: &str = r#"
from dataclasses import dataclass
from typing import Literal

class DeltaState:
    last: f64 | None

    def __init__(self) -> None:
        self.last = None

@node
def delta(x: f64, *, state: mut[DeltaState] = DeltaState()) -> f64:
    last = state.last
    state.last = x
    return 0.0 if last is None else x - last

@dataclass
class Total:
    flag: bool = True
    sum: f64 = 100.0

@node
def total(x: f64, *, state: mut[Total] = Total()) -> f64:
    state.sum += x
    return state.sum

@node
def total_delta(x: f64) -> f64:
    return total(delta(x))
"#;

/// Compiles `source` after [`HEAD`], and makes the memory of its node `f`.
fn start(source: &str) -> (Host, u32) {
    let mut host = compile(&[("test", &format!("{HEAD}{source}\n"))], "test");
    let memory = remember(&mut host, "f");
    (host, memory)
}

fn remember(host: &mut Host, name: &str) -> u32 {
    let mut functions = host.manifest.functions.iter();
    let function = functions.find(|f| f.name == name).expect("it is exported");
    let memory = function.memory.clone().expect("it has a memory");
    let at = host.alloc(memory.size as usize);
    let made = host.call(&memory.constructor, &[Val::I32(at as i32)]);
    made.expect("no trap");
    at
}

fn step(host: &mut Host, memory: u32, args: &[f64]) -> f64 {
    let mut args: Vec<_> = args.iter().map(|x| Val::F64((*x).into())).collect();
    args.push(Val::I32(memory as i32));
    let result = host.call("f", &args).expect("no trap");
    result.and_then(|x| x.f64()).expect("an f64").into()
}

/// What `body` gives for each `x`, given the text of `f`.
fn run(source: &str, xs: &[f64]) -> Vec<f64> {
    let (mut host, memory) = start(source);
    xs.iter().map(|x| step(&mut host, memory, &[*x])).collect()
}

fn refused(source: &str) -> Vec<String> {
    let above = HEAD.lines().count() as u32;
    let all = errors(&format!("{HEAD}{source}\n"));
    let relative = all.iter().map(|error| {
        let (line, message) = error.split_once(": ").expect("a line");
        let line: u32 = line.parse().expect("a number");
        format!("{}: {message}", i64::from(line) - i64::from(above))
    });
    relative.collect()
}

#[test]
fn each_call_has_its_own_memory() {
    let source = "@export\n@node\ndef f(x: f64, y: f64) -> f64:\n    return delta(x) - delta(y)";
    let (mut host, memory) = start(source);
    let steps = [(1.0, 5.0), (4.0, 6.0), (4.5, 0.1), (0.3, 7.7)];
    let found = steps.map(|(x, y)| step(&mut host, memory, &[x, y]));

    let explicit = "@dataclass\nclass Both:\n    a: DeltaState\n    b: DeltaState\n\n\
        @export\ndef f(x: f64, y: f64, s: mut[Both]) -> f64:\n    \
        return delta(x, state=s.a) - delta(y, state=s.b)\n\n\
        @export\ndef make(s: mut[Both]) -> None:\n    s.a = DeltaState()\n    s.b = DeltaState()";
    let mut host = compile(&[("test", &format!("{HEAD}{explicit}\n"))], "test");
    let state = host.alloc(32);
    host.call("make", &[Val::I32(state as i32)])
        .expect("no trap");
    let wanted = steps.map(|(x, y)| step(&mut host, state, &[x, y]));
    assert_eq!(found.map(f64::to_bits), wanted.map(f64::to_bits));
    assert_eq!(found[..2], [0.0, 2.0]);
}

#[test]
fn memories_nest() {
    let f = "@node\n@export\ndef f(x: f64) -> f64:\n    return total_delta(x) + 1000.0 * delta(x)";
    assert_eq!(run(f, &[1.0, 3.0, 6.0]), [100.0, 2102.0, 3105.0]);
}

#[test]
fn two_memories_of_one_node_are_apart() {
    let (mut host, one) = start("@export\n@node\ndef f(x: f64) -> f64:\n    return total_delta(x)");
    let two = remember(&mut host, "f");
    assert_eq!(step(&mut host, one, &[1.0]), 100.0);
    assert_eq!(step(&mut host, one, &[5.0]), 104.0);
    assert_eq!(step(&mut host, two, &[7.0]), 100.0);
    assert_eq!(step(&mut host, one, &[6.0]), 105.0);
}

#[test]
fn a_call_that_is_not_reached_does_not_advance() {
    for body in [
        "    if x > 2.0:\n        return delta(x)\n    return -1.0",
        "    return delta(x) if x > 2.0 else -1.0",
    ] {
        let f = format!("@export\n@node\ndef f(x: f64) -> f64:\n{body}");
        assert_eq!(run(&f, &[3.0, 1.0, 9.0]), [0.0, -1.0, 6.0], "{body}");
    }
    let f = "@export\n@node\ndef f(x: f64) -> f64:\n    return 1.0 if x > 2.0 and delta(x) > 5.0 else 0.0";
    assert_eq!(run(f, &[3.0, 1.0, 9.0]), [0.0, 0.0, 1.0]);
}

/// Finding a type, as for a generic call, must not take a memory.
#[test]
fn generic_nodes() {
    let f = r#"
@derive(Copy)
@dataclass
class Last[T]:
    value: T | None = None

@node
def hold[T: (f64, i32)](x: T, keep: bool, *, state: mut[Last[T]] = Last()) -> T:
    last = state.value
    if last is None or not keep:
        state.value = x
        return x
    return last

def same[T: (f64, i32)](x: T) -> T:
    return x

@node
def both[T: (f64, i32)](x: T) -> T:
    return same(hold(x, True))

@export
@node
def f(x: f64) -> f64:
    return both(x) + f64(both(i32(x) * 10)) + same(delta(x)) * 1000.0
"#;
    assert_eq!(run(f, &[1.0, 3.0]), [11.0, 2011.0]);
    let (host, _) = start(f);
    let memory = host.manifest.functions[0].memory.clone().expect("it has");
    let names: Vec<_> = memory.parts.iter().map(|part| &*part.name).collect();
    assert_eq!(names, ["both_0", "both_1", "delta_0.state"]);
}

#[test]
fn a_node_from_another_module() {
    let main = "from lib import total_delta\n\n@export\n@node\ndef f(x: f64) -> f64:\n    \
                return total_delta(x)\n";
    let mut host = compile(&[("lib", HEAD), ("test", main)], "test");
    let memory = remember(&mut host, "f");
    assert_eq!(step(&mut host, memory, &[1.0]), 100.0);
    assert_eq!(step(&mut host, memory, &[4.0]), 103.0);
}

#[test]
fn explicit_memory_works_anywhere() {
    let f = "@export\ndef g(x: f64) -> f64:\n    s = DeltaState()\n    n = 0.0\n    \
             for i in range(3):\n        n += delta(x * f64(i), state=s)\n    return n";
    let mut host = compile(&[("test", &format!("{HEAD}{f}\n"))], "test");
    assert_eq!(host.f64("g", &[2.0]), 4.0);
}

#[test]
fn the_manifest_describes_memory() {
    let f =
        "@export\n@node\ndef f(x: f64) -> f64:\n    return delta(x) + total_delta(x) + delta(x)";
    let (host, _) = start(f);
    let memory = host.manifest.functions[0].memory.clone().expect("it has");
    assert_eq!(
        (memory.size, memory.align, &*memory.constructor),
        (64, 8, "f.memory")
    );
    let parts: Vec<_> = memory
        .parts
        .iter()
        .map(|part| (&*part.name, part.offset))
        .collect();
    let wanted = [
        ("delta_0.state", 0),
        ("total_delta_0", 16),
        ("delta_1.state", 48),
    ];
    assert_eq!(parts, wanted);
    let MemoryValue::Parts(inner) = &memory.parts[1].value else {
        panic!("{:?}", memory.parts[1]);
    };
    let inner: Vec<_> = inner
        .iter()
        .map(|part| (&*part.name, part.offset))
        .collect();
    assert_eq!(inner, [("delta_0.state", 16), ("total_0.state", 32)]);
    let MemoryValue::Type(Type::Class(class)) = &memory.parts[0].value else {
        panic!("{:?}", memory.parts[0]);
    };
    assert_eq!(class.name, "test.DeltaState");
}

/// The host is what calls it, so it keeps that memory too.
#[test]
fn an_exported_node_can_have_its_own() {
    let f = "@export\n@node\ndef f(x: f64, state: mut[Total] = Total()) -> f64:\n    \
             state.sum += x\n    return state.sum\n\n\
             @export\ndef g(x: f64, state: mut[Total] = Total()) -> f64:\n    return x";
    let mut host = compile(&[("test", &format!("{HEAD}{f}\n"))], "test");
    let [f, g] = &host.manifest.functions[..] else {
        panic!("{:?}", host.manifest.functions);
    };
    assert!(f.params[1].remembered && !g.params[1].remembered && !f.params[0].remembered);
    assert_eq!((f.params[1].default, &f.memory), (Some(0), &None));
    let at = host.alloc(f.defaults_size as usize);
    host.call("f.defaults", &[Val::I32(at as i32)])
        .expect("no trap");
    assert_eq!(step(&mut host, at, &[1.0]), 101.0);
    assert_eq!(step(&mut host, at, &[1.0]), 102.0);
}

#[test]
fn a_system_is_a_node() {
    let source = r#"
class In(Frame):
    x: f64

class Out(Frame):
    y: f64

class Count(State):
    n: f64 = 0.0

@system
def watch(s: mut[Count], *, x: In, gain: f64 = 2.0) -> Out:
    s.n += 1.0
    return Out(y=total_delta(x.x) * gain + s.n)
"#;
    let mut host = compile(&[("test", &format!("{HEAD}{source}"))], "test");
    for _ in 0..2 {
        let running = Running::new(&mut host, "watch");
        for (x, wanted) in [(1.0_f64, 201.0_f64), (3.0, 206.0), (4.0, 209.0)] {
            let sample = [[0; 8], x.to_le_bytes()].concat();
            let Step::Wrote(frame) = running.step(&mut host, 5, &[Some(&sample)]) else {
                panic!("it wrote nothing");
            };
            assert_eq!(frame[8..], wanted.to_le_bytes());
        }
    }
}

#[test]
fn the_rules() {
    let node = |body: &str| format!("@node\ndef f(x: f64) -> f64:\n    {body}");
    for (source, wanted) in [
        (
            "def f(x: f64) -> f64:\n    return delta(x)".into(),
            "2: `delta` remembers, so mark this function `@node` or pass `state`",
        ),
        (
            "def f(x: f64) -> f64:\n    return total_delta(x)".into(),
            "2: `total_delta` remembers, so mark this function `@node`",
        ),
        (
            node("n = 0.0\n    for i in range(3):\n        n += delta(x)\n    return n"),
            "5: each call of `delta` in a loop would share one memory",
        ),
        (
            node("while delta(x) < 1.0:\n        pass\n    return x"),
            "3: each call of `delta` in a loop would share one memory",
        ),
        (
            node("return f(x)"),
            "2: `f` calls itself, so its memory would have no end",
        ),
        (
            node("return x"),
            "2: `f` remembers nothing, so it is not a `@node`",
        ),
        (
            "@node\ndef f(x: f64, *, s: mut[Total] = Total()) -> f64:\n    return delta(x)".into(),
            "3: this node has a parameter for what it remembers, which has no room for `delta`; \
             pass `state`",
        ),
        (
            "@dataclass\nclass R:\n    text: str = \"\"\n\n\
             @node\ndef f(*, s: mut[R] = R()) -> None:\n    pass"
                .into(),
            "6: `R` borrows, so a node cannot remember it",
        ),
        (
            "class C:\n    n: i64\n\n    @node\n    def f(self) -> i64:\n        return 1".into(),
            "4: a method cannot be a node; `self` can remember",
        ),
        (
            "@node\n@node\ndef f(x: f64) -> f64:\n    return delta(x)".into(),
            "2: this is a node already",
        ),
        (
            "X: f64 = delta(1.0)".into(),
            "1: `delta` remembers, so only a function can call it",
        ),
        (
            "def f(x: f64 = delta(1.0)) -> f64:\n    return x".into(),
            "1: `delta` remembers, so only a function can call it",
        ),
    ] {
        let found = refused(&source);
        assert!(
            found.iter().any(|error| error == wanted),
            "{source}\n{found:#?}"
        );
    }
}

#[test]
fn a_result_cannot_borrow_a_hidden_memory() {
    let source = r#"
@dataclass
class Window:
    xs: FixedList[f64, Literal[4]]

@node
def window(x: f64, *, state: mut[Window] = Window([])) -> Slice[f64]:
    state.xs[0] = x
    return state.xs

@node
def f(x: f64) -> f64:
    return window(x)[0]"#;
    let found = refused(source);
    let wanted = "13: what `window` returns could borrow what it remembers; pass `state`";
    assert_eq!(found, [wanted]);
}

#[test]
fn nodes_that_call_each_other_are_refused() {
    let source = "@node\ndef f(x: f64) -> f64:\n    return g(x)\n\n\
                  @node\ndef g(x: f64) -> f64:\n    return f(x) + delta(x)\n\n\
                  @node\ndef h(x: f64) -> f64:\n    return f(x)";
    assert_eq!(
        refused(source),
        [
            "2: `f` calls itself, so its memory would have no end",
            "6: `g` calls itself, so its memory would have no end",
        ]
    );
}

/// Each calls the one before twice, which would take 2^40 memories.
#[test]
fn too_much_memory_is_refused() {
    for leaf in ["delta(x)", "delta(x, state=s)"] {
        let mut source =
            format!("@node\ndef n0(x: f64) -> f64:\n    s = DeltaState()\n    return {leaf}\n");
        for i in 1..40 {
            let before = i - 1;
            source += &format!(
                "\n@node\ndef n{i}(x: f64) -> f64:\n    return n{before}(x) + n{before}(x)\n"
            );
        }
        let found = refused(&source);
        let all = found
            .iter()
            .all(|error| error.ends_with("this function has too much to remember"));
        assert!(!found.is_empty() && all, "{found:#?}");
    }
}

fn library(body: &str) -> (Host, u32) {
    let text = format!(
        "from metor.nodes import edge, every, held_for\n\n\
         @export\n@node\ndef f(x: bool, now: Timestamp) -> bool:\n    return {body}\n"
    );
    let mut host = compile(&[("test", &text)], "test");
    let memory = remember(&mut host, "f");
    (host, memory)
}

#[test]
fn library_nodes() {
    // What `x` is at each step, when that is, and where the node is true.
    type Case = (&'static str, &'static [(bool, i64)], &'static [usize]);
    let cases: [Case; 5] = [
        (
            "edge(x)",
            &[(true, 0), (true, 1), (false, 2), (true, 3)],
            &[0, 3],
        ),
        (
            "held_for(x, micros(10), now)",
            &[
                (true, 0),
                (true, 9),
                (true, 10),
                (false, 11),
                (true, 12),
                (true, 21),
                (true, 22),
            ],
            &[2, 6],
        ),
        // Late steps do not move the later ones, and missed ones are skipped.
        (
            "every(micros(10), now)",
            &[
                (true, 5),
                (true, 14),
                (true, 17),
                (true, 24),
                (true, 25),
                (true, 90),
                (true, 99),
                (true, 100),
            ],
            &[0, 2, 4, 5, 7],
        ),
        // The clock goes back.
        (
            "every(micros(10), now)",
            &[(true, 1000), (true, 50), (true, 59), (true, 60)],
            &[0, 1, 3],
        ),
        (
            "held_for(x, micros(10), now)",
            &[(true, 1000), (true, 50), (true, 59), (true, 60)],
            &[3],
        ),
    ];
    for (body, steps, wanted) in cases {
        let (mut host, memory) = library(body);
        let mut found = Vec::new();
        for (i, (x, now)) in steps.iter().enumerate() {
            let args = [
                Val::I32((*x).into()),
                Val::I64(*now),
                Val::I32(memory as i32),
            ];
            let result = host.call("f", &args).expect("no trap");
            if result.and_then(|x| x.i32()) == Some(1) {
                found.push(i);
            }
        }
        assert_eq!(found, wanted, "{body} {steps:?}");
    }
}

/// A host's decorator marks each function as a node. One with nothing to
/// remember can still be used as any function.
#[test]
fn marked_functions_that_remember_nothing() {
    let text = r#"
task = export("task", node=True)

@task
def down(n: i64) -> i64:
    return 0 if n <= 0 else 1 + down(n - 1)

@task
def outer(n: i64) -> i64:
    return down(n)

@export
def plain(n: i64) -> i64:
    sum = 0
    for i in range(n):
        sum += outer(i)
    return sum
"#;
    let mut host = compile(&[("test", text)], "test");
    let mut functions = host.manifest.functions.iter();
    assert!(functions.all(|function| function.memory.is_none()));
    let result = host.call("plain", &[Val::I64(5)]).expect("no trap");
    assert_eq!(result.and_then(|x| x.i64()), Some(10));

    let text = "task = export(\"task\", node=True)\n\n\
                @task\ndef one(x: f64) -> f64:\n    return delta(x)\n\n\
                @task\ndef two(x: f64) -> f64:\n    return one(x)\n\n\
                def three(x: f64) -> f64:\n    return two(x)";
    assert_eq!(
        refused(text),
        ["12: `two` remembers, so mark this function `@node`"]
    );
}
