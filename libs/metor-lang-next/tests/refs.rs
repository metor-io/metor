//! Functions that return a `ref[T]`.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@dataclass
class Item:
    n: i32
    size: f64 = 0.5

    def itself(self) -> ref[Item]:
        return self

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

@derive(Copy)
@dataclass
class Part:
    rest: Slice[i32]

@dataclass
class Pair[A, B]:
    a: A
    b: B

    def first(self) -> ref[A]:
        return self.a

    def second(self) -> ref[B]:
        return self.b

@dataclass
class Bag:
    items: Array[Item, Literal[3]]
    at: Point

    def get(self, i: u32) -> ref[Item]:
        return self.items[i]

    def change(self: mut[Self], i: u32) -> ref[Item]:
        self.items[i].n += 1
        return self.items[i]

    def point(self) -> ref[Point]:
        return self.at

def pick[T](xs: Slice[T], i: u32) -> ref[T]:
    return xs[i]

def either[T](a: ref[T], b: ref[T], first: bool) -> ref[T]:
    if first:
        return a
    return b

def find_key[K: Eq, V](keys: Slice[K], values: Slice[V], key: ref[K]) -> ref[V]:
    i = find(keys, key)
    return values[0 if i is None else i]

def put[T](a: mut[T], x: T) -> mut[T]:
    a = x
    return a

def put_ref[T](a: mut[T], x: T) -> ref[T]:
    a = x
    return a

def read(x: ref[Item]) -> i32:
    return x.n

@dataclass
class Box:
    one: Item | None
    count: i32 | None
    items: Array[Item, Literal[3]]

    def got(self, i: u32) -> ref[Item] | None:
        if i == 9:
            return self.one
        if i >= len(self.items):
            return None
        return self.items[i]

def box(n: i32) -> Box:
    return Box(Item(n + 9), n, [Item(n), Item(n + 1), Item(n + 2)])

def look_up[K: Eq, V](keys: Slice[K], values: Slice[V], key: ref[K]) -> ref[V] | None:
    i = find(keys, key)
    if i is None:
        return None
    return values[i]

def same[T](x: ref[T] | None) -> ref[T] | None:
    return x

def some[T](x: ref[T]) -> ref[T] | None:
    return x

def or_else[T](x: ref[T] | None, other: ref[T]) -> ref[T]:
    if x is None:
        return other
    return x

def peek(x: ref[Item] | None) -> i32:
    return -1 if x is None else x.n

def bag(n: i32) -> Bag:
    return Bag([Item(n), Item(n + 1), Item(n + 2)], Point(7, 8))

";

