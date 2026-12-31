//! `xs[key]`, `xs[a:b]`, `len(xs)`, and `for x in xs`, for classes.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
@dataclass
class Item:
    n: i32

    def bump(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i32

@dataclass
class Ring[T, N: u32](SeqMut[T]):
    items: Array[T, N]
    first: u32
    reads: i32 = 0

    def __len__(self) -> u32:
        return N

    def __getitem__(self, i: u32) -> ref[T]:
        return self.items[(self.first + i) % N]

    def __getitem_mut__(self: mut[Self], i: u32) -> mut[T]:
        return self.items[(self.first + i) % N]

class Name(Enum):
    ONE = 0
    TWO = 1

@dataclass
class Table(IndexMut[Name, Item]):
    one: Item
    two: Item

    def __getitem__(self, name: Name) -> ref[Item]:
        if name == Name.ONE:
            return self.one
        return self.two

    def __getitem_mut__(self: mut[Self], name: Name) -> mut[Item]:
        if name == Name.ONE:
            return self.one
        return self.two

@dataclass
class Grid(IndexMut[tuple[u32, u32], i32]):
    cells: Array[i32, Literal[6]]

    def __getitem__(self, at: ref[tuple[u32, u32]]) -> ref[i32]:
        return self.cells[at[0] * 3 + at[1]]

    def __getitem_mut__(self: mut[Self], at: ref[tuple[u32, u32]]) -> mut[i32]:
        return self.cells[at[0] * 3 + at[1]]

@dataclass
class Ends(Seq[Point]):
    ends: Array[Point, Literal[2]]

    def __len__(self) -> u32:
        return 2

    def __getitem__(self, i: u32) -> ref[Point]:
        return self.ends[i]

@dataclass
class Map[K: Eq, V](Index[K, V]):
    keys: FixedList[K, Literal[4]]
    values: FixedList[V, Literal[4]]

    def get(self, key: ref[K]) -> ref[V] | None:
        i = find(self.keys[:], key)
        if i is None:
            return None
        return self.values[i]

    def __getitem__(self, key: ref[K]) -> ref[V]:
        i = find(self.keys[:], key)
        return self.values[4 if i is None else i]

type Items = FixedList[Item, Literal[4]]

def items(n: i32) -> Items:
    xs: Items = FixedList()
    for i in range(n):
        xs.append(Item(i + 1))
    return xs

def ring(n: i32) -> Ring[Item, Literal[3]]:
    return Ring([Item(n), Item(n + 1), Item(n + 2)], 1)

def add(x: mut[i32], by: i32) -> i32:
    x += by
    return by

def next_of(i: mut[u32]) -> u32:
    i += 1
    return i

def edit[S: SlicedMut[i32]](xs: mut[S]) -> i32:
    xs[0] += 1
    xs[1:] = [7, 8]
    all = 0
    for x in xs:
        all = all * 10 + x
    # ty does not know of `__slice__`.
    part = xs[:2]  # ty: ignore[invalid-argument-type]
    return all * 10 + part[1] + i32(len(xs))  # ty: ignore[not-subscriptable]

def add_last[N: u32](xs: mut[Array[i32, N]], x: i32) -> None:
    xs[-1] += x

def sum[S: Seq[i32]](xs: ref[S]) -> i32:
    all = 0
    for x in xs:
        all += x
    return all * 10 + i32(len(xs))

def first[S: Seq[Item]](xs: ref[S]) -> ref[Item]:
    return xs[0]

def middle[S: Sliced[Item]](xs: ref[S]) -> Slice[Item]:
    return xs[1:-1]  # ty: ignore[invalid-argument-type, invalid-explicit-return]

@dataclass
class Row[S: Seq[i32]]:
    xs: S

    def sum(self) -> i32:
        return sum(self.xs)

def total(xs: Slice[Item]) -> i32:
    all = 0
    for x in xs:
        all += x.n
    return all

";

#[test]
fn classes_are_indexed() {
    let cases = [
        ("xs = items(n - 1)\nreturn xs[0].n * 10 + xs[3].n", 14),
        ("xs = items(3)\nxs[1].n = n\nreturn total(xs[:])", 9),
        ("xs = items(3)\nxs[1] = Item(n)\nreturn total(xs[:])", 9),
        ("xs = items(3)\nxs[1].n += n\nreturn xs[1].n", 7),
        ("xs = items(3)\nreturn xs[2].bump() * 10 + xs[2].n", 44),
        ("xs = items(3)\nreturn add(xs[2].n, 4) * 10 + xs[2].n", 47),
        (
            "xs = items(3)\nx = borrow_mut(xs[1])\nx.n = n\nreturn total(xs[:])",
            9,
        ),
        (
            "xs = items(3)\nx = borrow(xs[1])\ny = borrow(xs[2])\nreturn x.n * 10 + y.n + i32(len(xs))",
            26,
        ),
        (
            "xs = items(4)\nreturn total(xs[1:3]) * 100 + total(xs[2:]) * 10 + total(xs[:-3])",
            571,
        ),
        (
            "xs = items(4)\nreturn total(xs[-2:-1]) + i32(len(xs[4:]))",
            3,
        ),
        (
            "xs = items(3)\nall = 0\nfor x in xs:\n    all = all * 10 + x.n\nreturn all",
            123,
        ),
        (
            "xs = items(3)\nall = 0\nfor i, x in enumerate(xs):\n    all += i32(i) * x.n\nreturn all",
            8,
        ),
        // The borrow checker knows the elements of an array apart by a literal, and
        // the fields of one.
        (
            "xs = [Item(1), Item(2)]\na = borrow_mut(xs[0])\nb = borrow_mut(xs[-1])\na.n = n\nb.n = 6\nreturn a.n * 10 + xs[1].n",
            56,
        ),
        (
            "xs = [Point(1, 2)]\na = borrow_mut(xs[0].x)\nb = borrow_mut(xs[0].y)\na += n\nb += a\nreturn xs[0].x * 10 + xs[0].y",
            68,
        ),
        (
            "xs: Array[Item | None, Literal[2]] = [None, Item(n)]\ni = u32(n) - 4\nx = borrow(xs[i])\nreturn 0 if x is None or xs[0] is not None else x.n",
            5,
        ),
        ("xs = [1, 2, 3]\nadd_last(xs, n)\nreturn xs[2]", 8),
        // An array and a slice have protocols as well.
        (
            "xs = [n, 2, 3]\nreturn sum(xs) * 1000 + sum(xs[1:])",
            103_052,
        ),
        ("xs = [n, 2, 3]\nreturn edit(xs) + xs[2]", 6798),
        (
            "xs = [Item(n), Item(2), Item(3)]\nreturn first(xs).n * 10 + first(xs[1:]).n",
            52,
        ),
        (
            "xs = [Item(1), Item(n), Item(3)]\nreturn total(middle(xs)) * 10 + total(middle(xs[:2])) + total(middle(items(4)))",
            55,
        ),
        (
            "return Row([n, 1]).sum() * 100 + Row([n, 1][:]).sum()",
            6262,
        ),
        ("xs = [[n, 1], [2, 3]]\nreturn sum(xs[1])", 52),
        // All of it by way of one protocol.
        (
            "xs: FixedList[i32, Literal[3]] = FixedList()\nxs.append(n)\nxs.append(1)\nxs.append(1)\nreturn edit(xs)",
            6790,
        ),
        ("xs = items(0)\nfor x in xs:\n    return x.n\nreturn -1", -1),
        (
            "xs: FixedList[i32, Literal[3]] = FixedList()\nxs.append(n)\nxs.append(6)\nxs[0] += 1\nxs[1] = xs[0] * 2\nxs[0], xs[1] = xs[1], xs[0]\nreturn xs[0] * 10 + xs[1]",
            126,
        ),
        (
            "xs: FixedList[Point, Literal[3]] = FixedList()\nxs.append(Point(n, 1))\nxs.append(Point(3, 4))\nxs[0] = xs[1]\nxs[1].x = 9\np = xs[0]\np.y = 0\nreturn xs[0].x * 100 + xs[0].y * 10 + xs[1].x",
            349,
        ),
        (
            "xs = items(3)\nxs[0] = copy(xs[2])\nxs[2].n = 7\nreturn xs[0].n * 10 + xs[2].n",
            37,
        ),
        // One in another.
        (
            "xs: FixedList[Items, Literal[2]] = FixedList()\nxs.append(items(2))\nxs.append(items(3))\nxs[1][0].n = n\nxs[0].append(Item(7))\nreturn total(xs[1][:]) * 100 + total(xs[0][1:])",
            1009,
        ),
        (
            "xs = [items(1), items(2)]\nxs[1][0].n = n\nreturn total(xs[1][:])",
            7,
        ),
        (
            "r = ring(n)\nreturn r[0].n * 100 + r[1].n * 10 + r[2].n",
            675,
        ),
        (
            "r = ring(n)\nr[2].n = 1\nall = 0\nfor x in r:\n    all = all * 10 + x.n\nreturn all",
            671,
        ),
        // Any type can be the key.
        (
            "t = Table(Item(n), Item(6))\nt[Name.TWO].n += 1\nreturn t[Name.ONE].n * 10 + t[Name.TWO].n",
            57,
        ),
        (
            "g = Grid([0] * 6)\ng[1, 2] = n\ng[0, 1] += 3\nreturn g[1, 2] * 10 + g.cells[1] + g.cells[5]",
            58,
        ),
        (
            "m: Map[u8, Item] = Map(FixedList(), FixedList())\nm.keys.append(7)\nm.values.append(Item(n))\nx = borrow(m[7])\ny = borrow(m.get(8))\nreturn x.n * 10 + (1 if y is None else 0)",
            51,
        ),
        (
            "all = 0\nfor p in Ends([Point(1, 2), Point(n, 4)]):\n    all = all * 10 + p.x\nreturn all",
            15,
        ),
        // A key that is not Copy is lent.
        (
            "m: Map[Item, i32] = Map(FixedList(), FixedList())\nk = Item(3)\nm.keys.append(copy(k))\nm.values.append(n)\nreturn m[k] * 10 + m[Item(3)] + k.n",
            58,
        ),
        (
            "match items(n)[1]:\n    case Item(n=m):\n        return m",
            2,
        ),
        // As in Python, the value comes before the place, and an index is worked out once.
        (
            "xs = items(3)\ni: u32 = 0\nxs[i].n += i32(next_of(i)) * 10\nreturn xs[0].n * 100 + xs[1].n",
            1102,
        ),
        (
            "xs = items(3)\ni: u32 = 0\nxs[i] = Item(i32(next_of(i)) * 10)\nreturn xs[0].n * 100 + xs[1].n",
            110,
        ),
        (
            "xs: FixedList[i32, Literal[3]] = FixedList()\nxs.append(1)\nxs.append(2)\ni: u32 = 0\nxs[i] = i32(next_of(i)) * 10\nreturn xs[0] * 100 + xs[1]",
            110,
        ),
        ("r = Ring([1, 2, 3], 2)\nr[0] += n\nreturn r.items[2]", 8),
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
fn wrong_uses_are_refused() {
    let cases = [
        "def f(xs: mut[Array[Item, Literal[2]]], i: u32) -> None:\n    a = borrow_mut(xs[i])\n    xs[0].n = 1  # ERR `a` still borrows `xs[..]`\n    a.n = 2",
        "def f(xs: ref[Array[Item, Literal[2]]]) -> i32:\n    return xs[2].n  # ERR this is outside an `Array[Item, Literal[2]]`",
        "def f(xs: Slice[Item]) -> None:\n    xs[0].n = 1  # ERR a `Slice` is read-only",
        "def f(xs: Slice[i32]) -> i32:\n    return edit(xs)  # ERR `edit` needs a class that names `SlicedMut[i32]`, and `Slice[i32]` is none",
        "def f(xs: ref[Array[f64, Literal[2]]]) -> i32:\n    return sum(xs)  # ERR `sum` needs a class that names `Seq[i32]`, and `Array[f64, Literal[2]]` is none",
        "def f() -> i32:\n    xs = [Item(1), Item(2)]\n    x = borrow(first(xs))\n    xs[0].n = 2  # ERR `x` still borrows `xs`\n    return x.n",
        "def f() -> i32:\n    xs = [Item(1), Item(2)]\n    ys = middle(xs[:])\n    xs[0].n = 2  # ERR `ys` still borrows `xs`\n    return ys[0].n",
        "def f(xs: ref[Array[i32, Literal[2]]]) -> i32:\n    return edit(xs)  # ERR `edit` needs `mut[Array[i32, Literal[2]]]`, but `xs` is a read-only borrow",
        "def f(xs: ref[Items]) -> None:\n    xs[0].n = 1  # ERR `xs` is a read-only borrow; declare it `mut[FixedList[Item, Literal[4]]]`",
        "def f(xs: ref[Items]) -> None:\n    xs[0].bump()  # ERR `bump` needs `mut[Item]`, but `xs` is a read-only borrow",
        "def f(xs: mut[Items]) -> None:\n    x = borrow(xs[0])\n    x.n = 1  # ERR `x` is a read-only borrow; make it with `borrow_mut` to change it",
        "def f(xs: mut[Items]) -> None:\n    x = xs[0]  # ERR cannot move out of a borrow",
        "def f(xs: mut[Items]) -> None:\n    for x in xs:\n        x.n = 1  # ERR `x` is a read-only borrow of an element; change it by its index",
        "def f(s: mut[Ends]) -> None:\n    s[0].x = 1  # ERR `Ends` is no `SeqMut` or `IndexMut`",
        "def f(t: Table) -> u32:\n    return len(t)  # ERR `Table` is no `Seq`",
        "def f(t: Table) -> None:\n    t[:]  # ERR `Table` is no `Sliced`",
        "def f(t: Table) -> None:\n    for x in t:  # ERR `Table` is no `Seq`\n        pass",
        "def f(t: Table) -> None:\n    t[0]  # ERR expected `Name`, found an integer",
        "def f(p: Point) -> None:\n    p[0]  # ERR `Point` is no `Seq` or `Index`",
        "def f(xs: Items) -> None:\n    xs[-1]  # ERR -1 does not fit `u32`",
        "def f(m: ref[Map[u32, Item]]) -> None:\n    for x in m:  # ERR `Map[u32, Item]` is no `Seq`\n        pass",
        "def f() -> Slice[Item]:\n    return items(2)[:]  # ERR give this a name first, so that it is made once",
        // What it borrows.
        "def f() -> None:\n    xs = items(2)\n    x = borrow(xs[0])\n    xs.append(Item(1))  # ERR `x` still borrows `xs`\n    y = x.n",
        "def f() -> None:\n    xs = items(2)\n    x = borrow(xs[0])\n    xs[1].n = 1  # ERR `x` still borrows `xs`\n    y = x.n",
        "def f() -> None:\n    xs = items(2)\n    for x in xs:\n        xs.append(Item(1))  # ERR `xs` is already borrowed",
        "def f() -> None:\n    xs = items(2)\n    ys = xs[1:]\n    xs.pop()  # ERR `ys` still borrows `xs`\n    total(ys)",
        "def f() -> ref[Item]:\n    xs = items(2)\n    return xs[0]  # ERR `xs` does not outlive this call",
        "def f(xs: ref[Items]) -> ref[Item]:\n    return xs[0]",
        "def f(xs: mut[Items]) -> mut[Item]:\n    return xs[0]",
        "def f(xs: ref[Items]) -> mut[Item]:\n    return xs[0]  # ERR `xs` is a read-only borrow; declare it `mut[FixedList[Item, Literal[4]]]`",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn a_class_names_what_operators_it_has() {
    let cases = [
        "class C:\n    n: i32\n    def __len__(self) -> u32:  # ERR only a class that names `Seq` has this, as in `class C(Seq[..])`\n        return 1",
        "class C(Seq[i32]):\n    n: i32\n    def __getitem__(self, i: u32) -> ref[i32]:\n        return self.n\n    def __len__(self) -> i32:  # ERR a `Seq[i32]` has a `def __len__(self) -> u32`\n        return 1",
        "class C(Seq[i32]):  # ERR a `Seq[i32]` has a `def __getitem__(self, i: u32, /) -> ref[i32]`\n    n: i32\n    def __len__(self) -> u32:\n        return 1",
        "class C(Index[Point, i32]):\n    n: i32\n    def __getitem__(self, key: Point) -> ref[i32]:  # ERR a `Index[Point, i32]` has a `def __getitem__(self, key: ref[Point], /) -> ref[i32]`\n        return self.n",
        "class C(IndexMut[bool, i32]):\n    n: i32\n    def __getitem__(self, key: bool) -> ref[i32]:\n        return self.n\n    def __getitem_mut__(self: mut[Self], other: ref[bool]) -> mut[i32]:\n        return self.n",
        "class C(Seq[i32]):\n    n: i32\n    def __getitem__(self, i: u32) -> ref[i32]:\n        return self.n\n    def __len__(self) -> u32:\n        return 1\n    def __slice__(self, a: u32, b: u32) -> Slice[i32]:  # ERR only a class that names `Sliced` has this\n        return self.__slice__(a, b)",
        "class C(SeqMut[i32], Seq[i32]):  # ERR this protocol is named twice\n    n: i32\n    def __getitem__(self, i: u32) -> ref[i32]:\n        return self.n\n    def __getitem_mut__(self: mut[Self], i: u32) -> mut[i32]:\n        return self.n\n    def __len__(self) -> u32:\n        return 1",
        "class C:\n    n: i32\n    def __iadd__(self, x: i32) -> i32:  # ERR no operator calls a `__iadd__` yet\n        return x",
        // What uses one that is wrong says no more.
        "class C:\n    n: i32\n    def __len__(self) -> i32:  # ERR only a class that names `Seq` has this\n        return 1\ndef f(c: C) -> u32:\n    return len(c)",
    ];
    let wrong = cases
        .iter()
        .filter(|source| !is_marked_right(&format!("{HEAD}@dataclass\n"), source));
    assert_eq!(wrong.count(), 0);
}
