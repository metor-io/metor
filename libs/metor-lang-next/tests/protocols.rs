//! `class Filter(Protocol)`, and what is generic over one.

mod common;

use common::{Program, is_marked_right};

const HEAD: &str = "
class Filter(Protocol):
    def step(self: mut[Self], x: i32) -> i32: ...

class Named(Protocol):
    '''A docstring says what the name is for.'''
    def name(self) -> i32: ...

class Joined(Protocol):
    def one(self) -> Self: ...
    def join(self: mut[Self], other: ref[Self]) -> None: ...

class Boxed(Protocol):
    def item(self) -> ref[Item]: ...
    def item_mut(self: mut[Self]) -> mut[Item]: ...
    def take(self: Self) -> Item: ...

class Viewed(Protocol):
    def view(self) -> Slice[i32]: ...

@dataclass
class Item:
    n: i32

@dataclass
class Sum(Filter, Named, Joined):
    total: i32

    def step(self: mut[Self], x: i32) -> i32:
        self.total += x
        return self.total

    def name(self) -> i32:
        return 1

    def one(self) -> Sum:
        return Sum(1)

    def join(self: mut[Self], other: ref[Sum]) -> None:
        self.total += other.total

@dataclass
class Gain(Filter):
    by: i32

    def step(self: mut[Self], x: i32) -> i32:
        return x * self.by

@dataclass
class Twice[F: Filter](Filter):
    inner: F

    def step(self: mut[Self], x: i32) -> i32:
        return self.inner.step(self.inner.step(x))

@dataclass
class Pair[T](Seq[T]):
    a: T
    b: T

    def __len__(self) -> u32:
        return 2

    def __getitem__(self, i: u32) -> ref[T]:
        if i == 0:
            return self.a
        return self.b

@dataclass
class Ints(Seq[i32], Viewed):
    xs: Array[i32, Literal[3]]

    def __len__(self) -> u32:
        return 3

    def __getitem__(self, i: u32) -> ref[i32]:
        return self.xs[i]

    def view(self) -> Slice[i32]:
        return self.xs[:]

@dataclass
class Window(Viewed):
    xs: Slice[i32]

    def view(self) -> Slice[i32]:
        return self.xs

@dataclass
class Holder(Boxed):
    one: Item

    def item(self) -> ref[Item]:
        return self.one

    def item_mut(self: mut[Self]) -> mut[Item]:
        return self.one

    def take(self: Self) -> Item:
        return Item(self.one.n)

@dataclass
class ByShape:
    n: i32

    def step(self: mut[Self], x: i32) -> i32:
        return x

def run[T: Filter](f: mut[T], n: i32) -> i32:
    out = 0
    for i in range(n):
        out = out * 10 + f.step(i + 1)
    return out

def total[S: Seq[i32]](xs: ref[S]) -> i32:
    all = 0
    for x in xs:
        all = all * 10 + x
    return all + i32(len(xs))

def last[S: Seq[Item]](xs: ref[S]) -> ref[Item]:
    return xs[len(xs) - 1]

def joined[T: Joined](a: T) -> T:
    b = a.one()
    b.join(a)
    b.join(copy(b))
    return b

def bump[B: Boxed](b: mut[B], by: i32) -> i32:
    m = borrow_mut(b.item_mut())
    m.n += by
    x = borrow(b.item())
    return x.n

def first[V: Viewed](v: ref[V]) -> i32:
    return v.view()[0]

";

#[test]
fn an_instance_calls_the_methods_of_its_class() {
    let cases = [
        ("s = Sum(0)\nreturn run(s, n) * 10 + s.total", 1366),
        ("return run(Gain(2), n)", 246),
        ("return run(Twice(Gain(2)), n)", 492),
        (
            "t = Twice(Twice(Sum(n)))\nreturn t.step(1) * 100 + t.inner.inner.total",
            3232,
        ),
        (
            "return total(Pair(n, 4)) * 1000 + total(Ints([1, 2, n]))",
            36126,
        ),
        (
            "p = Pair(Item(1), Item(n))\nx = borrow(last(p))\nreturn x.n",
            3,
        ),
        ("return joined(Sum(n)).total", 8),
        (
            "h = Holder(Item(n))\nreturn bump(h, 4) * 100 + h.one.n * 10 + h.take().n",
            777,
        ),
        (
            "xs = [n, 1]\nw = Window(xs[1:])\nreturn first(w) * 10 + first(Ints([n, 0, 0]))",
            13,
        ),
        ("return Sum(n).step(4)", 7),
        ("return run[Gain](Gain(n), 2)", 36),
    ];
    let mut source = HEAD.to_string();
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[3]), *want, "{body}");
    }
}

