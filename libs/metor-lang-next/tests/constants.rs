//! Functions that are generic over constants, and calls that say what for.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
class Mode(Enum):
    SLOW = 2
    FAST = 7

@dataclass
class Item:
    n: i32

    def plus[N: i32](self) -> i32:
        return self.n + N

type Two = Array[i32, Literal[2]]

def total[T: (i32, f64), N: u32](xs: Array[T, N]) -> T:
    all: T = 0
    for x in xs:
        all += x
    return all

def size[T, N: u32](xs: ref[Array[T, N]]) -> u32:
    return N * 10 + len(xs)

def filled[T: Copy, N: u32](x: T) -> Array[T, N]:
    return [x] * N

def trace[N: u32](m: ref[Array[i32, N, N]]) -> i32:
    all: i32 = 0
    for i in range(N):
        all += m[i, i]
    return all

def joined[N: u32, M: u32](a: Array[i32, N], b: Array[i32, M]) -> i32:
    return i32(N) * 10 + i32(M)

def reversed[N: u32](xs: Array[i32, N]) -> Array[i32, N]:
    out = [0] * len(xs)
    for i in range(N):
        out[i] = xs[N - 1 - i]
    return out

def through[N: u32](xs: Array[i32, N]) -> Array[i32, N]:
    return reversed(reversed(reversed(xs)))

def third[N: u32](xs: Array[i32, N]) -> i32:
    return xs[2]

def back[N: u32](xs: Array[i32, N]) -> i32:
    return xs[-2] * 10 + xs[-1]

def middle[N: u32](xs: ref[Array[i32, N]]) -> Slice[i32]:
    return xs[1:-1]

def crc[POLY: u16](xs: Slice[u8]) -> u16:
    crc: u16 = 0xFFFF
    for x in xs:
        crc ^= u16(x) << 8
        for i in range(8):
            high = crc & 0x8000 != 0
            crc <<= 1
            if high:
                crc ^= POLY
    return crc

def pick[FIRST: bool](a: i32, b: i32) -> i32:
    if FIRST:
        return a
    return b

def cost[M: Mode](n: i32) -> i32:  # ty: ignore[invalid-implicit-return]
    match M:
        case Mode.SLOW:
            return n * 100
        case Mode.FAST:
            return n

def low[N: i8]() -> i32:
    return i32(N)

def big[N: u64]() -> bool:
    return N == 18446744073709551615

def cast[T: (i8, i32, i64), U: (i32, f64)](x: T, y: U) -> T:
    return x + 1

def last[T: Copy](xs: Slice[T], otherwise: T) -> T:
    return otherwise if len(xs) == 0 else xs[-1]

def digits(xs: Slice[i32]) -> i32:
    n: i32 = 0
    for x in xs:
        n = n * 10 + x
    return n

";

