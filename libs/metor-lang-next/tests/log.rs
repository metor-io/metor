//! `import log`, whose lines go to the host, and `caller()`, which says where they are.

mod common;

use std::cell::RefCell;

use common::{Program, errors, is_marked_right};
use metor_lang_next::Compiler;
use metor_lang_std::{Level, add_log_to_linker};
use wasmi::{Linker, Memory, Store};

thread_local!(static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });

/// Keeps each line that a program logs, and wants all but those for debugging.
fn keep(linker: &mut Linker<()>, store: &mut Store<()>, memory: Memory) {
    common::library(linker, store, memory);
    let write = |(): &mut (), line: metor_lang_std::Line<'_>| {
        let shown = format!("{:?} {}:{} {}", line.level, line.file, line.line, line.text);
        LINES.with_borrow_mut(|lines| lines.push(shown));
    };
    let enabled = |(): &(), level| level > Level::Debug;
    let added = add_log_to_linker(linker, store, memory, enabled, write);
    added.expect("each has another name");
}

/// What `f` logs in this program, whatever runs it.
fn lines(source: &str) -> Vec<String> {
    let mut program = Program::with(source, keep);
    LINES.take();
    program.int("f", &[]);
    let lines = LINES.take();
    // WASM, and with the feature `verify` the interpreter, before and after inlining.
    let runs = if cfg!(feature = "verify") { 3 } else { 1 };
    let mut all = lines.chunks((lines.len() / runs).max(1));
    let first = all.next().unwrap_or_default();
    assert!(all.all(|other| other == first), "{lines:#?}");
    first.to_vec()
}

