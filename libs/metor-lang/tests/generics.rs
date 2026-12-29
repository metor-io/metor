//! Functions generic over types and sizes.

mod common;

use common::{compile, errors};
use metor_lang::Compiler;
use wasmi::Val;

fn i32_of(source: &str, name: &str) -> i32 {
    let mut host = compile(&[("test", source)], "test");
    let result = host.call(name, &[]).expect("no trap");
    result.and_then(|v| v.i32()).expect("an i32")
}

const SIZES: &str = "
def total[T: (f32, f64), N: int](v: Array[T, N]) -> T:
    sum: T = 0.0
    for i in range(len(v)):
        sum += v[i]
    return sum

def trace[N: int](m: Array[f64, N, N]) -> f64:
    sum: f64 = 0.0
    for i in range(m.rows):
        sum += m[i, i]
    return sum

def gram[R: int, C: int](m: Array[f64, R, C]) -> Array[f64, C, C]:
    return transpose(m) @ m

def area[R: int, C: int](m: Array[f64, R, C]) -> usize:
    return m.rows * 100 + m.cols
";

#[test]
fn one_function_works_on_every_size() {
    let source = format!(
        "{SIZES}
def f() -> f64:
    a: Array[f32, Literal[2]] = zeros()
    a[0] = 0.5
    a[1] = 0.25
    m: Array[f64, Literal[2], Literal[3]] = zeros()
    for i in range(2):
        for j in range(3):
            m[i, j] = f64(i + j)
    # 0.75, then 6, then (0 + 1) + (1 + 4) + (4 + 9), then 203.
    return f64(total(a)) + total(vec3(1.0, 2.0, 3.0)) + trace(gram(m)) + f64(area(m))
"
    );
    let mut host = compile(&[("test", &source)], "test");
    assert_eq!(host.f64("f", &[]), 0.75 + 6.0 + 19.0 + 203.0);
}

const TYPES: &str = "
@dataclass
class Item:
    n: i32

def swap[A, B](pair: own[tuple[A, B]]) -> tuple[B, A]:
    return (copy(pair[1]), copy(pair[0]))

def pick[T](first: T, second: T, which: bool) -> T:
    return copy(first) if which else copy(second)

def last[T](xs: Slice[T], otherwise: T) -> T:
    if len(xs) == 0:
        return copy(otherwise)
    return copy(xs[len(xs) - 1])

def add[T, N: int](xs: mut[FixedList[T, N]], x: own[T]) -> usize:
    xs.append(x)
    return len(xs)

def found[T](x: T | None, otherwise: T) -> T:
    if x is None:
        return copy(otherwise)
    return copy(x)
";

#[test]
fn one_function_works_on_every_type() {
    let source = format!(
        "{TYPES}
def f() -> i32:
    pair = swap((i32(2), Item(30)))
    xs: FixedList[i32, Literal[4]] = FixedList()
    items: FixedList[Item, Literal[2]] = FixedList()
    empty = last(xs, 400)
    add(xs, 7)
    add(xs, 5000)
    add(items, Item(60000))
    none: Item | None = None
    item = found(none, Item(700000))
    count = i32(add(items, pick(Item(1), Item(2), True)))
    return pair[1] + pair[0].n + empty + last(xs, 0) + last(items, Item(0)).n + item.n + count
"
    );
    assert_eq!(i32_of(&source, "f"), 2 + 30 + 400 + 5000 + 1 + 700_000 + 2);
}

#[test]
fn a_method_can_be_generic() {
    let source = "
@dataclass
class Sum:
    of: f64

    def add[N: int](self: mut[Self], v: Array[f64, N]) -> None:
        for i in range(len(v)):
            self.of += v[i]

def f() -> f64:
    s = Sum(0.5)
    s.add(vec3(1.0, 2.0, 3.0))
    ones: Array[f64, Literal[4]] = [1.0] * 4
    s.add(ones)
    return s.of
";
    let mut host = compile(&[("test", source)], "test");
    assert_eq!(host.f64("f", &[]), 10.5);
}

