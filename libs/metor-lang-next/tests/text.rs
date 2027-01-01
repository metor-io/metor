//! Text: `str` views it, and `FixedStr` stores it.

mod common;

use common::{Program, compile, errors, is_marked_right};
use wasmi::Val;

const TEXT: &str = "
from typing import Literal

type Name = FixedStr[Literal[8]]

@dataclass
class Status:
    name: Name
    count: i32

def lengths() -> bool:
    return len(\"abc\") == 3 and len(\"\") == 0 and len(\"é\") == 2 and len(\"a\" \"bc\") == 3

def equal() -> bool:
    a = \"idle\"
    b: Name = \"idle\"
    c: FixedStr[Literal[16]] = \"idle\"
    same = a == b and b == a and b == c and b == \"idle\" and a == \"idle\"
    return same and a != \"idl\" and b != \"idlE\" and \"\" != a and \"\" == \"\"

def bytes() -> bool:
    text = \"aé\"
    return text.as_bytes()[0] == 97 and text.as_bytes() == b\"a\\xc3\\xa9\" and len(b\"\\0b\") == 2

def parts() -> bool:
    text = \"singular\"
    name: Name = \"abcdefgh\"
    views = text[:4] == \"sing\" and text[4:] == \"ular\" and text[2:-2] == \"ngul\" and text[8:] == \"\"
    return views and name[2:4] == \"cd\" and name[:] == \"abcdefgh\" and name[2:][1:6] == \"defgh\"

def searches() -> bool:
    text = \"  mode é changed\\t\\n\"
    inner = text.strip()
    ends = inner.startswith(\"mode\") and inner.endswith(\"changed\") and inner.startswith(\"\")
    wrong = inner.startswith(\"ode\") or inner.endswith(\"change\") or \"a\".startswith(\"ab\")
    at = inner.find(\"é\")
    found = at is not None and at == 5 and inner[at:] == \"é changed\"
    none = inner.find(\"modes\") is None and \"\".find(\"a\") is None 
    second = \"aab\".find(\"ab\")
    none = none and second is not None and second == 1
    return ends and not wrong and found and none and \" \\n \".strip() == \"\"

def adds() -> bool:
    name: Name = \"\"
    name += \"abc\"
    all = name.append(\"de\")
    is_right = all and name == \"abcde\"
    # A character has to fit.
    all = name.append(\"f€\")
    is_right = is_right and not all and name == \"abcdef\"
    all = name.append(\"é\")
    is_right = is_right and all and name == \"abcdefé\" and not name.append(\"g\")
    name.clear()
    return is_right and name == \"\" and len(name) == 0

def fields() -> bool:
    status = Status(\"idle\", 2)
    status.name += \"!\"
    other = status.name
    status.name = \"on\"
    return other == \"idle!\" and status.name == \"on\" and len(other) == 5

def shows(text: str) -> u32:
    return len(text)

def passed() -> bool:
    name: Name = \"four\"
    return shows(name) == 4 and shows(\"three\") == 5 and shows(name[1:]) == 3

def either(on: bool) -> u32:
    name: Name = \"off\" if on else \"o\"
    text = \"on\" if on else \"other\"
    return len(name) * 10 + len(text)

def maybe(on: bool) -> FixedStr[Literal[4]] | None:
    if on:
        return \"on\"
    return None

def is_there(on: bool) -> bool:
    name = maybe(on)
    return name is not None and name == \"on\"

def size[T: Text](text: ref[T]) -> u32:
    return len(text) + len(text.as_str()[1:2])

GREETING = \"hello\"
GREETINGS: Array[str, Literal[2]] = [\"hi\", GREETING]

def greet(text: str = GREETING, name: Name = \"you\") -> u32:
    return len(text) * 10 + len(name)

def constants() -> bool:
    total: u32 = 0
    for text in GREETINGS:
        total += len(text)
    pair = (\"a\", GREETINGS[1])
    return total == 7 and greet() == 53 and greet(\"\", name=\"me\") == 2 and pair[1] == GREETING

@overload
def kind(x: str) -> i32:
    return 1

@overload
def kind(x: i32) -> i32:
    return 2

def versions() -> bool:
    name: Name = \"a\"
    return kind(name) == 1 and kind(\"b\") == 1 and kind(3) == 2

def generic() -> bool:
    name: Name = \"four\"
    return size(name) == 5 and size(\"abc\") == 4

def fill[N: u32](text: mut[FixedStr[N]]) -> None:
    while text.append(\"ab\"):
        pass

def filled() -> u32:
    a: FixedStr[Literal[7]] = \"\"
    b: FixedStr[Literal[0]] = \"\"
    fill(a)
    fill(b)
    return len(a) * 10 + len(b)
";

#[test]
fn text_works() {
    let mut program = Program::new(TEXT);
    for name in [
        "lengths",
        "equal",
        "bytes",
        "parts",
        "searches",
        "adds",
        "fields",
        "passed",
        "generic",
        "constants",
        "versions",
    ] {
        assert_eq!(program.int(name, &[]), 1, "{name}");
    }
    assert_eq!(program.int("either", &[1]), 32);
    assert_eq!(program.int("either", &[0]), 15);
    assert_eq!(program.int("is_there", &[1]), 1);
    assert_eq!(program.int("is_there", &[0]), 0);
    // An `ab` cut after the `a` still is text.
    assert_eq!(program.int("filled", &[]), 70);
}

/// `aéb€` has edges at 0, 1, 3, 4, and 7.
#[test]
fn a_cut_inside_a_character_traps() {
    let mut program = Program::new(TEXT_CUT);
    let edges = [0, 1, 3, 4, 7];
    for start in 0..9 {
        for end in 0..9 {
            let fits = start <= end && edges.contains(&start) && edges.contains(&end);
            match fits {
                true => assert_eq!(program.int("cut", &[start, end]), i64::from(end - start)),
                false => assert!(program.traps("cut", &[start, end]), "{start}:{end}"),
            }
        }
    }
}

const TEXT_CUT: &str = "
def cut(start: u32, end: u32) -> u32:
    return len(\"aéb€\"[start:end])
";

const USES: &str = "
from typing import Literal

type Name = FixedStr[Literal[8]]

@derive(Copy)
@dataclass
class Command:
    name: Name
    value: str | None

@derive(Copy)
@dataclass
class Mask(Contains[i32]):
    bits: i32

    def __contains__(self, x: i32) -> bool:
        return self.bits >> x & 1 == 1

def contains() -> bool:
    text = \"mode é\"
    name: Name = \"od\"
    long: Name = \"nominal\"
    is_in = \"mode\" in text and \"\" in text and \"é\" in text and name in text and \"min\" in long
    is_out = \"modes\" not in text and \"a\" not in \"\" and text not in name and not \"E\" in text
    return is_in and is_out and 3 in Mask(8) and 2 not in Mask(8)

def word(text: str) -> i32:
    match text:
        case \"idle\":
            return 1
        case \"safe\" | \"hold\":
            return 2
        case \"\":
            return 3
        case other if other.startswith(\"x\"):
            return 4
        case \"é\" as found:
            return i32(len(found)) + 3
        case _:
            return 6

def words() -> bool:
    first = word(\"idle\") == 1 and word(\"safe\") == 2 and word(\"hold\") == 2 and word(\"\") == 3
    return first and word(\"xy\") == 4 and word(\"é\") == 5 and word(\"idles\") == 6 and word(\"idl\") == 6

def stored(name: Name | None) -> i32:
    match name:
        case None:
            return 0
        case \"on\":
            return 1
        case _:
            return 2

def command(c: Command) -> i32:
    match c:
        case Command(\"set\", \"on\"):
            return 1
        case Command(\"set\", None):
            return 2
        case Command(\"set\", _):
            return 3
        case _:
            return 4

def others() -> bool:
    names = stored(None) == 0 and stored(\"on\") == 1 and stored(\"off\") == 2
    sets = command(Command(\"set\", \"on\")) == 1 and command(Command(\"set\", None)) == 2
    return names and sets and command(Command(\"set\", \"o\")) == 3 and command(Command(\"get\", None)) == 4

def reads() -> bool:
    name: Name = \"-12\"
    n = parse[i32](name)
    x: f64 | None = parse(\" 2.5\".strip())
    rest = parse[i8](\"128\") is None and parse[u8](\"-1\") is None and parse[f32](\"\") is None
    return n is not None and n == -12 and x is not None and x == 2.5 and rest
";

#[test]
fn text_is_searched_matched_and_read() {
    let mut program = Program::new(USES);
    for name in ["contains", "words", "others", "reads"] {
        assert_eq!(program.int(name, &[]), 1, "{name}");
    }
}

/// Every type reads what Rust's `parse` does, to the bit.
#[test]
fn numbers_are_read_as_rust_does() {
    macro_rules! check {
        ($($ty:ident)*) => {$({
            let ty = stringify!($ty);
            let mut host = compile(&format!(
                "@export\ndef f(text: str) -> {ty} | None:\n    return parse[{ty}](text)\n"
            ));
            let size = size_of::<$ty>();
            for text in [
                "0", "-0", "+7", "007", "1.5", ".5", "5.", "-2e-3", "1E400", "nan", "-inf",
                "infinity", " 1", "1 ", "1_000", "", "-", "127", "128", "-128", "-129", "255",
                "256", "65535", "65536", "-32769", "2147483648", "4294967295", "4294967296",
                "18446744073709551615", "18446744073709551616", "-9223372036854775808", "0x10",
                "é", ".", "2.2250738585072011e-308", "0.1", "16777217", "1e", "--1",
            ] {
                let mut view = (host.put(text.as_bytes()) as u64).to_le_bytes().to_vec();
                view.extend((text.len() as u64).to_le_bytes());
                let view = Val::I32(host.put(&view) as i32);
                let out = host.put(&[7; 16]);
                host.call("f", &[Val::I32(out as i32), view]).expect("no trap");
                let found = host.read(out, size + 1);
                let expected = text.parse::<$ty>().ok();
                assert_eq!(found[size], u8::from(expected.is_some()), "{ty} {text:?}");
                if let Some(expected) = expected {
                    assert_eq!(found[..size], expected.to_le_bytes(), "{ty} {text:?}");
                }
            }
        })*};
    }
    check!(i8 i16 i32 i64 u8 u16 u32 u64 f32 f64);
}

#[test]
fn bad_text_is_refused() {
    let head = "from typing import Literal\n\ntype Name = FixedStr[Literal[4]]\n\n";
    for source in [
        "def f(xs: Slice[i32]) -> bool:\n    return 1 in xs  # ERR `in` does not search a list; use `find(xs, x)`",
        "def f(x: i32) -> bool:\n    return 1 in x  # ERR `i32` is no `Contains`",
        "def f(text: str) -> bool:\n    return 1 in text  # ERR expected `str`, found an integer",
        "def f(text: str) -> bool:\n    return \"a\" in text in text  # ERR `in` cannot be in a chain; use `and`",
        "def f(text: str) -> i32:\n    match text:  # ERR this `match` needs a `case _`\n        case \"a\":\n            return 1",
        "def f(text: str) -> None:\n    match text:\n        case 1:  # ERR a `str` does not match a value\n            pass\n        case _:\n            pass",
        "def f(x: i32) -> None:\n    match x:\n        case \"a\":  # ERR a `i32` does not match text\n            pass\n        case _:\n            pass",
        "def f(text: str) -> None:\n    x = parse[f64]()  # ERR `text` is missing",
        "def f(text: str) -> None:\n    x: i32 | None = parse[f64](text)  # ERR expected `i32`, found `f64 | None`",
        "def f(text: str) -> None:\n    x = parse[f64](1)  # ERR expected `str`, found an integer",
        "def f(text: str) -> None:\n    x = f64.read(text)  # ERR `f64` is a type, not a value",
        "def f() -> None:\n    name: Name = \"abcde\"  # ERR this has 5 bytes, and there is room for 4",
        "def f() -> u8:\n    return \"abc\"[0]  # ERR text has no elements; `text.as_bytes()` has its bytes",
        "def f(name: mut[Name]) -> None:\n    name[0:1] = \"b\"  # ERR a part of text cannot be changed",
        "def f(text: str) -> None:\n    name: Name = text  # ERR expected `FixedStr[Literal[4]]`, found `str`",
        "def f(name: ref[Name]) -> None:\n    name += \"a\"  # ERR `append` needs `mut[FixedStr[Literal[4]]]`",
        "def f(text: str) -> None:\n    text += \"a\"  # ERR `+` does not work on `str`",
        "def f(text: str) -> bool:\n    return text < \"a\"  # ERR `str` values cannot be compared this way",
        "def f() -> str:\n    name: Name = \"a\"\n    return name  # ERR `name` does not outlive this call",
        "def f() -> u32:\n    name: Name = \"a\"\n    view = name[:]\n    name += \"b\"  # ERR `view` still borrows `name`\n    return len(view)",
        "def f() -> None:\n    name: Name = \"a\"\n    name += name  # ERR `name` is already borrowed",
        "def f(text: str) -> Slice[u8]:\n    return text._bytes  # ERR `str._bytes` is private to",
        "@export\ndef f() -> str:  # ERR a host cannot get a `Slice`\n    return \"a\"",
    ] {
        assert!(
            is_marked_right(head, source),
            "{source}\n{:?}",
            errors(&format!("{head}{source}"))
        );
    }
}

/// The text of a program is after the stack, each only once.
#[test]
fn text_is_in_the_module_once() {
    let source = "
@export
def f(on: bool) -> bool:
    a = \"only once\" if on else \"another\"
    return a == \"only once\"
";
    let mut compiler = metor_lang_next::Compiler::default();
    compiler.set_file("test", source);
    let module = compiler.compile().expect("nothing is wrong");
    let count = |text: &str| {
        let bytes = module.wasm.windows(text.len());
        bytes.filter(|bytes| *bytes == text.as_bytes()).count()
    };
    assert_eq!((count("only once"), count("another")), (1, 1));
}

/// A `str` that a host passes is where its bytes are, and how many there are.
#[test]
fn a_host_can_pass_text() {
    let mut host = compile("@export\ndef f(text: str) -> bool:\n    return text == \"text\"\n");
    for (text, same) in [("text", 1), ("test", 0), ("tex", 0)] {
        let mut view = (host.put(text.as_bytes()) as u64).to_le_bytes().to_vec();
        view.extend((text.len() as u64).to_le_bytes());
        let view = Val::I32(host.put(&view) as i32);
        let found = host.call("f", &[view]).expect("no trap");
        assert!(matches!(found, Some(Val::I32(is)) if is == same), "{text}");
    }
}