#[test]
fn what_is_returned_can_be_read() {
    let cases = [
        ("b = bag(n)\nreturn b.get(1).n", 6),
        ("b = bag(n)\nreturn read(b.get(2))", 7),
        (
            "b = bag(n)\nx = borrow(b.get(1))\nreturn x.n * 10 + read(x)",
            66,
        ),
        // Two can be there at once, and the bag can still be read.
        (
            "b = bag(n)\nx = borrow(b.get(0))\ny = borrow(b.get(2))\nreturn x.n * 100 + y.n * 10 + b.items[1].n",
            576,
        ),
        (
            "b = bag(n)\nx = copy(b.get(0))\nb.items[0].n = 1\nreturn x.n",
            5,
        ),
        // What is Copy is copied without being asked.
        (
            "b = bag(n)\np = b.point()\np.x += 1\nreturn p.x * 10 + b.at.x",
            87,
        ),
        ("b = bag(n)\nreturn b.change(1).n", 7),
        ("b = bag(n)\nreturn b.get(0).itself().itself().n", 5),
        ("b = bag(n)\nreturn pick(b.items[:], 2).n", 7),
        ("xs = [n, 6]\nreturn pick(xs[:], 1) + pick(xs[:], 0)", 11),
        (
            "a = Item(n)\nb = Item(3)\nx = borrow(either(a, b, n > 9))\nreturn x.n",
            3,
        ),
        ("return either(n, 3, True) + either(1, n, True)", 6),
        (
            "p = Pair(Item(n), 2)\nreturn p.first().n * 10 + p.second()",
            52,
        ),
        (
            "p = Pair(Pair(1, Item(n)), 2.5)\nx = borrow(p.first().second())\nreturn x.n",
            5,
        ),
        (
            "keys = [u8(1), 2]\nvalues = [Item(n), Item(9)]\nx = borrow(find_key(keys, values, 2))\nreturn x.n",
            9,
        ),
        // The key is not part of what comes back.
        (
            "keys = [Item(1), Item(2)]\nvalues = [Point(n, 1), Point(9, 1)]\nkey = Item(2)\nx = borrow(pick(values[:], 1))\nkey.n = 3\nreturn x.x + key.n",
            12,
        ),
        (
            "b = bag(n)\nmatch b.get(1):\n    case Item(n=m):\n        return m",
            6,
        ),
        (
            "b = bag(n)\nx = borrow(b.get(0))\nfor other in b.items:\n    if other.n > 6:\n        return x.n * 10 + other.n\nreturn 0",
            57,
        ),
        (
            "b = bag(n)\nsum = 0\nfor i in range(u32(3)):\n    x = borrow(b.get(i))\n    sum += x.n\nreturn sum",
            18,
        ),
        ("b = bag(n)\nreturn 1 if b.get(0) == Item(n) else 0", 1),
        // Anything with a name can be borrowed, and what can change still be read.
        (
            "b = bag(n)\nx = borrow(b.items[0])\ny = borrow(b.items[0])\nreturn x.n * 100 + y.n * 10 + b.items[0].n",
            555,
        ),
        (
            "xs = [Item(n), Item(6)]\nys = xs[:]\nx = borrow(ys[1])\nreturn x.n",
            6,
        ),
        (
            "b = bag(n)\nx = borrow(b.at)\ny = x\ny.x = 1\nreturn x.x * 10 + y.x",
            71,
        ),
        (
            "b = bag(n)\nx = borrow_mut(b.items[0])\ny = borrow(x)\nm = y.n\nx.n = 1\nreturn m * 10 + b.items[0].n",
            51,
        ),
        // One that may not be there.
        (
            "b = box(n)\nx = borrow(b.got(1))\nif x is None:\n    return -1\nreturn x.n",
            6,
        ),
        (
            "b = box(n)\nx = borrow(b.got(4))\nreturn 1 if x is None else 0",
            1,
        ),
        ("b = box(n)\nreturn 1 if b.got(4) is None else 0", 1),
        (
            "b = box(n)\nreturn peek(b.got(9)) * 10 + peek(b.got(3))",
            139,
        ),
        (
            "b = box(n)\nx = borrow(b.one)\nreturn 0 if x is None else x.n",
            14,
        ),
        (
            "b = box(n)\nb.one = None\nx = borrow(b.one)\nreturn peek(x) + peek(b.got(9)) + peek(b.one)",
            -3,
        ),
        (
            "b = box(n)\nx = copy(b.got(9))\nb.one = None\nreturn peek(x)",
            14,
        ),
        (
            "b = box(n)\nmatch b.got(2):\n    case Item(n=m):\n        return m\n    case None:\n        return 0",
            7,
        ),
        (
            "b = box(n)\nmatch b.got(3):\n    case Item(n=m):\n        return m\n    case None:\n        return 0",
            0,
        ),
        (
            "b = box(n)\nreturn or_else(b.got(1), b.items[0]).n * 100 + or_else(b.got(3), b.items[0]).n",
            605,
        ),
        (
            "b = box(n)\nreturn peek(same(same(b.one))) * 10 + peek(some(b.items[0]))",
            145,
        ),
        (
            "b = box(n)\nsum = 0\nfor i in range(u32(5)):\n    x = borrow(b.got(i))\n    if x is None:\n        break\n    sum += x.n\nreturn sum",
            18,
        ),
        // Of a number, that is a value, as it is without the `None`.
        (
            "keys = [Item(1), Item(2)]\nvalues = [n, 9]\nx = look_up(keys, values, Item(1))\nvalues[0] = 1\nreturn 0 if x is None else x",
            5,
        ),
        (
            "keys = [Item(1), Item(2)]\nvalues = [n, 9]\nreturn 1 if look_up(keys, values, Item(3)) is None else 0",
            1,
        ),
        (
            "x = some(n)\ny = same(x)\nz = same(some(3))\nreturn (0 if y is None else y) * 10 + or_else(z, 1)",
            53,
        ),
        (
            "keys = [u8(1), 2]\nvalues = [Item(n), Item(9)]\nreturn peek(look_up(keys, values, 2)) * 10 + peek(look_up(keys, values, 3))",
            89,
        ),
    ];
    let mut source = HEAD.to_string();
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[5]), *want, "{body}");
    }
}

