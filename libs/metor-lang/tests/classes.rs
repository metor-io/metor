//! Generic classes, and names that are private to a module.

mod common;

use common::{Host, Running, Step, compile, errors};
use metor_lang::manifest::{ClassArg, Type};
use wasmi::Val;

const STACK: &str = "from dataclasses import dataclass
from typing import Literal

class Stack[T, N: int = Literal[4]]:
    items: FixedList[T, N]
    pushed: i64

    def __init__(self) -> None:
        self.items = FixedList()
        self.pushed = 0

    def push(self: mut[Self], item: own[T]) -> bool:
        self.pushed += 1
        return self.items.append(item)

    def used(self) -> usize:
        return len(self.items)

    def at(self, i: usize) -> T:
        return copy(self.items[i])

    @staticmethod
    def of[A, M: int](item: own[A]) -> Stack[A, M]:
        s: Stack[A, M] = Stack()
        s.push(item)
        return s

@derive(Copy)
@dataclass
class Pair[A, B]:
    a: A
    b: B

    def flip(self) -> Pair[B, A]:
        return Pair(copy(self.b), copy(self.a))

    def with_a[C](self, a: C) -> Pair[C, B]:
        return Pair(copy(a), copy(self.b))

@dataclass
class Big:
    n: i64
    m: i64 = 7
";

fn run(source: &str) -> Host {
    compile(&[("test", &format!("{STACK}{source}"))], "test")
}

fn i64_of(host: &mut Host, name: &str, args: &[i64]) -> i64 {
    let args: Vec<_> = args.iter().map(|n| Val::I64(*n)).collect();
    let result = host.call(name, &args).expect("no trap");
    result.and_then(|v| v.i64()).expect("an i64")
}

fn refused(source: &str) -> Vec<String> {
    errors(&format!("{STACK}{source}"))
}