#[test]
fn lines_go_to_the_host() {
    let found = lines(
        "import log
from typing import Literal

def check(rate: f64, *, at: Location = caller()) -> None:
    if rate > 1.0:
        log.error(f\"too fast, {rate=:.1f}\", at=at)

def f() -> i32:
    log.debug(\"starts\")
    name: FixedStr[Literal[8]] = \"nav\"
    log.info(name)
    log.warn(name[1:])
    line: FixedStr[Literal[256]] = f\"{name}!\"
    log.warn(line)
    log.info(
        f\"{len(name)} é\",
    )
    check(0.5)
    check(2.0)
    log.error(\"\")
    if log.enabled(log.Level.Debug):
        log.debug(\"never\")
    if log.enabled(log.Level.Warn):
        log.warn(\"wanted\")
    return 0
",
    );
    // `exported` puts an `@export` before `f`.
    let expected = [
        "Debug test:10 starts",
        "Info test:12 nav",
        "Warn test:13 av",
        "Warn test:15 nav!",
        "Info test:16 3 é",
        "Error test:20 too fast, rate=2.0",
        "Error test:21 ",
        "Warn test:25 wanted",
    ];
    assert_eq!(found, expected);
}

/// The text has room for 256 bytes.
#[test]
fn a_long_line_is_cut() {
    let found = lines(
        "from log import warn

def f() -> i32:
    warn(f\"{1:0300}\")
    return 0
",
    );
    assert_eq!(found, [format!("Warn test:5 {}", "0".repeat(256))]);
}

/// Nothing is imported for logs that are never written.
#[test]
fn only_what_logs_needs_a_host_for_it() {
    for (body, expected) in [("pass", 0), ("log.info(\"a\")", 1)] {
        let source = format!("import log\n\n@export\ndef f() -> None:\n    {body}\n");
        let mut compiler = Compiler::default();
        compiler.set_file("test", source);
        let module = compiler.compile().expect("nothing is wrong");
        let module = wasmi::Module::new(&wasmi::Engine::default(), &module.wasm[..]);
        let module = module.expect("it is valid");
        let logs = module
            .imports()
            .filter(|import| import.name() == "metor_log");
        assert_eq!(logs.count(), expected);
    }
}

const PLACES: &str = "
import geometry
import geometry as geo
from math import pi

type Line = FixedStr[Literal[32]]

@dataclass
class Event:
    n: i32
    at: Location = caller()

def here(at: Location = caller()) -> u32:
    return at.line

def through(at: Location = caller()) -> u32:
    return here(at)

def lines() -> bool:
    a = here()
    b = here()
    c = through()
    event = Event(1)
    return b == a + 1 and c == b + 1 and event.at.line == c + 1 and event.at.file == \"test\"

def width(shape: geo.Shape, box: ref[geometry.Box[i32]]) -> i32:
    match shape:
        case geo.Shape.Round:
            return 1
        case geometry.Shape.Square:
            return box.x

class Wide(geometry.Sized):
    n: i32

    def __init__(self, n: i32) -> None:
        self.n = n

    def size(self) -> i32:
        return self.n

def total[T: geometry.Sized](x: ref[T]) -> i32:
    return x.size() + geometry.twice(x.size())

def modules() -> bool:
    box = geometry.Box(5)
    other = geometry.Box[i32](6)
    made = geometry.Square.of(3)
    sizes = width(geo.Shape.Square, box) == 5 and width(geo.Shape.Round, other) == 1
    return sizes and made.x == 3 and total(Wide(2)) == 6 and geometry.HALF * 2.0 == pi

def shadows() -> i32:
    geo = Square(7)
    return geo.x

@dataclass
class Square:
    x: i32

@overload
def kind(text: str) -> i32:
    return 1

@overload
def kind(text: ref[Line]) -> i32:
    return 2

@overload
def kind(number: i32) -> i32:
    return 3

def versions() -> bool:
    line: Line = \"a\"
    short: FixedStr[Literal[4]] = \"a\"
    views = kind(\"a\") == 1 and kind(short) == 1 and kind(line[:]) == 1
    return views and kind(line) == 2 and kind(f\"{1}\") == 2 and kind(1) == 3
";

const GEOMETRY: &str = "
from math import pi

HALF = pi / 2.0

class Shape(Enum):
    Round = auto()
    Square = auto()

class Sized(Protocol):
    def size(self) -> i32: ...

@dataclass
class Box[T]:
    x: T

@dataclass
class Square:
    x: i32

    @staticmethod
    def of(x: i32) -> Square:
        return Square(x)

def twice(x: i32) -> i32:
    return x * 2
";

#[test]
fn a_module_can_be_named() {
    let mut compiler = Compiler::default();
    compiler.set_file("geometry", GEOMETRY);
    let source =
        common::exported(PLACES).replace("from math", "from typing import Literal\nfrom math");
    compiler.set_file("test", source);
    let module = compiler
        .compile()
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let mut host = common::Host::new(&module.wasm, None);
    for (name, expected) in [
        ("lines", 1),
        ("modules", 1),
        ("shadows", 7),
        ("versions", 1),
    ] {
        let found = host.call(name, &[]).expect("no trap");
        assert_eq!(
            found.and_then(|value| value.i32()),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn wrong_uses_are_refused() {
    let head = "import log\nfrom typing import Literal\n\n";
    for source in [
        "def f() -> None:\n    at = caller()  # ERR `caller` only works as the default of a parameter or a field",
        "def f(line: u32 = caller()) -> None:  # ERR expected `u32`, found `Location`\n    pass",
        "HERE: Location = caller()  # ERR `caller` only works as the default of a parameter or a field",
        "def f() -> None:\n    log.warn(1)  # ERR no version of `warn` takes this; there are",
        "def f() -> None:\n    log.warn(\"a\", \"b\")  # ERR no version of `warn` takes this; there are",
        "def f(n: i32) -> None:\n    log.warn(f\"{n:.2f}\")  # ERR `f` does not format an integer",
        "def f(level: log.Nope) -> None:  # ERR no type is named `Nope` there\n    pass",
        "@overload\ndef g(a: str) -> None:\n    pass\n@overload\ndef g(a: str, b: i32 = 1) -> None:\n    pass\ndef f() -> None:\n    g(\"a\")  # ERR this fits more than one version",
        "type A = FixedStr[Literal[1]]\n@overload\ndef g(a: str, b: ref[A]) -> None:\n    pass\n@overload\ndef g(a: ref[A], b: str) -> None:\n    pass\ndef f(a: ref[A]) -> None:\n    g(a, a)  # ERR this fits more than one version",
    ] {
        let whole = format!("{head}{source}");
        assert!(
            is_marked_right(head, source),
            "{source}\n{:?}",
            errors(&whole)
        );
    }
}