/// The type a result is used as, and literals, count only where the other
/// arguments do not decide.
#[test]
fn types_are_inferred() {
    let source = "
def same[T: (i32, i64, f64)](a: T, b: T) -> T:
    return a + b

def made[N: int]() -> Array[f64, N]:
    v: Array[f64, N] = zeros()
    v[0] = f64(len(v))
    return v

def f() -> f64:
    wide = same(1, i64(4294967296))
    v: Vec3 = made()
    n: i32 = same(1, 2)
    return f64(wide) + v[0] + f64(n) + same(0.5, 0.25) + same(b=0.0, a=f64(n))
";
    let mut host = compile(&[("test", source)], "test");
    let wide = 4_294_967_297.0;
    assert_eq!(host.f64("f", &[]), wide + 3.0 + 3.0 + 0.75 + 3.0);
}

#[test]
fn arguments_run_once() {
    let source = "
@dataclass
class Count:
    n: i32

    def next(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

def same[T](x: T) -> T:
    return copy(x)

def f() -> i32:
    c = Count(0)
    x = same(same(same(c.next())))
    return x * 10 + c.n
";
    assert_eq!(i32_of(source, "f"), 11);
}

#[test]
fn only_the_versions_used_are_compiled() {
    let size = |calls: &str| {
        let mut compiler = Compiler::default();
        compiler.set_file("test", common::exported(&(format!("{SIZES}\n{calls}"))));
        compiler.compile("test").expect("no errors").wasm.len()
    };
    let none = size("");
    let one = size("def f(v: Vec3) -> f64:\n    return total(v) + total(v)\n");
    let two =
        size("def f(v: Vec3, q: Array[f64, Literal[4]]) -> f64:\n    return total(v) + total(q)\n");
    assert!(none < 300 && none < one && one < two, "{none} {one} {two}");
}

#[test]
fn a_generic_body_is_checked_where_it_is() {
    for (source, wanted) in [
        // Nothing calls these.
        (
            "def f[T](x: T) -> T:\n    return x + x",
            vec!["2: `+` does not work on `T`"],
        ),
        (
            "def f[T](x: T) -> T:\n    return x",
            vec!["2: cannot move out of a borrow"],
        ),
        (
            "def f[N: int, M: int](a: Array[f64, N, M]) -> Array[f64, N, N]:\n    return a @ a",
            vec!["2: `@` does not work on `Array[f64, N, M]` and `Array[f64, N, M]`"],
        ),
        (
            "def f[N: int](a: Array[f64, N]) -> Vec3:\n    return a",
            vec!["2: expected `Vec3`, found `Array[f64, N]`"],
        ),
        (
            "def f[N: int](a: Array[f64, N]) -> f64:\n    return a[len(a)]",
            vec!["2: index N is past the end, which is N"],
        ),
        (
            "def f[T: (f32, f64)](a: T) -> f64:\n    return a",
            vec!["2: expected `f64`, found `f32`"],
        ),
        (
            "def f[T: f64](a: T) -> f64:\n    return a",
            vec![
                "1: a type parameter is `N: int` for a size, `T: Base` for what extends a class, or lists its types, as in `T: (f32, f64)`",
            ],
        ),
        (
            "def f[N: int](a: N) -> None:\n    pass",
            vec!["1: `N` is a size, not a type"],
        ),
        (
            "def f[T, T](a: T) -> None:\n    pass",
            vec!["1: `T` is declared twice"],
        ),
        (
            "@export\ndef f[T](x: T) -> None:\n    pass",
            vec!["2: a generic function cannot be exported"],
        ),
    ] {
        assert_eq!(errors(source), wanted, "{source}");
    }
}

#[test]
fn bad_calls_are_refused() {
    for (call, wanted) in [
        (
            "norm(m)",
            "expected `Array[T, N]`, found `Array[f64, Literal[2], Literal[3]]`",
        ),
        (
            "inverse(m)",
            "expected `Array[f64, Literal[2], Literal[2]]`, found `Array[f64, Literal[2], Literal[3]]`",
        ),
        ("norm()", "`v` is missing"),
        ("norm(v, v)", "too many arguments"),
        ("norm(missing)", "nothing is named `missing`"),
        ("made()", "nothing here says what `N` is in `made`"),
        ("twice(1)", "`twice` works on `i32` or `f64`, not on `i64`"),
        (
            "twice(True)",
            "`twice` works on `i32` or `f64`, not on `bool`",
        ),
        ("total(v, v[0], n)", "expected `f64`, found `i32`"),
        (
            "poke(n)",
            "in `poke[T=i32]`: a `mut` holds fields or elements; return a new value instead",
        ),
    ] {
        let source = format!(
            "def twice[T: (i32, f64)](x: T) -> T:
    return x + x
def made[N: int]() -> Array[f64, N]:
    return zeros()
def total[T: (f32, f64), N: int](v: Array[T, N], a: T, b: T) -> T:
    return a
def poke[T](x: mut[T]) -> None:
    pass
def f(m: Array[f64, Literal[2], Literal[3]], v: Vec3, n: i32) -> None:
    x = {call}
"
        );
        let found = errors(&source);
        assert_eq!(found, [format!("10: {wanted}")], "{call}");
    }
}

/// What only one version gets wrong is reported with that version's name.
#[test]
fn a_version_can_be_wrong_on_its_own() {
    let source = "
def third[N: int](v: Array[f64, N]) -> f64:
    return v[2]
def through[N: int](v: Array[f64, N]) -> f64:
    return third(v)
def f(v: Vec3, two: Array[f64, Literal[2]]) -> f64:
    return third(v) + through(two)
";
    assert_eq!(
        errors(source),
        ["3: in `third[N=2]`: index 2 is past the end, which is 2"]
    );
}

#[test]
fn endless_versions_are_refused() {
    let source = "
def f[T](x: T, n: i32) -> i32:
    if n == 0:
        return 0
    return f((copy(x), copy(x)), n - 1)
def g() -> i32:
    return f(i32(1), 3)
";
    let found = errors(source);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].ends_with("`f` calls itself with ever larger types"),
        "{found:?}"
    );
}

