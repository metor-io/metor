//! f-strings, which add each of their parts to a `FixedStr`.

mod common;

use common::{Program, errors, is_marked_right};

const HEAD: &str = "
from typing import Literal

type Line = FixedStr[Literal[128]]
type Short = FixedStr[Literal[8]]

class Mode(Enum):
    Off = 0
    Nominal = 7
    SafeHold = 3
    Last = 100

class Only(Enum):
    One = 1

@dataclass
class Point:
    x: f64
    y: f64

    def __str__(self) -> FixedStr[Literal[32]]:
        return f\"({self.x}, {self.y})\"

@dataclass
class Named:
    name: Short

    def __str__(self) -> str:
        return self.name.as_str()

class Raw:
    n: i32

";

/// What is between the quotes, and the text that it is.
const SHOWN: [(&str, &str); 45] = [
    ("", ""),
    ("plain {{x}}", "plain {x}"),
    ("{n}", "-12"),
    ("{n}{n}, {big}", "-12-12, 18446744073709551615"),
    ("{n:5d}|{n:<5}|{n:^5}|{n:05}", "  -12|-12  | -12 |-0012"),
    (
        "{small:#06x} {small:X} {small:b} {small:#o}",
        "0x00ff FF 11111111 0o377",
    ),
    ("{small:+} {small: }", "+255  255"),
    ("{small:*>+6}{small:*=+6}", "**+255+**255"),
    ("{1 + 2} {7}", "3 7"),
    ("{rate}", "0.125"),
    (
        "{rate:.2f} {rate:8.3f}|{rate:<8.1f}|",
        "0.12    0.125|0.1     |",
    ),
    ("{rate:.2e} {rate:+.0f}", "1.25e-01 +0"),
    ("{third}", "0.33333334"),
    ("{1e300} {1e-7} {2.0}", "1e+300 1e-07 2.0"),
    ("{0.0 / rate} {-1.0 / (rate - 0.125)}", "0.0 -inf"),
    ("{yes} {not yes} {n < 0}", "True False True"),
    ("{Mode.Off} {Mode.Nominal}", "Off Nominal"),
    ("{mode}|{mode:>10}|{Mode.Last:.2}", "SafeHold|  SafeHold|La"),
    ("{Only.One}", "One"),
    ("{name}", "idle"),
    ("{name:>6}|{name:^7}|{name:-<6}|", "  idle| idle  |idle--|"),
    ("{name:.2}{name:.9s}{name[1:3]}", "ididledl"),
    ("{'quoted'} {\"é€\":€<3}", "quoted é€€"),
    ("{view}{view.strip():_^5}", " on _on__"),
    ("{xs}", "[1, -2, 3]"),
    ("{xs[1:]} {xs[3:]}", "[-2, 3] []"),
    ("{xs:03}", "[001, -02, 003]"),
    ("{m}", "[[1.0, 2.5], [-3.0, 0.1]]"),
    ("{m:.1f}", "[[1.0, 2.5], [-3.0, 0.1]]"),
    ("{m[1]} {m[0, 1]}", "[-3.0, 0.1] 2.5"),
    ("{point}", "(1.5, -2.0)"),
    ("{point:>14}|{point:.4}", "   (1.5, -2.0)|(1.5"),
    ("{Point(0.5, 1.0)}", "(0.5, 1.0)"),
    ("{Named(name)}", "idle"),
    ("{n=}", "n=-12"),
    ("{n = }, {rate=:.1f}", "n = -12, rate=0.1"),
    ("{xs[0]=} {mode=}", "xs[0]=1 mode=SafeHold"),
    ("{len(name)=}", "len(name)=4"),
    ("{length(f'a{n}')}", "4"),
    ("{f'<{n}>'}", "<-12>"),
    ("{maybe}", "here"),
    ("{(n if yes else 1)}", "-12"),
    ("{double(n)} {double(rate)}", "-24 0.25"),
    ("{n:>40}", "                                     -12"),
    ("a\\tb\\\"{n}\\n", "a\tb\"-12\n"),
];

