//! `xs[a:b] = ys`

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

@dataclass
class Item:
    n: i32

@dataclass
class Window[T: Copy, N: u32](Sliced[T]):
    kept: Array[T, N]

    def push(self: mut[Self], x: T) -> None:
        shift_left(self.kept, x)

    def __slice__(self, start: u32, end: u32) -> Slice[T]:
        return self.kept[start:end]

    def __len__(self) -> u32:
        return N

    def __getitem__(self, i: u32) -> ref[T]:
        return self.kept[i]

@dataclass
class Swapped(SlicedMut[i32]):
    xs: Array[i32, Literal[4]]

    def __len__(self) -> u32:
        return 4

    def __getitem__(self, i: u32) -> ref[i32]:
        return self.xs[i]

    def __getitem_mut__(self: mut[Self], i: u32) -> mut[i32]:
        return self.xs[i]

    def __slice__(self, start: u32, end: u32) -> Slice[i32]:
        return self.xs[start:end]

    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[i32]) -> None:
        self.xs[start:end] = values
        self.xs[start] = -1

type Ints = FixedList[i32, Literal[5]]

def ints(n: i32) -> Ints:
    xs: Ints = FixedList()
    for i in range(n):
        xs.append(i + 1)
    return xs

def digits(xs: Slice[i32]) -> i32:
    all = 0
    for x in xs:
        all = all * 10 + x
    return all

def next_of(i: mut[u32]) -> i32:
    i += 1
    return i32(i)

def put[T: Copy](xs: mut[Array[T, Literal[4]]], ys: Slice[T], at: u32) -> None:
    xs[at:at + len(ys)] = ys

";

const TRAPS: i32 = i32::MIN;