#[test]
fn wrong_uses_are_refused() {
    let cases = [
        // Only what names a protocol has it.
        "def f(x: mut[ByShape]) -> i32:\n    return run(x, 1)  # ERR `run` needs a `T` that names `Filter`, as in `class ByShape(Filter)`",
        "def f(x: mut[i32]) -> i32:\n    return run(x, 1)  # ERR `run` needs a class that names `Filter`, and `i32` is none",
        "def f(x: ref[Pair[Item]]) -> i32:\n    return total(x)  # ERR `total` needs a `S` that names `Seq[i32]`",
        "def f(x: Twice[Item]) -> None:  # ERR `Twice` needs a `F` that names `Filter`\n    pass",
        "def f[T: Named](x: mut[T]) -> i32:\n    return run(x, 1)  # ERR `run` needs a class that names `Filter`, and `T` is none",
        "def f[T: Filter](x: mut[T]) -> i32:\n    return run(x, 1)",
        // Only what a protocol declares can be used.
        "def f[T: Filter](x: mut[T]) -> i32:\n    return x.total  # ERR `T` has no `total`",
        "def f[T: Filter](x: mut[T]) -> i32:\n    return x.name()  # ERR `T` has no `name`",
        "def f[T: Filter](x: ref[T]) -> i32:\n    return x.step(1)  # ERR `step` needs `mut[T]`, but `x` is a read-only borrow",
        "def f[T: Filter](x: mut[T]) -> i32:\n    return x.step(1.5)  # ERR expected `i32`, found `f64`",
        "def f[T: Filter](x: T) -> T:\n    y = x\n    return x  # ERR `x` was already moved",
        "def f[T: Filter](x: ref[T]) -> u32:\n    return len(x)  # ERR `T` is no `Seq`",
        // What calls such an operator says no more.
        "class A(Protocol):\n    def __getitem__(self) -> i32: ...  # ERR `Seq` has this already; extend that\ndef f[T: A](x: ref[T]) -> i32:\n    return x[0]",
        "class A(Protocol):\n    def __getitem__(self) -> i32: ...  # ERR `Seq` has this already; extend that\n@dataclass\nclass B(A):\n    n: i32\n    def __getitem__(self) -> i32:  # ERR only a class that names `Seq` has this\n        return 1\ndef f(x: B) -> i32:\n    return x[0]",
        "class A(Protocol):\n    def __getitem_mut__(self: mut[Self]) -> i32: ...  # ERR `SeqMut` has this already; extend that\ndef f[T: A & Seq[i32]](x: mut[T]) -> None:\n    x[0] = 1  # ERR `T` is no `SeqMut` or `IndexMut`",
        "class A(Protocol):\n    def __iadd__(self) -> i32: ...  # ERR no operator calls a `__iadd__` yet",
        // A scalar that is changed is no value.
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self: mut[Self], x: mut[i32]) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return x",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self: mut[Self], x: i32, /) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return x",
        "def f[A, T: Seq[A]](x: ref[T]) -> u32:  # ERR a bound cannot have a type parameter in it\n    return len(x)",
        // It is no type.
        "def f(x: mut[Filter]) -> i32:  # ERR a protocol is not a type\n    return 1",
        "def f(x: ref[Seq[i32]]) -> i32:  # ERR a protocol is not a type\n    return 1",
        "def f() -> None:\n    Filter()  # ERR `Filter` is a protocol; make a class that names it",
        // What a class has to have.
        "@dataclass\nclass A(Filter):  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n    n: i32",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self, x: i32) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return x",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self: mut[Self], y: i32) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return y",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self: mut[Self], x: i32) -> i64:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return 1",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self: mut[Self], x: i32, y: i32) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return 1",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step[T](self: mut[Self], x: i32) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return 1",
        "@dataclass\nclass A(Seq[Item]):\n    n: Item\n    def __len__(self) -> u32:\n        return 1\n    def __getitem__(self, i: u32) -> Item:  # ERR a `Seq[Item]` has a `def __getitem__(self, i: u32, /) -> ref[Item]`\n        return copy(self.n)",
        "@dataclass\nclass A[T](Joined):\n    n: T\n    def one(self) -> A[i32]:  # ERR a `Joined` has a `def one(self) -> A[T]`\n        return A(1)\n    def join(self: mut[Self], other: ref[A[T]]) -> None:\n        pass",
        "@dataclass\nclass A(Item):  # ERR `Item` is not a protocol\n    n: i32",
        "@dataclass\nclass A(Seq):  # ERR `Seq` needs types, as in `Seq[T]`\n    n: i32",
        "@dataclass\nclass A(Named, Named):  # ERR this protocol is named twice\n    n: i32\n    def name(self) -> i32:\n        return 1",
        "class A(Enum, Named):  # ERR an enum cannot have a protocol yet\n    X = 1",
        // Also if something calls it.
        "@dataclass\nclass A(Filter):  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n    n: i32\ndef f() -> i32:\n    return run(A(1), 1)",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self) -> Item:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return Item(1)\ndef f() -> i32:\n    return run(A(1), 1)",
        "@dataclass\nclass A(Filter):\n    n: i32\n    def step(self: mut[Self], x: i32, y: Item, z: i32) -> i32:  # ERR a `Filter` has a `def step(self: mut[Self], x: i32) -> i32`\n        return z\ndef f() -> i32:\n    return run(A(1), 1)",
        // What a protocol can say.
        "class P(Protocol):\n    n: i32  # ERR a protocol cannot have a field yet",
        "class P(Protocol):\n    def f(self) -> i32:\n        return 1  # ERR a protocol only declares this; write `...`",
        "class P(Protocol):\n    def f(self, n: i32 = 1) -> i32: ...  # ERR a protocol's method cannot have a default yet",
        "class P(Protocol):\n    def f[T](self, n: T) -> i32: ...  # ERR a protocol's method cannot be generic yet",
        "class P(Protocol):\n    def f[T](self, n: T) -> i32: ...  # ERR a protocol's method cannot be generic yet\n\n@dataclass\nclass C(P):\n    n: i32\n\n    def f[T](self, n: T) -> i32:\n        return 1",
        "class P(Protocol):\n    @staticmethod\n    def f() -> i32: ...  # ERR a protocol's method cannot be static yet",
        "@dataclass  # ERR a protocol has no decorators\nclass P(Protocol):\n    def f(self) -> i32: ...",
        "def f[T, S: Seq[T]](x: ref[S]) -> i32:  # ERR a bound cannot have a type parameter in it\n    return 1",
        "class P[T: P](Protocol):  # ERR `P` needs itself as a protocol\n    def f(self) -> i32: ...",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

