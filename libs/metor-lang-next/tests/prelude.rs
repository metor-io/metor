//! What every module can use without an import, and `==` on arrays and slices,
//! which uses that.

mod common;

use common::{Program, errors, is_marked_right};
use metor_lang_next::Compiler;

const HEAD: &str = "
class Mode(Enum):
    SLOW = 2
    FAST = 7

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: f64

@dataclass
class Line:
    name: Array[u8, Literal[20]]
    ends: Array[Point, Literal[2]]

@dataclass
class Part:
    n: i32
    rest: Slice[i32]

@derive(Copy)
@dataclass
class Long:
    all: Array[i32, Literal[20]]

def nan() -> f64:
    zero = 0.0
    return zero / zero

def equal[T: Eq](a: ref[T], b: ref[T]) -> bool:
    return a == b

def equal_arrays[T: Eq, N: u32](a: ref[Array[T, N]], b: ref[Array[T, N]]) -> bool:
    return a == b

def line(n: u8) -> Line:
    name = [u8(1)] * 20
    name[u32(n)] = 7
    return Line(name, [Point(1, 2.0), Point(3, 4.0)])

def long(n: i32) -> Long:
    all = [1] * 20
    all[u32(n)] = 7
    return Long(all)

";

fn run(functions: &[(&str, i64)]) {
    let mut source = HEAD.to_string();
    for (i, (body, _)) in functions.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in functions.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[5]), *want, "{body}");
    }
}

#[test]
fn min_and_max() {
    run(&[
        ("return min(n, 3) * 10 + max(n, 3)", 35),
        ("return min(max(n, 0), 4)", 4),
        ("return i32(max(u8(200), 100))", 200),
        ("return i32(min(-0.5, 0.25) * 8.0)", -4),
        (
            "a, b = min(nan(), 1.0), min(1.0, nan())\nreturn i32(a != a) + i32(b != b)",
            2,
        ),
        (
            "a, b = max(nan(), 1.0), max(1.0, nan())\nreturn i32(a != a) + i32(b != b)",
            2,
        ),
        ("x: f32 = max(1, 2)\nreturn i32(x)", 2),
    ]);
}

#[test]
fn find_gives_the_first() {
    run(&[
        (
            "i = find([1, n, 3, n], n)\nreturn -1 if i is None else i32(i)",
            1,
        ),
        (
            "i = find([1, 2], n)\nreturn -1 if i is None else i32(i)",
            -1,
        ),
        (
            "xs = [n, 2]\ni = find(xs[:0], n)\nreturn -1 if i is None else i32(i)",
            -1,
        ),
        (
            "i = find([Point(1, 2.0), Point(n, 2.0)], Point(5, 2.0))\nreturn -1 if i is None else i32(i)",
            1,
        ),
        (
            "i = find([Mode.SLOW, Mode.FAST], Mode.FAST)\nreturn -1 if i is None else i32(i)",
            1,
        ),
        (
            "i = find([[1, 2], [1, n]], [1, 5])\nreturn -1 if i is None else i32(i)",
            1,
        ),
        (
            "i = find([nan()], nan())\nreturn -1 if i is None else i32(i)",
            -1,
        ),
    ]);
}

#[test]
fn sequences_are_equal_if_their_elements_are() {
    run(&[
        (
            "a = [1, 2, n]\nb = [2, 5]\nreturn i32(a[1:] == b[:]) + i32(a[:2] == b[:]) * 10",
            1,
        ),
        // Of another length.
        (
            "a = [1, 2, n]\nreturn i32(a[:2] == a[:]) + i32(a[:2] != a[:]) * 10",
            10,
        ),
        ("a = [1, 2]\nreturn i32(a[:0] == a[2:])", 1),
        // An array beside a slice is one.
        (
            "a = [1, 2, n]\nreturn i32(a[1:] == [2, 5]) + i32([2, 5] != a[1:]) * 10",
            1,
        ),
        (
            "a: Array[u8, Literal[2]] = [1, 255]\nreturn i32(a[:] == [1, 255])",
            1,
        ),
        (
            "a = [0.0]\nb = [-0.0]\nc = [nan()]\nreturn i32(a[:] == b[:]) + i32(c[:] == c[:]) * 10",
            1,
        ),
        // Short ones, long ones, and those of a length that is not known.
        (
            "return i32([1, n] == [1, 5]) + i32([1, n] == [1, 4]) * 10",
            1,
        ),
        (
            "a = [n] * 40\nb = [5] * 40\nc = copy(b)\nc[39] = 6\nreturn i32(a == b) + i32(a == c) * 10 + i32(a != c) * 100",
            101,
        ),
        (
            "a = [[n] * 10] * 4\nb = copy(a)\nb[3, 9] = 6\nreturn i32(a == a) + i32(a == b) * 10",
            1,
        ),
        (
            "return i32(equal_arrays([1, n], [1, 5])) + i32(equal_arrays([1.0], [2.0])) * 10",
            1,
        ),
        // What has them in it.
        (
            "return i32(line(19) == line(19)) + i32(line(19) == line(18)) * 10",
            1,
        ),
        (
            "return i32((n, long(3)) == (5, long(3))) + i32((n, long(3)) == (5, long(4))) * 10",
            1,
        ),
        (
            "a = [1, 2, 1, 2]\nreturn i32(Part(1, a[:2]) == Part(1, a[2:])) + i32(Part(1, a[:2]) == Part(1, a[1:])) * 10",
            1,
        ),
        (
            "a = [1, 2, 1, 2]\nb = [a[:2], a[1:3]]\nc = [a[2:], a[1:3]]\nreturn i32(b[:] == c[:])",
            1,
        ),
        // Whatever a type parameter is.
        (
            "return i32(equal(n, 5)) + i32(equal(Point(n, 0.5), Point(5, 0.5))) + i32(equal(long(1), long(1)))",
            3,
        ),
        (
            "a = [1, 2, 1, 2]\nreturn i32(equal(a[:2], a[2:])) + i32(equal(a[:2], a[1:])) * 10",
            1,
        ),
        (
            "return i32(equal((True, [1.5] * 30), (n > 2, [1.5] * 30)))",
            1,
        ),
        // Only as far as it has to, and in order.
        (
            "a = [1] * 20\nreturn 1 if n > 9 and a == a or a != a else 2",
            2,
        ),
        (
            "a = [1] * 20\nk = 0\nwhile a == [1] * 20:\n    a[3] = n\n    k += 1\nreturn i32(k)",
            1,
        ),
    ]);
}