#[test]
fn slices_are_assigned() {
    let cases = [
        ("a = [1, 2, 3, 4]\na[1:3] = [7, 8]\nreturn digits(a)", 1784),
        (
            "a = [1, 2, 3, 4]\nb = copy(a)\na[:-1] = b[1:]\nreturn digits(a)",
            2344,
        ),
        // Moving all along, whatever the size of an element.
        (
            "a = [1, 2, 3, 4]\nx = shift_left(a, 5)\nreturn digits(a) * 10 + x",
            23451,
        ),
        (
            "a = [1, 2, 3, 4]\nx = shift_right(a, 5)\nreturn digits(a) * 10 + x",
            51234,
        ),
        (
            "a = [7]\nx = shift_left(a, 5)\nreturn digits(a) * 100 + x * 10 + shift_right(a, 6)",
            575,
        ),
        (
            "a: Array[u8, Literal[3]] = [1, 2, 3]\nshift_right(a, 4)\nreturn i32(a[0]) * 100 + i32(a[1]) * 10 + i32(a[2])",
            412,
        ),
        (
            "ps = [Point(1, 2), Point(3, 4), Point(5, 6)]\np = shift_left(ps, Point(7, 8))\nreturn ps[0].x * 1000 + ps[1].y * 100 + ps[2].x * 10 + p.y",
            3672,
        ),
        (
            "m = [[1, 2], [3, 4]]\nshift_left(m, [5, 6])\nreturn digits(m[0]) * 100 + digits(m[1])",
            3456,
        ),
        (
            "a = [1, 2, 3]\nb = [4, 5]\nvs = [a[:], b[:]]\nshift_left(vs, a[1:])\nreturn digits(vs[0]) * 1000 + digits(vs[1])",
            45023,
        ),
        (
            "a = [1, 2, 3, 4]\nb = [5, 6]\na[2:] = b\nb[0] = 9\nreturn digits(a)",
            1256,
        ),
        (
            "a = [1, 2, 3, 4]\nk = u32(n)\na[k:k + 2] = [0, 0]\nreturn digits(a)",
            1200,
        ),
        (
            "a = [1, 2, 3, 4]\nk = u32(n) + 2\nb = [0]\na[k:] = b[:0]\nreturn digits(a)",
            1234,
        ),
        (
            "a = [1, 2, 3, 4]\nk = u32(n)\na[:k], a[k:] = [5, 6], [7, 8]\nreturn digits(a)",
            5678,
        ),
        (
            "a = [1, 2, 3, 4]\nput(a, [8, 9], 2)\nreturn digits(a)",
            1289,
        ),
        (
            "a = [1, 2, 3, 4]\nb = borrow_mut(a)\nb[:2] = [8, 9]\nreturn digits(a)",
            8934,
        ),
        (
            "a: Array[u8, Literal[3]] = [1, 2, 3]\na[1:] = [1, 2]\nreturn i32(a[0]) * 100 + i32(a[1]) * 10 + i32(a[2])",
            112,
        ),
        (
            "ps = [Point(1, 2)] * 3\nps[1:] = [Point(3, 4), Point(5, 6)]\nqs = copy(ps)\nps[:2] = qs[1:]\nreturn ps[0].x * 100 + ps[1].y * 10 + ps[2].x",
            365,
        ),
        (
            "m = [[1, 2], [3, 4], [5, 6]]\nk = copy(m)\nm[:-1] = k[1:]\nm[2][1:] = [9]\nreturn digits(m[0]) * 10000 + digits(m[1]) * 100 + digits(m[2])",
            345659,
        ),
        (
            "w = Window([1, 2, 3])\nw.push(4)\nw.push(5)\nreturn digits(w.kept)",
            345,
        ),
        (
            "a = [1, 2, 3]\nb = [4, 5]\nvs = [a[:], b[:], a[1:]]\nvs[:2] = [b[:], a[1:]]\nreturn digits(vs[0]) * 1000 + digits(vs[1])",
            45023,
        ),
        (
            "a = [1, 2, 3, 4]\nb = copy(a)\nfor i in range(n):\n    a[:-1] = b[1:]\n    b = copy(a)\n    a[0] += 1\nreturn digits(a)",
            4444,
        ),
        // The value comes first, and then the range.
        (
            "a = [1, 2, 3, 4]\ni: u32 = 0\na[i:i + 1] = [next_of(i) * 7]\nreturn digits(a)",
            1734,
        ),
        (
            "xs = ints(4)\ni: u32 = 0\nxs[i:i + 1] = [next_of(i) * 7]\nreturn digits(xs[:])",
            1734,
        ),
        // Lists, and other classes.
        ("xs = ints(4)\nxs[1:3] = [7, 8]\nreturn digits(xs[:])", 1784),
        (
            "xs = ints(4)\nys = ints(2)\nxs[-2:] = ys[:]\nreturn digits(xs[:])",
            1212,
        ),
        (
            "xs = ints(3)\na = [1]\nxs[3:] = a[:0]\nreturn digits(xs[:])",
            123,
        ),
        (
            "s = Swapped([1, 2, 3, 4])\ns[2:4] = [8, 9]\nreturn s.xs[1] * 100 + s.xs[2] * 10 + s.xs[3]",
            199,
        ),
        // Another number of elements.
        ("a = [1, 2, 3, 4]\na[1:3] = [7]\nreturn 0", TRAPS),
        (
            "a = [1, 2, 3, 4]\nk = u32(n)\nb = [1, 2, 3]\na[k:] = b\nreturn 0",
            TRAPS,
        ),
        (
            "a = [1, 2, 3, 4]\nk = u32(n)\nb = [0]\na[k + 1:k] = b[:0]\nreturn 0",
            TRAPS,
        ),
        (
            "a = [1, 2, 3, 4]\nk = u32(n) + 3\nb = [0]\na[k:] = b[:0]\nreturn 0",
            TRAPS,
        ),
        ("xs = ints(3)\nxs[2:4] = [1, 2]\nreturn 0", TRAPS),
        ("xs = ints(3)\nxs[1:] = [1]\nreturn 0", TRAPS),
    ];
    let mut source = HEAD.to_string();
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        let name = format!("f{i}");
        match *want {
            TRAPS => assert!(program.traps(&name, &[2]), "{body}"),
            want => assert_eq!(program.int(&name, &[2]), i64::from(want), "{body}"),
        }
    }
}