#[test]
fn a_class_works_on_many_types() {
    let mut host = run("
def ints(n: i64) -> i64:
    s = Stack[i64, Literal[3]]()
    fits = 0
    for i in range(n):
        if s.push(i * 10):
            fits += 1
    return s.at(1) * 1000 + s.pushed * 100 + fits * 10 + i64(s.used())

def big(n: i64) -> i64:
    s: Stack[Big] = Stack()
    s.push(Big(n))
    s.push(Big(n + 1, m=n))
    return s.at(0).m * 100 + s.at(1).n * 10 + i64(s.used())

def nested(n: i64) -> i64:
    s: Stack[Stack[i64, Literal[2]]] = Stack()
    inner = Stack[i64, Literal[2]]()
    inner.push(n)
    s.push(inner)
    return s.items[0].at(0) + i64(s.items[0].used())

def static(n: i64) -> i64:
    a: Stack[i64, Literal[2]] = Stack.of(n)
    b: Stack[i64, Literal[8]] = Stack.of(n + 1)
    return a.at(0) * 100 + b.at(0) * 10 + i64(b.used())
");
    assert_eq!(i64_of(&mut host, "ints", &[5]), 10_533);
    assert_eq!(i64_of(&mut host, "big", &[3]), 742);
    assert_eq!(i64_of(&mut host, "nested", &[9]), 10);
    assert_eq!(i64_of(&mut host, "static", &[1]), 121);
}

#[test]
fn type_parameters_are_inferred() {
    let mut host = run("
def both(n: i64) -> i64:
    p = Pair(n, True)
    q = p.flip()
    r = p
    s = p.with_a(Pair(n, n + 1))
    if q.a and p.a == r.a:
        return q.b * 100 + s.a.b
    return 0

def first[A, B](p: Pair[A, B]) -> A:
    return copy(p.a)

def through(n: i64) -> i64:
    return first(Pair(n, Big(n))) + first(Pair(b=n, a=i64(1)))

def literal() -> i64:
    p = Pair(1, 2.5)
    return p.a + i64(p.b * 2.0)

def wanted(n: i64) -> i64:
    p: Pair[i64, u8] = Pair(300, 5)
    return p.a + i64(p.b) + n
");
    assert_eq!(i64_of(&mut host, "both", &[4]), 405);
    assert_eq!(i64_of(&mut host, "through", &[4]), 5);
    assert_eq!(i64_of(&mut host, "literal", &[]), 6);
    assert_eq!(i64_of(&mut host, "wanted", &[1]), 306);
}

#[test]
fn versions_work_where_types_do() {
    let mut host = run("
@dataclass
class Bad:
    code: i64

type Ints = Stack[i64, Literal[2]]

def load(n: i64) -> Pair[i64, i64] | Bad:
    if n < 0:
        return Bad(n)
    return Pair(n, n * 2)

def matched(n: i64) -> i64:
    match load(n):
        case Pair(a, b):
            return a + b
        case Bad(code):
            return code * 10

def maybe(n: i64) -> i64:
    p: Pair[i64, i64] | None = None
    if n > 0:
        p = Pair(n, n)
    if p is None:
        return -1
    return p.a

def same(n: i64) -> bool:
    return Pair(n, True) == Pair(i64(3), True)

def alias(n: i64) -> i64:
    s: Ints = Stack()
    s.push(n)
    return s.at(0)
");
    assert_eq!(i64_of(&mut host, "matched", &[4]), 12);
    assert_eq!(i64_of(&mut host, "matched", &[-4]), -40);
    assert_eq!(i64_of(&mut host, "maybe", &[4]), 4);
    assert_eq!(i64_of(&mut host, "maybe", &[0]), -1);
    assert_eq!(i64_of(&mut host, "alias", &[8]), 8);
}

#[test]
fn a_state_can_be_generic() {
    let mut host = run("
class Mean[N: int](State):
    seen: Array[f64, N]
    n: usize

    def __init__(self, *, first: f64 = 3.0) -> None:
        self.seen = zeros()
        self.seen[0] = first
        self.n = 1

class Out(Frame):
    mean: f64

@system
def mean(state: mut[Mean[Literal[4]]]) -> Out:
    sum = 0.0
    for x in state.seen:
        sum += x
    return Out(mean=sum / f64(len(state.seen)))
");
    let running = Running::new(&mut host, "mean");
    let want = [7_i64.to_le_bytes(), 0.75_f64.to_le_bytes()].concat();
    assert_eq!(running.step(&mut host, 7, &[]), Step::Wrote(want));
    let state = host.system("mean").state.expect("it has one");
    assert_eq!(state.constructor, "test.Mean[Literal[4]].__init__");
}

/// Only a host makes this version, so no call says that it is wrong.
#[test]
fn what_a_host_makes_is_checked() {
    let source = |n: usize| {
        format!(
            "
class Last[N: int](State):
    seen: Array[f64, N]

    def __init__(self) -> None:
        self.seen = zeros()
        self.seen[3] = 1.0

@export
def f(state: mut[Last[Literal[{n}]]]) -> None:
    pass
"
        )
    };
    assert_eq!(refused(&source(4)), [""; 0]);
    let found = refused(&source(2));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(found[0].contains("in `Last.__init__[N=2]`"), "{found:#?}");
}

#[test]
fn the_manifest_says_what_a_class_is_of() {
    let host = run("
class E(Enum):
    A = 1

def f(a: Pair[E, Pair[bool, Big]]) -> None:
    pass
");
    let Type::Class(pair) = &host.manifest.functions[0].params[0].ty else {
        panic!("a class");
    };
    let full = "test.Pair[test.E, test.Pair[bool, test.Big]]";
    assert_eq!((&*pair.name, &*pair.full_name), ("test.Pair", full));
    assert!(matches!(&pair.args[0], ClassArg::Type(Type::Enum { .. })));
    let offsets: Vec<_> = pair.fields.iter().map(|f| f.offset).collect();
    assert_eq!(offsets, [0, 8]);
}

#[test]
fn a_copy_type_is_copy_where_its_parts_are() {
    let use_twice = |ty: &str, value: &str| {
        refused(&format!(
            "\ndef take(p: own[Pair[i64, {ty}]]) -> None:\n    pass\n\
             def f() -> None:\n    p = Pair(i64(1), {value})\n    take(p)\n    take(p)\n"
        ))
    };
    assert_eq!(use_twice("bool", "True"), [""; 0]);
    let found = use_twice("Big", "Big(1)");
    assert!(
        found[0].contains("`take` took ownership of `p`"),
        "{found:#?}"
    );
    let never = "\n@derive(Copy)\n@dataclass\nclass A[T]:\n    xs: FixedList[T, Literal[2]]\n";
    let found = refused(never);
    assert!(found[0].contains("`A.xs` is not Copy"), "{found:#?}");
}

#[test]
fn bad_classes_are_refused() {
    for (source, want) in [
        (
            "def f(a: Pair[i64]) -> None:\n    pass",
            "say what `Pair` is of, as in `Pair[A, B]`",
        ),
        (
            "def f(a: Pair) -> None:\n    pass",
            "say what `Pair` is of, as in `Pair[A, B]`",
        ),
        (
            "def f(a: Big[i64]) -> None:\n    pass",
            "`Big` is not generic",
        ),
        (
            "def f(a: Stack[i64, Literal[2], i64]) -> None:\n    pass",
            "`Stack` has only 2 type parameters",
        ),
        (
            "def f(a: Stack[i64, i64]) -> None:\n    pass",
            "expected a size",
        ),
        (
            "def f(a: Stack[Slice[i64]]) -> None:\n    pass",
            "a type parameter cannot be `Slice[i64]`, which borrows",
        ),
        (
            "def f() -> None:\n    s = Stack()",
            "nothing here says what `T` is in `Stack`",
        ),
        (
            "def f() -> None:\n    s: Stack[bool] = Stack[i64]()",
            "expected `Stack[bool]`, found `Stack[i64]`",
        ),
        (
            "def f(s: mut[Stack[i64]]) -> None:\n    s.push(True)",
            "expected `i64`, found `bool`",
        ),
        ("def f(s: Stack[i64]) -> None:\n    s.push(1)", "read-only"),
        (
            "def f(a: Pair[i32, u8] | Pair[u8, i32]) -> None:\n    pass",
            "a `match` cannot tell two versions of `Pair` apart",
        ),
        (
            "@dataclass\nclass A[T]:\n    a: Stack[A[T]]",
            "`A` contains itself",
        ),
        (
            "@dataclass\nclass A[T]:\n    b: B[Pair[T, T]]\n\n@dataclass\nclass B[T]:\n    a: A[T] | None",
            "`A` contains itself",
        ),
        (
            "@dataclass\nclass A[T = A]:\n    n: i64",
            "`A` contains itself",
        ),
        (
            "@dataclass\nclass A[T, T]:\n    n: i64",
            "`T` is declared twice",
        ),
        (
            "@dataclass\nclass A[T]:\n    n: T\n\n    def f[T](self) -> None:\n        pass",
            "`T` is declared twice",
        ),
        (
            "@dataclass\nclass A[T = i64, N: int]:\n    n: Array[T, N]",
            "default",
        ),
        (
            "@dataclass\nclass A[T = None]:\n    n: T",
            "a type parameter cannot be `None`",
        ),
        (
            "def f[T = i64](x: T) -> None:\n    pass",
            "only a class's type parameters can have defaults",
        ),
        (
            "@dataclass\nclass A[T: (f32, f64)]:\n    n: T\n\ndef f(a: A[i32]) -> None:\n    pass",
            "`A` works on `f32` or `f64`, not on `i32`",
        ),
        (
            "@dataclass\nclass A[T: (f32, f64)]:\n    n: T\n\ndef f() -> None:\n    A(True)",
            "`A` works on `f32` or `f64`, not on `bool`",
        ),
        ("class E[T](Enum):\n    A = 1", "an enum cannot be generic"),
        (
            "@dataclass\nclass A[T]:\n    n: Array[T, Literal[2]]\n\ndef f(a: A[Vec3]) -> None:\n    pass",
            "in `A[T=Vec3]`: write this as one array",
        ),
        (
            "class A:\n    n: i64\n\ndef f() -> None:\n    A()",
            "`A` has neither `@dataclass` nor an `__init__`, so only a host can make one",
        ),
        (
            "class A:\n    n: i64\n\ndef f(a: A) -> None:\n    b = copy(a)",
            "only a host can make an `A`, so it cannot be copied",
        ),
        (
            "@dataclass\nclass A[T]:\n    n: T\n\n    @staticmethod\n    def f(n: Slice[T]) -> None:\n        pass",
            "a static method cannot use its class's `T`",
        ),
        (
            "def f() -> None:\n    Stack[i64].of(1)",
            "call it on the bare class",
        ),
    ] {
        let found = refused(&format!("\n{source}\n"));
        assert!(!found.is_empty(), "{source}");
        assert!(
            found.iter().any(|e| e.contains(want)),
            "{source}: {found:#?}"
        );
        assert!(found.len() <= 2, "{source}: {found:#?}");
    }
}

#[test]
fn growing_versions_end() {
    let found = refused(
        "
def grow[T](x: T, n: i64) -> i64:
    if n == 0:
        return 0
    return grow(Pair(copy(x), copy(x)), n - 1)

def f() -> i64:
    return grow(i64(1), 3)
",
    );
    assert!(
        found[0].contains("made of too many types") || found[0].contains("ever larger"),
        "{found:#?}"
    );
}

const VAULT: &str = "from dataclasses import dataclass

@dataclass
class Vault:
    open: i64
    _secret: i64 = 7

    def _peek(self) -> i64:
        return self._secret

    def look(self) -> i64:
        return self._peek() + self.open

    @staticmethod
    def _make() -> Vault:
        return Vault(1, _secret=2)

def make() -> Vault:
    v = Vault._make()
    v._secret += 1
    return v
";

fn beside_vault(body: &str) -> Result<Host, Vec<String>> {
    let source = format!("from vault import Vault, make\n\ndef f() -> i64:\n{body}");
    let mut compiler = common::compiler();
    compiler.set_file("vault", VAULT);
    compiler.set_file("test", source.as_str());
    let found = compiler.check();
    if !found.is_empty() {
        return Err(found.iter().map(ToString::to_string).collect());
    }
    Ok(compile(&[("vault", VAULT), ("test", &source)], "test"))
}

#[test]
fn an_underscore_makes_a_name_private() {
    let mut host =
        beside_vault("    return Vault(3).look() * 100 + make().look()\n").expect("no errors");
    assert_eq!(i64_of(&mut host, "f", &[]), 1004);
    for body in [
        "    return make()._secret\n",
        "    v = make()\n    v._secret = 1\n    return 0\n",
        "    return make()._peek()\n",
        "    return Vault._make().open\n",
        "    return Vault(1, _secret=2).open\n",
        "    return Vault(1, 2).open\n",
        "    match make():\n        case Vault(open=a, _secret=b):\n            return b\n",
    ] {
        let found = beside_vault(body).err().expect("it is refused");
        assert_eq!(found.len(), 1, "{body}: {found:#?}");
        assert!(
            found[0].contains("is private to `vault`"),
            "{body}: {found:#?}"
        );
    }
}
