//! `==`, which a class can say itself with an `__eq__`.

mod common;

use common::{Program, errors, is_marked_right};

const HEAD: &str = "
from typing import Literal

type Name = FixedStr[Literal[8]]
type Items = FixedList[i32, Literal[4]]

@derive(Copy)
@dataclass
class Angle:
    degrees: i32

    def __eq__(self, other: ref[Self]) -> bool:
        return self.degrees % 360 == other.degrees % 360

@dataclass
class Status:
    name: Name
    angle: Angle
    items: Items

class Raw:
    n: i32

    def __init__(self, n: i32) -> None:
        self.n = n

@dataclass
class Box[T]:
    value: T
    tag: i32

    def __eq__(self, other: ref[Self]) -> bool:
        return self.tag == other.tag
";

const EQUAL: &str = "
def angles(a: i32, b: i32) -> bool:
    return Angle(a) == Angle(b) and not Angle(a) != Angle(b)

def status(name: str, angle: i32, count: i32) -> Status:
    stored: Name = \"longer\"
    stored.clear()
    stored += name
    items: Items = FixedList()
    for i in range(count):
        items.append(i)
    return Status(stored, Angle(angle), items)

def parts() -> bool:
    a = status(\"on\", 10, 2)
    same = a == status(\"on\", 370, 2)
    other = a == status(\"off\", 10, 2) or a == status(\"on\", 11, 2) or a == status(\"on\", 10, 3)
    return same and not other and a != status(\"on\", 10, 1)

def arrays() -> bool:
    few = [Angle(1), Angle(2)]
    many = [Angle(1)] * 20
    return few == [Angle(361), Angle(2)] and many == [Angle(-359)] * 20 and few != [Angle(1), Angle(1)]

def tuples() -> bool:
    return (Angle(1), 2) == (Angle(361), 2) and (Angle(1), 2) != (Angle(1), 3)

def lists() -> bool:
    a: Items = FixedList()
    b: Items = FixedList()
    a.append(1)
    a.append(2)
    a.pop()
    different = a != b
    b.append(1)
    names: FixedList[Name, Literal[2]] = FixedList()
    names.append(\"a\")
    return different and a == b and names == names

def same[T: Eq](a: ref[T], b: ref[T]) -> bool:
    return a == b

def generic() -> bool:
    name: Name = \"a\"
    other: Name = \"b\"
    items: Items = FixedList()
    return same(Angle(0), Angle(360)) and same(name, name) and not same(name, other) and same(items, items)

@dataclass
class Count:
    n: i32

    def next(self) -> Self:
        made: Self = copy(self)
        made.n += 1
        return made

def makes_itself() -> bool:
    return Count(1).next() == Count(2)

def boxes() -> bool:
    # It does not compare what has no `==`.
    return Box(Raw(1), 2) == Box(Raw(3), 2) and Box(Raw(1), 2) != Box(Raw(1), 3)

def searches() -> bool:
    all = [Angle(1), Angle(2)]
    return find(all, Angle(362)) is not None and find(all, Angle(3)) is None
";

#[test]
fn a_class_can_have_equality() {
    let mut program = Program::new(&format!("{HEAD}{EQUAL}"));
    assert_eq!(program.int("angles", &[10, 370]), 1);
    assert_eq!(program.int("angles", &[10, 371]), 0);
    for name in [
        "parts",
        "arrays",
        "tuples",
        "lists",
        "generic",
        "makes_itself",
        "boxes",
        "searches",
    ] {
        assert_eq!(program.int(name, &[]), 1, "{name}");
    }
}

#[test]
fn bad_equality_is_refused() {
    let shape = "this has to be `def __eq__(self, other: ref[Self]) -> bool`";
    let method = |head: &str| {
        format!(
            "@dataclass\nclass A:\n    n: i32\n\n    {head}  # ERR {shape}\n        return True"
        )
    };
    let mut all = vec![
        "def f(a: ref[Raw]) -> bool:\n    return a == a  # ERR `Raw` values cannot be compared this way".into(),
        "def f(a: ref[FixedList[Raw, Literal[2]]]) -> bool:\n    return a == a  # ERR `FixedList[Raw, Literal[2]]` values cannot be compared this way".into(),
        "def f(a: ref[Angle]) -> bool:\n    return a < a  # ERR `Angle` values cannot be compared this way".into(),
        "class P(Protocol):\n    def __eq__(self, other: ref[Self]) -> bool: ...  # ERR a protocol cannot have this; write `T: Eq` for the `T`".into(),
        "def f[T](a: ref[FixedList[T, Literal[2]]]) -> bool:\n    return a == a  # ERR `FixedList[T, Literal[2]]` values cannot be compared this way".into(),
        "class A:\n    n: i32\n\n    def __ne__(self, other: ref[Self]) -> bool:  # ERR no operator calls a `__ne__` yet\n        return True".into(),
    ];
    all.extend(
        [
            "def __eq__(self, other: i32) -> bool:",
            "def __eq__(self: mut[Self], other: ref[Self]) -> bool:",
            "def __eq__(self, other: mut[Self]) -> bool:",
            "def __eq__(self) -> bool:",
        ]
        .map(method),
    );
    for source in all {
        let whole = format!("{HEAD}{source}");
        assert!(
            is_marked_right(HEAD, &source),
            "{source}\n{:?}",
            errors(&whole)
        );
    }
}