#[test]
fn a_generic_function_can_be_imported() {
    let test = "
from sizes import total as sum_of

def f(v: Vec3) -> f64:
    return sum_of(v)
";
    let mut host = compile(&[("sizes", SIZES), ("test", test)], "test");
    let v = [1.0_f64, 2.0, 4.0].map(f64::to_le_bytes).concat();
    let v = host.put(&v);
    let sum = host.call("f", &[Val::I32(v as i32)]).expect("no trap");
    assert_eq!(sum.and_then(|v| v.f64()).map(f64::from), Some(7.0));
}

/// A module's own names come before the prelude's.
#[test]
fn the_prelude_can_be_shadowed() {
    let source = "
def norm(x: i32) -> i32:
    return x + 1
def f() -> i32:
    return norm(1)
";
    assert_eq!(i32_of(source, "f"), 2);
    let hidden = "def f(m: Mat3) -> None:\n    x = _inverse(m, m, vec3(0.0, 0.0, 0.0))\n";
    assert_eq!(errors(hidden), ["2: no function is named `_inverse`"]);
}

/// Limits on size apply to each version, not to the stand-ins.
#[test]
fn a_size_can_be_logged_and_compared() {
    let source = "
def same[N: int](a: Array[f64, N, N], b: Array[f64, N, N]) -> bool:
    log.info(\"same\", a=a, n=len(a[0, 0] * zeros_of(a)))
    return a == b and (a, 1.0) == (b, 1.0)
def zeros_of[N: int](m: Array[f64, N, N]) -> Array[f64, N]:
    return zeros()
def f(a: Mat3, big: Mat6) -> bool:
    return same(a, a)
";
    compile(&[("test", source)], "test");
    let big = source.replace("same(a, a)", "same(big, big)");
    assert_eq!(
        errors(&big),
        [
            "3: in `same[N=6]`: a `Mat6` cannot be logged",
            "4: in `same[N=6]`: `Mat6` values cannot be compared this way",
            "4: in `same[N=6]`: `tuple[Mat6, f64]` values cannot be compared this way",
        ]
    );
}

#[test]
fn generic_default_and_symbolic_div_regressions() {
    // An invalid default for one concrete instantiation of a generic must be rejected.
    let bad_default = "
def g[T: (f64, i32)](x: T, k: T = 0.5) -> T:
    return x + k
def f() -> i32:
    return g(7)
";
    assert!(
        !errors(bad_default).is_empty(),
        "invalid generic default `k: i32 = 0.5` must be rejected"
    );

    // `10 // (len(v) - 3)` inside a generic must compile even when instantiated at N=3
    // and trap at run time rather than failing compilation with division by zero.
    let sym_div = "
def div_len[N: int](v: Array[f64, N]) -> i32:
    return 10 // (i32(len(v)) - 3)
def f(v: Vec3) -> i32:
    return div_len(v)
";
    let mut host = compile(&[("test", sym_div)], "test");
    let v = [0.0_f64; 3].map(f64::to_le_bytes).concat();
    let ptr = host.put(&v);
    assert!(
        host.call("f", &[Val::I32(ptr as i32)]).is_err(),
        "division by zero at N=3 must trap at runtime"
    );
}

/// The version of `C` for `f64` lacks what `B` has.
#[test]
fn a_base_can_be_refused_at_one_type() {
    let source = "
type Items = FixedList[i32, Literal[2]]

@dataclass
class B[T: (Items, u8)]:
    y: T
    z: T

@derive(Copy)
@dataclass
class C[T: (Items, f64)](B[T]):
    x: T
";
    let errors = errors(source);
    let refused = "`B` works on `FixedList[i32, Literal[2]]` or `u8`, not on `f64`";
    assert_eq!(errors, [format!("11: {refused}")]);
}

/// A default is lowered once for each type that a call needs it at.
#[test]
fn defaults_are_typed_anew_for_each_version() {
    let source = "
@derive(Copy)
@dataclass
class Box[T: (i32, f64)]:
    v: T

def one[T: (i32, f64)](a: T, b: T) -> T:
    return a * b

def product[T: (i32, f64)](x: T, k: T = Box[T](2).v * Box[T](3).v) -> T:
    return x + k

def called[T: (i32, f64)](x: T, k: T = one(Box[T](2).v, Box[T](3).v)) -> T:
    return x + k

def f() -> i32:
    a = product(i32(1)) + called(i32(1))
    return a + i32(product(0.5) + called(0.5))
";
    assert_eq!(i32_of(source, "f"), 27);
}

/// The type of a field from a base is what it is where the base is. Nothing
/// here imports `Item`.
#[test]
fn types_are_inferred_through_a_base_from_elsewhere() {
    let shapes = "
@derive(Copy)
@dataclass
class Item[T: (i32, f64)]:
    v: T

@dataclass
class Shelf[T: (i32, f64), N: int]:
    first: Item[T]
    rest: FixedList[Item[T], N]

def item(v: i32) -> Item[i32]:
    return Item(v)
";
    let source = "
from shapes import Shelf, item

@dataclass
class Labeled[N: int, U: (i32, f64)](Shelf[U, N]):
    label: i32

def some(s: Shelf[i32, Literal[4]]) -> i32:
    l = Labeled(item(20), copy(s.rest), 100)
    return l.first.v + l.rest[0].v + l.label

def f() -> i32:
    return some(Shelf(item(0), [item(3)]))
";
    let mut host = compile(&[("shapes", shapes), ("test", source)], "test");
    let result = host.call("f", &[]).expect("no trap");
    assert_eq!(result.and_then(|v| v.i32()), Some(123));
}

#[test]
fn making_a_class_that_extends_itself_is_refused() {
    let source = "
@dataclass
class A[T](B[T]):
    x: T

@dataclass
class B[T](A[T]):
    y: T

def f() -> None:
    a = A(1, 2)
";
    let errors = errors(source);
    assert!(errors.iter().any(|e| e.contains("itself")), "{errors:?}");
}