#[test]
fn one_function_works_for_every_constant() {
    let functions: &[(&str, i64)] = &[
        ("return total([1, 2, n]) + total([n])", 13),
        ("return i32(total([0.5, 1.5]))", 2),
        ("return i32(size([True, False]) + size([Item(1)] ))", 33),
        ("return i32(size([[1, 2, 3], [4, 5, 6]]))", 22),
        // What the result is used for says how long it is.
        (
            "xs: Array[i32, Literal[3]] = filled(n)\nreturn digits(xs)",
            555,
        ),
        ("return digits(filled[_, Literal[4]](n))", 5555),
        ("return digits(filled[i32, Literal[2]](7))", 77),
        ("return total([1, 2] if n == 0 else filled(n))", 10),
        ("return trace([[1, 2], [3, n]]) + trace([[n]])", 11),
        ("return joined([1, 2, 3], [1])", 31),
        ("return joined[_, Literal[2]]([1], [1, n])", 12),
        ("return digits(reversed([1, 2, n]))", 521),
        ("return digits(through([1, 2, n, 7]))", 7521),
        ("return third([1, 2, n])", 5),
        ("return back([1, 2, n])", 25),
        ("xs = [1, 2, n, 4]\nreturn digits(middle(xs))", 25),
        // The check of `123456789` for CRC-16/CCITT-FALSE.
        (
            "xs: Array[u8, Literal[9]] = [0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39]\nreturn i32(crc[Literal[0x1021]](xs))",
            0x29B1,
        ),
        (
            "return pick[Literal[True]](1, 2) * 10 + pick[Literal[False]](1, 2)",
            12,
        ),
        (
            "return cost[Literal[Mode.SLOW]](n) + cost[Literal[Mode.FAST]](n)",
            505,
        ),
        ("return low[Literal[-128]]()", -128),
        ("return i32(big[Literal[18446744073709551615]]())", 1),
        ("return Item(3).plus[Literal[4]]()", 7),
        // Types can be said too, or be left to the arguments.
        ("return i32(cast[i8, _](127, 0.5))", -128),
        ("return cast[_, _](n, 0.5)", 6),
        ("return i32(cast[i64, f64](1, 2))", 2),
        ("return i32(last[f64]([1, 2], 0))", 2),
        ("xs = [1, 2]\nreturn last[i32](xs[:0], n)", 5),
        // Nothing is in an array of none.
        ("return total(filled[i32, Literal[0]](n))", 0),
    ];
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
fn an_index_past_the_end_traps() {
    let mut program = Program::new(&format!(
        "{HEAD}
def third_of_two() -> i32:
    return third([1, 2])

def back_of_one() -> i32:
    return back([1])

def middle_of_one() -> i32:
    return digits(middle([1]))

def first_of_none(n: i32) -> i32:
    return first(filled[i32, Literal[0]](n))

def first[N: u32](xs: Array[i32, N]) -> i32:
    return xs[0]

def by[N: i32](n: i32) -> i32:
    return n // N

def by_zero(n: i32) -> i32:
    return by[Literal[0]](n)
"
    ));
    for name in ["third_of_two", "back_of_one", "middle_of_one"] {
        assert!(program.traps(name, &[]), "{name}");
    }
    assert!(program.traps("first_of_none", &[1]));
    assert!(program.traps("by_zero", &[1]));
}

fn check_all(sources: &[&str]) {
    let wrong = sources
        .iter()
        .filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn bad_parameters_are_refused() {
    check_all(&[
        "def f[N: int]() -> None:  # ERR a constant has a width, as in `N: u32`\n    pass",
        "def f[N: f64]() -> None:  # ERR a constant is an integer, a `bool`, or an enum, as in `N: u32`\n    pass",
        "def f[N: Item]() -> None:  # ERR a constant is an integer, a `bool`, or an enum, as in `N: u32`\n    pass",
        "def f[N: Nope]() -> None:  # ERR a constant is an integer, a `bool`, or an enum, as in `N: u32`\n    pass",
        // Neither is the other.
        "def f[N: u32](x: N) -> None:  # ERR `N` is a constant, not a type\n    pass",
        "def f(x: Literal[3]) -> None:  # ERR this is a constant, not a type\n    pass",
        "def f[T](x: ref[T]) -> None:\n    y = T  # ERR `T` is a type, not a value",
        "def f[N: u32]() -> None:\n    N = 3\n    M = N",
        "def f[N: u32]() -> None:\n    N += 1  # ERR `N` is a constant",
        "M: i32 = 3\ndef f() -> None:\n    M += 1  # ERR `M` is a constant",
        // A length is a `u32`.
        "def f[N: u8](x: Array[i32, N]) -> None:  # ERR this has to be a `u32`, and `N` is a `u8`\n    pass",
        "def f[T](x: Array[i32, T]) -> None:  # ERR a length is written as `Literal[3]`, and is at least 1\n    pass",
        "def f[N: u32](x: Array[i32, N + 1]) -> None:  # ERR a length is written as `Literal[3]`, and is at least 1\n    pass",
        "def f[N: u8]() -> None:\n    x = [0] * N  # ERR how often is a constant `u32`, and at least 1",
        "def f[N: u32]() -> None:\n    x = [0] * (N + 1)  # ERR how often is a constant `u32`, and at least 1",
    ]);
}

/// What is right for one constant has to be right for every one.
#[test]
fn a_body_is_checked_by_itself() {
    check_all(&[
        "def f[N: u32]() -> i32:\n    return N  # ERR expected `i32`, found `u32`",
        "def f[N: u32]() -> Array[i32, N]:\n    return [1, 2]  # ERR this has to have N elements, and has 2",
        "def f[N: u32](a: Array[i32, N]) -> Two:\n    return a  # ERR expected `Array[i32, Literal[2]]`, found `Array[i32, N]`",
        "def f[N: u32, M: u32](a: Array[i32, N]) -> Array[i32, M]:\n    return a  # ERR expected `Array[i32, M]`, found `Array[i32, N]`",
        "def f[M: Mode]() -> i32:\n    match M:  # ERR this `match` needs a `case Mode.FAST`\n        case Mode.SLOW:\n            return 1",
        // The borrow checker looks at all of a body, whatever the constants are.
        "def f[B: bool](a: mut[Two]) -> u32:\n    a[0] = 0\n    v = a[:]\n    while B:\n        pass\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f[N: u32](a: mut[Array[i32, N]]) -> u32:\n    v = middle(a)\n    a[0] = 1  # ERR `v` still borrows `a`\n    return len(v)",
        "def f[N: u32]() -> Slice[i32]:\n    a = filled[i32, N](0)\n    return middle(a)  # ERR `a` does not outlive this call",
        "def f[N: u32](x: Item) -> None:\n    for i in range(N):\n        y = x  # ERR `x` was moved to `y`",
    ]);
}

#[test]
fn bad_calls_are_refused() {
    check_all(&[
        "def f() -> None:\n    filled(1)  # ERR nothing here says what `N` is in `filled`; write it, as in `filled[..](..)`",
        "def f() -> None:\n    pick(1, 2)  # ERR nothing here says what `FIRST` is in `pick`",
        "def f() -> None:\n    filled[i32, _](1)  # ERR nothing here says what `N` is in `filled`",
        "def f() -> u32:\n    return len(filled(1))  # ERR give this a name first",
        "def f() -> i32:\n    return trace([[1, 2]])  # ERR this has to have 2 elements, and has 1",
        "def f() -> Two:\n    return reversed([1, 2, 3])  # ERR expected `Array[i32, Literal[2]]`, found `Array[i32, Literal[3]]`",
        // As many as there are, and each of its kind.
        "def f() -> None:\n    filled[i32](1)  # ERR `filled[T, N]` has 2 type parameters, and this gives 1; write `_` for what the call says",
        "def f() -> None:\n    digits[i32]([1])  # ERR `digits` has no type parameters",
        "def f() -> None:\n    len[i32]([1])  # ERR `len` has no type parameters",
        "def f() -> None:\n    Item[i32](1)  # ERR `Item` has no type parameters",
        "def f() -> None:\n    joined[i32, _]([1], [1])  # ERR this has to be a `u32`, as in `Literal[3]`",
        "def f() -> None:\n    joined[3, _]([1], [1])  # ERR this has to be a `u32`, as in `Literal[3]`",
        "def f() -> None:\n    last[Literal[3]]([1], 1)  # ERR this is a constant, not a type",
        "def f() -> None:\n    pick[Literal[1]](1, 2)  # ERR this has to be a `bool`, as in `Literal[True]`",
        "def f() -> None:\n    cost[Literal[7]](1)  # ERR this has to be a `Mode`, as in `Literal[Mode.SLOW]`",
        "def f() -> None:\n    cost[Literal[Mode.NONE]](1)  # ERR this has to be a `Mode`, as in `Literal[Mode.SLOW]`",
        "def f() -> None:\n    low[Literal[200]]()  # ERR 200 does not fit `i8`",
        "def f() -> None:\n    crc[Literal[-1]]([1])  # ERR -1 does not fit `u16`",
        "def f[N: u8]() -> None:\n    low[N]()  # ERR this has to be a `i8`, and `N` is a `u8`",
        // What is written has to fit the arguments.
        "def f(x: i32) -> None:\n    last[f64]([1.0], x)  # ERR expected `f64`, found `i32`",
        "def f(x: Two) -> None:\n    total[_, Literal[3]](x)  # ERR expected `Array[i32, Literal[3]]`, found `Array[i32, Literal[2]]`",
        "def f(x: Two) -> None:\n    size[bool, _](x)  # ERR expected `Array[bool, _]`, found `Array[i32, Literal[2]]`",
        // One that is known late.
        "def f() -> i32:\n    xs = filled(1)\n    n = xs[-3]  # ERR this is outside an `Array[i32, Literal[2]]`\n    return digits(xs) + joined[Literal[2], _](xs, xs)",
    ]);
}