#[test]
fn values_look_as_in_python() {
    let mut source = format!(
        "{HEAD}
def length(text: Line) -> u32:
    return len(text)

def double[T: (i32, f64)](x: T) -> T:
    return x + x

def there() -> Short | None:
    return \"here\"
"
    );
    for (i, (inside, expected)) in SHOWN.iter().enumerate() {
        // A nested one needs a type of its own.
        let inside = inside.replace("{f'<{n}>'}", "{inner}");
        source += &format!(
            "
def shown_{i}() -> bool:
    n = i32(-12)
    big: u64 = 18446744073709551615
    small: u8 = 255
    rate = 0.125
    third: f32 = 1.0 / 3.0
    yes = True
    mode = Mode.SafeHold
    name: Short = \"idle\"
    view = \" on \"
    xs: Array[i16, Literal[3]] = [1, -2, 3]
    m = [[1.0, 2.5], [-3.0, 0.1]]
    point = Point(1.5, -2.0)
    inner: Short = f'<{{n}}>'
    maybe = there()
    if maybe is None:
        return False
    line: Line = f\"{inside}\"
    return line == {expected:?}
"
        );
    }
    let mut program = Program::new(&source);
    for (i, (inside, expected)) in SHOWN.iter().enumerate() {
        let is_right = program.int(&format!("shown_{i}"), &[]);
        assert_eq!(is_right, 1, "{inside} is not {expected}");
    }
}

const PLACES: &str = "
def bump(n: mut[i32]) -> i32:
    n += 1
    return n

def in_order() -> bool:
    n: i32 = 0
    line: Line = f\"{bump(n)}{n}{bump(n)}{n}\"
    return line == \"1122\" and n == 2

def adds() -> bool:
    line: Line = \"a\"
    line += f\"{1}b\"
    # All values are worked out before any is added.
    line += f\"{len(line)}{len(line)}\"
    line += f\"\"
    line += f\"!\"
    return line == \"a1b33!\"

def replaces() -> bool:
    line: Line = \"a\"
    line = f\"{line}{line}b\"
    line = f\"<{line}>\"
    return line == \"<aab>\"

def cut() -> bool:
    count: i32 = 0
    all: Short = f\"{'1234567€'}{bump(count)}\"
    # Nothing is added after what does not fit, but all of it is worked out.
    is_right = all == \"1234567\" and count == 1
    all = f\"{123456789}\"
    is_right = is_right and all == \"12345678\"
    all = f\"{12:>20}\"
    is_right = is_right and all == \"        \"
    all = \"123\"
    all += f\"{[1, 2, 3]}{0}\"
    return is_right and all == \"123[1, 2\"

@dataclass
class Status:
    line: Line
    lines: Array[Short, Literal[2]]

def next(i: mut[u32]) -> u32:
    i += 1
    return i - 1