/// A body knows nothing of what is in a `T`, so a borrow could be of any of it.
#[test]
fn a_method_can_lend_all_of_its_class() {
    let cases = [
        "def f[B: Boxed](b: mut[B]) -> i32:\n    x = borrow(b.item())\n    b.item_mut()  # ERR `x` still borrows `b`\n    return x.n",
        "def f[V: Viewed](v: V) -> Slice[i32]:\n    return v.view()  # ERR `v` does not outlive this call",
        "def f[V: Viewed](v: ref[V]) -> Slice[i32]:\n    return v.view()",
        "def f[V: Viewed](v: V, w: V) -> i32:\n    x = v.view()\n    v = w  # ERR `x` still borrows `v`\n    return x[0]",
        // A `T: Seq[Item]` has an `Item` in it that its own type does not say.
        "def front[S: Seq[Item]](s: ref[S]) -> ref[Item]:\n    return s[0]\ndef f() -> i32:\n    p = Pair(Item(1), Item(2))\n    x = borrow(front(p))\n    p.a.n = 2  # ERR `x` still borrows `p`\n    return x.n",
        "def view[V: Viewed](v: ref[V]) -> Slice[i32]:\n    return v.view()\ndef f() -> i32:\n    p = Ints([1, 2, 3])\n    x = view(p)\n    p.xs[0] = 2  # ERR `x` still borrows `p`\n    return x[0]",
        "@dataclass\nclass Held[S: Seq[Item]]:\n    s: S\ndef front[S: Seq[Item]](h: ref[Held[S]]) -> ref[Item]:\n    return h.s[0]\ndef f() -> i32:\n    h = Held(Pair(Item(1), Item(2)))\n    x = borrow(front(h))\n    h.s.a.n = 2  # ERR `x` still borrows `h`\n    return x.n",
        "def front[B: Boxed](b: mut[B]) -> mut[Item]:\n    return b.item_mut()\ndef f[B: Boxed](b: mut[B]) -> i32:\n    x = borrow_mut(front(b))\n    b.item_mut()  # ERR `x` still borrows `b`\n    x.n = 1\n    return x.n",
        "def f[S: Seq[Item]](s: mut[S], t: S) -> i32:\n    x = borrow(s[0])\n    s = t  # ERR `x` still borrows `s`\n    return x.n",
        // A `Self` can only borrow what one did already, as a class with a slice in
        // it cannot have such a method.
        "def f[T: Joined](a: T, b: T) -> T:\n    x = a.one()\n    a = b\n    return x",
        "@dataclass\nclass A(Joined):\n    xs: Slice[i32]\n    def one(self) -> A:  # ERR `A` has a slice in it, so its `one` cannot return a `Self` yet\n        return A(self.xs)\n    def join(self: mut[Self], other: ref[A]) -> None:\n        pass",
        "class Get[T](Protocol):\n    def get(self) -> T: ...\ndef f[G: Get[Slice[i32]]](g: G) -> Slice[i32]:\n    return g.get()  # ERR `g` does not outlive this call",
        "class Of[T](Protocol):\n    def of(self, xs: ref[Array[i32, Literal[2]]]) -> T: ...\ndef f[G: Of[Slice[i32]]](g: ref[G]) -> Slice[i32]:\n    xs = [1, 2]\n    return g.of(xs)  # ERR `xs` does not outlive this call",
        "class Kept[T](Protocol):\n    def keep(self: mut[Self], x: T) -> None: ...\ndef f[K: Kept[Slice[i32]]](k: mut[K]) -> None:\n    xs = [1, 2]\n    k.keep(xs)  # ERR a caller could not know that `k` now borrows `xs`",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

#[test]
fn types_that_grow_by_way_of_a_protocol_are_found() {
    let source = "@dataclass
class Deeper[F: Filter](Filter):
    inner: F

    def step(self: mut[Self], x: i32) -> i32:
        return run(Deeper(Deeper(copy(self.inner))), x)

def f() -> i32:
    return run(Deeper(Gain(1)), 1)  # ERR this needs ever larger types";
    assert!(is_marked_right(HEAD, source));
}

#[test]
fn a_protocol_can_be_of_another_module() {
    let mut compiler = metor_lang_next::Compiler::default();
    let shared = "class Filter(Protocol):
    def step(self: mut[Self], x: i32) -> i32: ...

def run[T: Filter](f: mut[T]) -> i32:
    return f.step(4)
";
    let test = "from shared import Filter as Step, run

@dataclass
class Gain(Step):
    by: i32

    def step(self: mut[Self], x: i32) -> i32:
        return x * self.by

@export
def f() -> i32:
    g = Gain(3)
    return run(g)
";
    compiler.set_file("shared", shared);
    compiler.set_file("test", test);
    assert!(compiler.compile().is_ok(), "{:?}", compiler.check());
    // What the protocol says is a part of what the class is checked by.
    compiler.set_file("shared", shared.replace("x: i32", "x: i64"));
    let errors = compiler.check();
    let errors: Vec<_> = errors
        .iter()
        .map(|e| (&*e.file, e.line, &*e.message))
        .collect();
    let wanted = "a `Filter` has a `def step(self: mut[Self], x: i64) -> i32`";
    assert_eq!(errors, [("test", 7, wanted)]);
}

/// Classes and functions for a `T` that needs more than one thing.
const BOTH: &str = "
class Sized(Protocol):
    def size(self) -> u32: ...

class Resized(Sized, Protocol):
    def resize(self: mut[Self], n: i32) -> None: ...

class Wide[T](Protocol):
    def widest(self) -> ref[T]: ...

class Wider[A, B](Wide[B], Resized, Protocol):
    def other(self) -> ref[A]: ...

@dataclass
class Door(Wider[Item, i32]):
    n: i32
    item: Item

    def size(self) -> u32:
        return u32(self.n)

    def resize(self: mut[Self], n: i32) -> None:
        self.n = n

    def widest(self) -> ref[i32]:
        return self.n

    def other(self) -> ref[Item]:
        return self.item

class Renamed(Protocol):
    def name(self) -> i32: ...

@derive(Copy)
@dataclass
class Tag(Named, Sized):
    n: i32

    def name(self) -> i32:
        return self.n

    def size(self) -> u32:
        return 5

@dataclass
class Two(Named, Renamed):
    n: i32

    def name(self) -> i32:
        return self.n

@dataclass
class Holds[T: Named & Copy]:
    x: T

    def twice(self) -> i32:
        y = self.x
        return y.name() + self.x.name()

def both[T: Filter & Named](f: mut[T], x: i32) -> i32:
    return f.step(x) * 10 + f.name()

def larger[T: Copy & Named & Sized](a: T, b: T) -> T:
    c = a
    return a if c.name() + i32(a.size()) > b.name() + i32(b.size()) else b

def resized[R: Resized](r: mut[R]) -> i32:
    r.resize(8)
    return i32(r.size()) + sized(r)

def sized[S: Sized](s: ref[S]) -> i32:
    return i32(s.size())

def widest[W: Wide[i32]](w: ref[W]) -> i32:
    return w.widest()

def is_named[T: Eq & Named](a: ref[T], b: ref[T]) -> i32:
    return a.name() if a == b else 0

";

#[test]
fn a_type_parameter_can_need_many_things() {
    let mut source = HEAD.to_string() + BOTH;
    let cases = [
        ("return both(Sum(n), 4)", 71),
        (
            "return larger(Tag(n), Tag(2)).n * 10 + larger(Tag(n), Tag(8)).n",
            38,
        ),
        (
            "return is_named(Tag(n), Tag(n)) * 10 + is_named(Tag(n), Tag(1))",
            30,
        ),
        ("return Holds(Tag(n)).twice()", 6),
        // One that extends others.
        (
            "d = Door(n, Item(1))\nreturn resized(d) * 10 + widest(d)",
            168,
        ),
    ];
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[3]), *want, "{body}");
    }
}