#[test]
fn it_is_only_read() {
    let cases = [
        "def f(b: mut[Bag]) -> None:\n    b.get(0).n = 1  # ERR `get` returns a `ref`, which is read-only",
        "def f(b: mut[Bag]) -> None:\n    x = borrow(b.get(0))\n    x.n = 1  # ERR `x` is a read-only borrow; make it with `borrow_mut` to change it",
        "def f(b: mut[Bag]) -> None:\n    x = borrow(b.get(0))\n    x = Item(1)  # ERR `x` is a read-only borrow; assign to a new name",
        "def f(b: ref[Bag]) -> None:\n    put(b.get(0), Item(1))  # ERR `put` needs `mut[Item]`, but `get` returns a `ref`, which is read-only",
        "def f(b: ref[Bag]) -> mut[Item]:\n    return b.get(0)  # ERR `get` returns a `ref`, which is read-only",
        "def f(b: ref[Bag]) -> Item:\n    return b.get(0)  # ERR cannot move out of a borrow",
        "def f(b: ref[Bag]) -> None:\n    x = b.get(0)  # ERR cannot move out of a borrow",
        "def f(b: mut[Bag]) -> None:\n    x = borrow(b.at)\n    x.x = 1  # ERR `x` is a read-only borrow; make it with `borrow_mut` to change it",
        "def f(b: ref[Bag]) -> None:\n    x = borrow_mut(b.at)  # ERR `b` is a read-only borrow; declare it `mut[Bag]`",
        "def f(b: ref[Bag]) -> None:\n    x = borrow_mut(b.get(0))  # ERR `get` returns a `ref`, which is read-only",
        "def f(b: mut[Box]) -> None:\n    x = borrow_mut(b.one)  # ERR `borrow_mut` does not work on an optional yet",
        "def f() -> None:\n    n = 1\n    x = borrow(n)  # ERR this is only read, and a `i64` is copied, so leave out `borrow`",
        "def f() -> None:\n    x = borrow(Item(1))  # ERR `borrow` needs something that has a name",
        "def f(b: mut[Bag]) -> None:\n    x = borrow(b.at)\n    x = borrow_mut(b.at)  # ERR `x` is already a `Point`; use another name",
        // A part of it is no other.
        "def f(p: ref[Pair[Pair[Item, i32], i32]]) -> None:\n    x = borrow(p.first())\n    y = borrow(x.a)\n    y.n = 1  # ERR `y` is a read-only borrow; make it with `borrow_mut` to change it",
        "def f() -> i32:\n    x = borrow(either(1, 2, True))  # ERR this is only read, and a `i64` is copied, so leave out `borrow`\n    return 1",
        "def f(p: ref[Point | None]) -> None:  # ERR write this as `ref[..] | None`\n    pass",
        "def f(p: ref[Point] | None) -> ref[Point | None]:  # ERR write this as `ref[..] | None`\n    return p",
        "def f(p: mut[Point] | None) -> None:  # ERR this cannot be optional yet\n    pass",
        "def f(p: mut[Point | None]) -> None:  # ERR this cannot be optional yet\n    pass",
        "@dataclass\nclass C:\n    p: ref[Point] | None  # ERR only a parameter or a result can be `ref`",
        "def f(b: ref[Box]) -> i32:\n    return b.got(1).n  # ERR this is a `Item | None`; check that it is not `None` first",
        "def f(b: ref[Box]) -> None:\n    x = borrow(b.one)\n    if x is not None:\n        x.n = 1  # ERR `x` is a read-only borrow; make it with `borrow_mut` to change it",
        "def f(b: mut[Box]) -> None:\n    x = borrow(b.one)\n    x = None  # ERR `x` is a read-only borrow; assign to a new name",
        "def f(b: ref[Box]) -> None:\n    x = borrow(b.count)  # ERR this is only read, and a `i32 | None` is copied, so leave out `borrow`",
        "def f(b: ref[Box]) -> None:\n    x = b.got(0)  # ERR cannot move out of a borrow",
        "def f() -> ref[Item] | None:\n    return Item(1)  # ERR this lends its result, so return something that has a name",
        // What it was found to be is not what it is now.
        "def f(b: ref[Box]) -> i32:\n    x = borrow(b.one)\n    if x is not None:\n        x = borrow(b.got(7))\n        return x.n  # ERR this is a `Item | None`; check that it is not `None` first\n    return 0",
        "def f(xs: Slice[i32]) -> ref[Slice[i32]]:  # ERR a `Slice` is always a read-only borrow\n    return xs",
        "@export\ndef f(n: i32) -> ref[i32]:  # ERR what a host calls cannot lend its result; return a value\n    return n",
        "def f(b: ref[Bag]) -> ref[Item]:\n    return Item(1)  # ERR this lends its result, so return something that has a name",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn it_borrows_what_it_came_from() {
    let cases = [
        "def f() -> None:\n    b = bag(1)\n    x = borrow(b.get(0))\n    b.items[0].n = 2  # ERR `x` still borrows `b`\n    read(x)",
        "def f() -> None:\n    b = bag(1)\n    x = borrow(b.get(0))\n    c = b  # ERR `x` still borrows `b`\n    read(x)",
        "def f() -> None:\n    b = bag(1)\n    x = borrow(b.items[1])\n    b.items[0].n = 2\n    y = borrow(b.at)\n    b.at = Point(1, 2)  # ERR `y` still borrows `b.at`\n    read(x)\n    z = y.x",
        "def f() -> None:\n    b = bag(1)\n    x = borrow_mut(b.at)\n    y = borrow(b.at)  # ERR `x` still borrows `b.at`\n    x.x = y.x",
        // Until it is not used.
        "def f() -> None:\n    b = bag(1)\n    x = borrow(b.get(0))\n    read(x)\n    b.items[0].n = 2",
        // It was lent to change it, for as long as the result is there.
        "def f() -> i32:\n    b = bag(1)\n    x = borrow(b.change(0))\n    n = b.items[1].n  # ERR `x` still borrows `b`\n    return n + x.n",
        "def f() -> None:\n    xs = [Item(1), Item(2)]\n    x = borrow(pick(xs[:], 0))\n    xs[1].n = 2  # ERR `x` still borrows `xs`\n    read(x)",
        "def f() -> None:\n    a = Item(1)\n    b = Item(2)\n    x = borrow(either(a, b, True))\n    b.n = 2  # ERR `x` still borrows `b`\n    read(x)",
        // The key is no part of the result, whose type is another.
        "def f(values: Slice[Item]) -> i32:\n    keys = [Point(1, 1)]\n    x = borrow(only(keys, values))\n    keys[0].x = 2\n    return x.n\n\ndef only(keys: Slice[Point], values: Slice[Item]) -> ref[Item]:\n    return values[0]",
        "def f() -> ref[Item]:\n    b = bag(1)\n    return b.get(0)  # ERR `b` does not outlive this call",
        "def f() -> ref[Item]:\n    a = Item(1)\n    return a  # ERR `a` does not outlive this call",
        "def f(a: Item) -> ref[Item]:\n    return a  # ERR `a` does not outlive this call",
        "def f[T](a: T) -> ref[T]:\n    return a  # ERR `a` does not outlive this call",
        "def f(b: ref[Bag]) -> ref[Item]:\n    x = copy(b)\n    return x.get(1)  # ERR `x` does not outlive this call",
        "def f(b: ref[Bag]) -> ref[Item]:\n    x = borrow(b.get(1))\n    return x",
        "def f(b: ref[Bag]) -> ref[Item]:  # ERR not every path returns a `Item`\n    if b.at.x > 1:\n        return b.get(1)",
        "def f() -> None:\n    b = box(1)\n    x = borrow(b.got(0))\n    b.items[1].n = 2  # ERR `x` still borrows `b`\n    peek(x)",
        "def f() -> None:\n    b = box(1)\n    x = borrow(b.one)\n    b.one = None  # ERR `x` still borrows `b.one`\n    peek(x)",
        "def f() -> None:\n    b = box(1)\n    x = borrow(b.one)\n    b.items[0].n = 1\n    peek(x)",
        "def f() -> ref[Item] | None:\n    b = box(1)\n    return b.one  # ERR `b` does not outlive this call",
        "def f() -> ref[Item] | None:\n    a = Item(1)\n    return a  # ERR `a` does not outlive this call",
        "def f[T](a: T) -> ref[T] | None:\n    return a  # ERR `a` does not outlive this call",
        // What slices in the result view.
        "def f(old: Slice[i32]) -> Slice[i32]:\n    new = [1, 2]\n    v = Part(old)\n    return put(v, Part(new[:])).rest  # ERR `new` does not outlive this call",
        "def f(old: Slice[i32]) -> Slice[i32]:\n    new = [1, 2]\n    v = Part(old)\n    return put_ref(v, Part(new[:])).rest  # ERR `new` does not outlive this call",
        "def f(old: Slice[i32]) -> i32:\n    new = [1, 2]\n    v = Part(old)\n    w = borrow_mut(put(v, Part(new[:])))\n    new[0] = 7  # ERR `w` still borrows `new`\n    return w.rest[0]",
        "def f() -> i32:\n    new = [1, 2]\n    p = Pair(Part(new[:]), 1)\n    x = borrow(p.first())\n    new[0] = 7  # ERR `x` still borrows `new`\n    return x.rest[0]",
        "def f(xs: Slice[i32]) -> Slice[i32]:\n    p = Pair(Part(xs), 1)\n    return p.first().rest",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}