#[test]
fn wrong_uses_are_refused() {
    let cases = [
        "def f(xs: Slice[i32]) -> None:\n    xs[:1] = [1]  # ERR a `Slice` is read-only",
        "def f(xs: ref[Array[i32, Literal[3]]]) -> None:\n    xs[:1] = [1]  # ERR `xs` is a read-only borrow; declare it",
        "def f(xs: Array[i32, Literal[3]]) -> i32:\n    xs[:1] = [1]  # ERR `xs` is a copy, so this would not change what the caller has\n    return xs[0]",
        "def f(xs: mut[Array[Item, Literal[3]]]) -> None:\n    xs[:1] = [Item(1)]  # ERR assigning to a slice copies, and `Item` is not `Copy`",
        "def f(xs: mut[FixedList[Item, Literal[3]]]) -> None:\n    xs[:1] = [Item(1)]  # ERR assigning to a slice copies, and `Item` is not `Copy`",
        "def f[T](xs: mut[Array[T, Literal[3]]]) -> None:\n    xs[1:] = xs[:2]  # ERR assigning to a slice copies, and `T` is not `Copy`",
        "def f(xs: mut[Array[i32, Literal[3]]]) -> None:\n    xs[:1] = 1  # ERR expected `Slice[i32]`, found an integer",
        "def f(xs: mut[Array[i32, Literal[3]]]) -> None:\n    xs[:1] += [1]  # ERR `+` does not work on",
        "def f(xs: mut[Array[i32, Literal[3]]]) -> None:\n    xs[:4] = [1]  # ERR this range is out of order or past the end",
        "def f(xs: mut[Array[i32, Literal[3]]]) -> None:\n    y = borrow_mut(xs[:2])  # ERR a `Slice` is a borrow already",
        "def f(w: mut[Window[i32, Literal[3]]]) -> None:\n    w[:1] = [1]  # ERR `Window[i32, Literal[3]]` is no `SlicedMut`",
        "def f(xs: ref[Ints]) -> None:\n    xs[:1] = [1]  # ERR `xs` is a read-only borrow; declare it `mut[FixedList[i32, Literal[5]]]`",
        "def f(xs: mut[Array[i32, Literal[4]]]) -> None:\n    xs[1:][:2] = [1, 2]  # ERR a `Slice` is read-only",
        "def f(xs: mut[Ints]) -> None:\n    xs.__set_slice__(0, 1, [1])  # ERR write this as `xs[a:b] = ..`",
        // What borrows what.
        "def f() -> i32:\n    a = [1, 2, 3]\n    b = a[1:]\n    a[:1] = [4]  # ERR `b` still borrows `a`\n    return b[0]",
        "def f() -> i32:\n    a = [1, 2, 3]\n    b = a[1:]\n    a[:2] = b  # ERR `a` is already borrowed\n    return a[0]",
        "def f(a: mut[Array[i32, Literal[3]]]) -> None:\n    a[:-1] = a[1:]  # ERR `a` is already borrowed",
        "def f(a: mut[Array[Slice[i32], Literal[3]]]) -> None:\n    a[:-1] = a[1:]  # ERR `a` is already borrowed",
        "def f(xs: mut[Ints]) -> None:\n    xs[:1] = xs[1:]  # ERR `xs` is already borrowed",
        "def f() -> i32:\n    vs = [[1][:]] * 2\n    a = [1, 2, 3]\n    vs[:1] = [a[:]]\n    a[0] = 5  # ERR `vs` still borrows `a`\n    return vs[0][0]",
        "@dataclass\nclass C:\n    n: i32\n    def __set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[i32]) -> None:  # ERR only a class that names `SlicedMut` has this\n        pass",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}