#[test]
fn a_type_has_all_that_a_type_parameter_needs() {
    let head = HEAD.to_string() + BOTH;
    let cases = [
        "def f(x: mut[Gain]) -> i32:\n    return both(x, 1)  # ERR `both` needs a `T` that names `Named`, as in `class Gain(Named)`",
        "def f(x: mut[Tag]) -> i32:\n    return both(x, 1)  # ERR `both` needs a `T` that names `Filter`",
        "def f(x: Holds[Two]) -> None:  # ERR `Holds` needs a `T` that is Copy, and `Two` is not\n    pass",
        // What a `T` needs is what it can be passed as, in any order.
        "def f[T: Named & Filter](x: mut[T]) -> i32:\n    return both(x, 1) + run(x, 1)",
        "def f[T: Named](x: mut[T]) -> i32:\n    return both(x, 1)  # ERR `both` needs a class that names `Filter`, and `T` is none",
        "def f[T: Named & Sized](a: T, b: T) -> T:\n    return larger(a, b)  # ERR `larger` needs a `T` that is Copy, and `T` is not",
        "def f[T: Named & Copy](x: T) -> T:\n    y = x\n    return x",
        "def f[T: Named & Copy](a: T, b: T) -> bool:\n    return a == b  # ERR `T` values cannot be compared this way",
        // Two protocols can have a method of the same name, but no call can say which.
        "def f(x: ref[Two]) -> i32:\n    return x.name()",
        "def f[T: Named & Renamed](x: ref[T]) -> i32:\n    return x.name()  # ERR `T` has a `name` of `Named` and `Renamed`, so this could be either",
        "def f[T: Seq[i32] & Index[u8, i32]](x: ref[T]) -> i32:\n    return x[0]  # ERR `T` has a `__getitem__` of `Seq` and `Index`, so this could be either",
        // One that extends others.
        "def f[T: Sized](x: mut[T]) -> i32:\n    return resized(x)  # ERR `resized` needs a class that names `Resized`, and `T` is none",
        "@dataclass\nclass A(Resized):  # ERR a `Sized` has a `def size(self) -> u32`\n    n: i32\n    def resize(self: mut[Self], n: i32) -> None:\n        pass",
        "class A(A, Protocol):  # ERR `A` needs itself as a protocol\n    def a(self) -> i32: ...",
        "class A(Item, Protocol):  # ERR `Item` is not a protocol\n    def a(self) -> i32: ...",
        "class A(Protocol):\n    def __len__(self) -> u32: ...  # ERR `Seq` has this already; extend that",
        // What is lent borrows as for one protocol.
        "def f[B: Boxed & Named](b: mut[B]) -> i32:\n    x = borrow(b.item())\n    b.item_mut()  # ERR `x` still borrows `b`\n    return x.n",
        // What can be written.
        "def f[T: Named & Named](x: T) -> None:  # ERR this protocol is named twice\n    pass",
        "def f[T: Copy & Named & Copy](x: T) -> None:  # ERR this is named twice\n    pass",
        "def f[T: Named & Item](x: T) -> None:  # ERR `Item` is not a protocol\n    pass",
        "def f[T: Copy & f64](x: T) -> None:  # ERR `f64` is not a protocol\n    pass",
        "def f[T: Named & (f32, f64)](x: T) -> None:  # ERR not a protocol\n    pass",
        "def f[T: Named | Copy](x: T) -> None:  # ERR a type parameter is a `T`\n    pass",
        "def f(x: Named & Sized) -> None:  # ERR expected a type\n    pass",
    ];
    let wrong = cases
        .iter()
        .filter(|source| !is_marked_right(&head, source));
    assert_eq!(wrong.count(), 0);
}