def fields() -> bool:
    status = Status(f\"{1}\", [f\"{2}\", \"\"])
    status.line += f\"{3}\"
    status.lines[1] = f\"{status.line}\"
    i: u32 = 0
    status.lines[next(i)] += f\"{i}\"
    is_right = status.line == \"13\" and status.lines[0] == \"21\" and status.lines[1] == \"13\"
    return is_right and i == 1

def size(line: Line) -> u32:
    return len(line)

def view(text: str) -> u32:
    return len(text)

def maybe(n: i32) -> Short | None:
    if n < 0:
        return None
    return f\"n{n}\"

def passed() -> bool:
    found = maybe(5)
    pair: tuple[Short, i32] = (f\"{5}\", 5)
    either: Short = f\"{1}\" if pair[1] == 5 else \"no\"
    is_right = found is not None and found == \"n5\" and maybe(-1) is None
    return is_right and size(f\"{12}{34}\") == 4 and pair[0] == \"5\" and either == \"1\"

def loops() -> bool:
    line: Line = \"\"
    for i in range(3):
        part: Short = f\"{i}\"
        line += part
        if i < 2:
            line += f\",\"
    i = 0
    while size(f\"{line}{i}\") < 7 and i < 10:
        i += 9
        line += f\"{i}\"
    return line == \"0,1,29\"

def write[N: u32](to: mut[FixedStr[N]], xs: Slice[f64]) -> None:
    to += f\"{len(xs)}: {xs:.0f}\"

def generic() -> bool:
    line: Line = \"\"
    short: Short = \"\"
    write(line, [1.0, 2.0])
    write(short, [1.0, 2.0])
    return line == \"2: [1, 2]\" and short == \"2: [1, 2\"

def show[T: (i32, f64)](x: T) -> Line:
    return f\"{x} {x:4}\"

def of_each() -> bool:
    return show(i32(1)) == \"1    1\" and show(1.5) == \"1.5  1.5\"
";

#[test]
fn text_goes_where_a_fixed_str_is_wanted() {
    let mut program = Program::new(&format!("{HEAD}{PLACES}"));
    for name in [
        "in_order", "adds", "replaces", "cut", "fields", "passed", "loops", "generic", "of_each",
    ] {
        assert_eq!(program.int(name, &[]), 1, "{name}");
    }
}

#[test]
fn bad_formats_are_refused() {
    for (inside, message) in [
        (
            "{raw}",
            "an f-string cannot show a `Raw`; give it a `def __str__(self) -> FixedStr[..]`",
        ),
        (
            "{maybe}",
            "an f-string cannot show a `i32 | None`; check that it is not `None` first",
        ),
        ("{(1, 2)}", "an f-string cannot show a `tuple[i64, i64]`"),
        ("{[[[1]]]}", "an f-string cannot show a `Array["),
        ("{None}", "an f-string cannot show a `None`"),
        ("{nothing}", "nothing is named `nothing`"),
        ("{n!r}", "`!r` and the like are not supported"),
        ("{n:{n}}", "a format cannot have braces in it"),
        (
            "{n:.2f}",
            "`f` does not format an integer; `d`, `x`, `X`, `o`, and `b` would, or convert it",
        ),
        ("{n:.2}", "an integer has no precision"),
        ("{n:,}", "`,` is not a format that is supported"),
        ("{n:5dd}", "`5dd` is not a format that is supported"),
        ("{n:#}", "`#` goes with `x`, `X`, `o`, or `b`"),
        ("{n:2000}", "a width is at most 1024"),
        ("{x:.200f}", "a precision is at most 100"),
        ("{x:.f}", "the `.` needs a precision, as in `.3f`"),
        (
            "{x:.3}",
            "say how to write the digits, as in `.3f` or `.3e`",
        ),
        ("{x:d}", "`d` does not format a float; `f` and `e` would"),
        ("{text:05}", "`05` only formats numbers"),
        ("{text:+}", "`+` only formats numbers"),
        ("{text:d}", "`d` does not format text; `s` would"),
        ("{n < 1:>5}", "a `bool` takes no format"),
        ("123456789{n}", "this has 9 bytes, and there is room for 8"),
    ] {
        let source = format!(
            "def f(n: i32, x: f64, text: str, raw: ref[Raw], maybe: i32 | None) -> None:
    line: Short = f\"{inside}\"  # ERR {message}"
        );
        let whole = format!("{HEAD}{source}");
        assert!(
            is_marked_right(HEAD, &source),
            "{source}\n{:?}",
            errors(&whole)
        );
    }
    for source in [
        "def f() -> None:\n    line = f\"a\"  # ERR this needs room for its text, as in `line: FixedStr[Literal[64]] = f\"..\"`; a `str` has none",
        "def f() -> None:\n    line: str = f\"a\"  # ERR this needs room for its text",
        "def g(text: str) -> None:\n    pass\ndef f() -> None:\n    g(f\"a\")  # ERR this needs room for its text",
        "def f(line: ref[Line]) -> None:\n    line += f\"a\"  # ERR `line` is a read-only borrow; declare it `mut[FixedStr[Literal[128]]]`",
        "def f(line: mut[Line]) -> None:\n    line += f\"{line}\"  # ERR `line` is already borrowed",
        "def f(line: mut[Line]) -> None:\n    line += f\"{line[1:]}\"  # ERR `line` is already borrowed",
        "LINE: Line = f\"{1}\"  # ERR an f-string cannot be a part of a constant or a default",
        "def f(line: Line = f\"{1}\") -> None:  # ERR an f-string cannot be a part of a constant or a default\n    pass",
        "class A:\n    n: i32\n    def __str__(self) -> i32:  # ERR this has to be `def __str__(self) -> FixedStr[..]`, or `-> str`\n        return 1",
        "class A:\n    n: i32\n    def __str__(self: mut[Self]) -> Short:  # ERR this has to be `def __str__(self) -> FixedStr[..]`, or `-> str`\n        return \"a\"",
    ] {
        let whole = format!("{HEAD}{source}");
        assert!(
            is_marked_right(HEAD, source),
            "{source}\n{:?}",
            errors(&whole)
        );
    }
}