#[test]
fn a_class_can_have_a_slice_of_itself() {
    let source = "
@dataclass
class Tree:
    n: i32
    below: Slice[Tree]

def same(a: ref[Tree], b: ref[Tree]) -> bool:
    return a == b
";
    assert_eq!(errors(source), Vec::<String>::new());
}

fn check_all(sources: &[&str]) {
    let wrong = sources
        .iter()
        .filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn mistakes_are_refused() {
    check_all(&[
        "class Raw:\n    n: i32\ndef f(xs: Slice[Raw]) -> bool:\n    return xs == xs  # ERR `Slice[Raw]` values cannot be compared this way",
        "class Raw:\n    n: i32\ndef f(xs: Slice[Raw], x: ref[Raw]) -> None:\n    find(xs, x)  # ERR `find` needs a `T` that `==` compares, and `Raw` is not one",
        "def f[T](x: ref[T]) -> bool:\n    return equal(x, x)  # ERR `equal` needs a `T` that `==` compares, and `T` is not one",
        "def f[T: Copy](x: ref[T]) -> bool:\n    return x == x  # ERR `T` values cannot be compared this way",
        "def f[T: Eq](x: ref[T]) -> bool:\n    return x < x  # ERR `T` values cannot be compared this way",
        "def f[T: Eq](x: ref[T]) -> T:\n    return x  # ERR cannot move out of a borrow",
        "def f[T: Eq](x: T) -> T:\n    y = x\n    return x  # ERR `x` was already moved",
        "def f(xs: Slice[i32]) -> bool:\n    return xs < xs  # ERR `Slice[i32]` values cannot be compared this way",
        "def f(xs: Slice[i32]) -> bool:\n    return xs == [1.5]  # ERR expected `Slice[i32]`, found `Slice[f64]`",
        "def f(x: bool) -> bool:\n    return min(x, x)  # ERR `min` works on `i8` or",
        "def f(x: i32) -> i32:\n    return min(x)  # ERR `b` is missing",
        // What only the compiler uses.
        "def f(xs: Slice[i32]) -> bool:\n    return _same_slices(xs, xs)  # ERR no function is named `_same_slices`",
        // What is compared is read then.
        "def f(a: mut[Array[i32, Literal[20]]]) -> bool:\n    v = a[1:]\n    a[0] = 1  # ERR `v` still borrows `a`\n    return v == [1]",
        "def f[T: Eq](a: mut[Array[T, Literal[2]]], x: T) -> bool:\n    v = a[1:]\n    a[0] = x  # ERR `v` still borrows `a`\n    return v[0] == v[0]",
        "def f(a: mut[Array[i32, Literal[20]]]) -> bool:\n    v = a[1:]\n    same = v == v\n    a[0] = 1\n    return same",
    ]);
}

/// A module's own names come first, and it has only its own to import.
#[test]
fn a_module_can_use_the_names_itself() {
    let source = "
def min(a: i32, b: i32) -> i32:
    return 100

def max(find: i32) -> i32:
    return find

def f() -> i32:
    return min(1, 2) + max(3)
";
    assert_eq!(Program::new(source).int("f", &[]), 103);

    let mut compiler = Compiler::default();
    compiler.set_file("lib", "def f() -> None:\n    pass\n");
    compiler.set_file("test", "from lib import min\n");
    let errors = compiler.check();
    let messages: Vec<_> = errors.iter().map(|error| &*error.message).collect();
    assert_eq!(messages, ["`lib` has no `min`"]);
}
