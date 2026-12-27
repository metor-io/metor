//! Bytes and text.

mod common;

#[cfg(feature = "verify")]
use common::oracle;
use common::{Host, compile, errors};
use wasmi::Val;

const FIND: &str = r#"
def same(a: Slice[u8], b: Slice[u8]) -> bool:
    return a == b

def differ(a: Slice[u8], b: Slice[u8]) -> bool:
    return a != b

def starts(a: Slice[u8], b: Slice[u8]) -> bool:
    return a.startswith(b)

def ends(a: Slice[u8], b: Slice[u8]) -> bool:
    return a.endswith(b)

def find(a: Slice[u8], b: Slice[u8]) -> i64:
    at = a.find(b)
    if at is None:
        return -1
    return i64(at)

def strip(a: Slice[u8], b: Slice[u8]) -> Slice[u8]:
    return a.strip(b)

def trim(a: Slice[u8]) -> Slice[u8]:
    return a.strip()
"#;

/// The arguments that pass a view of `bytes`.
fn view(host: &mut Host, bytes: &[u8]) -> [Val; 2] {
    let at = host.put(if bytes.is_empty() { b"\0" } else { bytes });
    [Val::I32(at as i32), Val::I32(bytes.len() as i32)]
}

/// Calls `name`, which returns a view.
fn viewed(host: &mut Host, name: &str, args: &[&[u8]]) -> Vec<u8> {
    let out = host.alloc(16);
    let mut all = vec![Val::I32(out as i32)];
    for arg in args {
        all.extend(view(host, arg));
    }
    host.call(name, &all).expect("no trap");
    let found = host.read(out, 16);
    let word = |at: usize| u32::from_le_bytes(found[at..at + 4].try_into().expect("4 bytes"));
    host.read(word(0), word(8) as usize)
}

fn int(host: &mut Host, name: &str, args: &[&[u8]]) -> i64 {
    let mut all = Vec::new();
    for arg in args {
        all.extend(view(host, arg));
    }
    match host.call(name, &all).expect("no trap") {
        Some(Val::I32(value)) => value.into(),
        Some(Val::I64(value)) => value,
        other => panic!("{other:?}"),
    }
}

#[test]
fn bytes_are_searched_as_rust_does() {
    let mut host = compile(&[("test", FIND)], "test");
    let all: [&[u8]; 9] = [
        b"",
        b"a",
        b"b",
        b"ab",
        b"aab",
        b"aaab",
        b"aba",
        b"$GPGGA,1",
        b" \t a b\r\n",
    ];
    for a in all {
        let trimmed = a.trim_ascii();
        assert_eq!(viewed(&mut host, "trim", &[a]), trimmed, "{a:?}");
        for b in all {
            let found = (0..=a.len()).find(|at| a[*at..].starts_with(b));
            let found = found.map_or(-1, |at| at as i64);
            assert_eq!(int(&mut host, "find", &[a, b]), found, "{a:?} {b:?}");
            for (name, right) in [
                ("same", a == b),
                ("differ", a != b),
                ("starts", a.starts_with(b)),
                ("ends", a.ends_with(b)),
            ] {
                assert_eq!(
                    int(&mut host, name, &[a, b]),
                    i64::from(right),
                    "{name} {a:?} {b:?}"
                );
            }
            let mut left = a;
            while let [first, rest @ ..] = left
                && b.contains(first)
            {
                left = rest;
            }
            while let [rest @ .., last] = left
                && b.contains(last)
            {
                left = rest;
            }
            assert_eq!(viewed(&mut host, "strip", &[a, b]), left, "{a:?} {b:?}");
        }
    }
}

const LITERALS: &str = r#"
HEADER = b"$GP" b"GGA"
SYNC: Array[u8, Literal[2]] = b"\xb5b"

def fast_or_slow(fast: bool) -> Slice[u8]:
    return b"fast" if fast else b"slow"

def name(fast: bool, x: Slice[u8]) -> bool:
    return fast_or_slow(fast) == x

def zeros() -> Slice[u8]:
    return b"\0\0\0"

def none() -> Slice[u8]:
    return b""

def constants(three: Slice[u8]) -> bool:
    return zeros() == three and len(none()) == 0 and none() == three[:0]

def sum() -> u32:
    total: u32 = 0
    for b in b"\x01\x02\x03":
        total += u32(b)
    return total + u32(HEADER[0]) + u32(SYNC[0]) + u32(len(HEADER))

def array() -> Array[u8, Literal[6]]:
    a = HEADER
    a[0] = 33
    b = HEADER
    b[1] = a[0]
    return b

def matches(x: Slice[u8]) -> bool:
    return x.startswith(HEADER) and x[6:] == b"\"\\"

def grows() -> bool:
    line: FixedList[u8, Literal[8]] = b"ab"
    line.extend(b"cd")
    empty: FixedList[u8, Literal[8]] = b""
    return line == b"abcd" and len(empty) == 0 and b"abc" == line[:3]
"#;

#[test]
fn byte_literals_are_arrays_and_views() {
    let mut host = compile(&[("test", LITERALS)], "test");
    // Where the module keeps its constants differs from one backend to another,
    // so the views of them are compared in the module.
    for (fast, right) in [(1, b"fast"), (0, b"slow")] {
        let [at, len] = view(&mut host, right);
        let found = host.call("name", &[Val::I32(fast), at, len]);
        assert_eq!(found.expect("no trap").and_then(|x| x.i32()), Some(1));
    }
    assert_eq!(int(&mut host, "constants", &[&[0; 3]]), 1);
    assert_eq!(int(&mut host, "sum", &[]), 6 + 36 + 0xb5 + 6);
    let out = host.alloc(6);
    host.call("array", &[Val::I32(out as i32)])
        .expect("no trap");
    assert_eq!(host.read(out, 6), b"$!PGGA");
    assert_eq!(int(&mut host, "matches", &[b"$GPGGA\"\\"]), 1);
    assert_eq!(int(&mut host, "matches", &[b"$GPGGA"]), 0);
    assert_eq!(int(&mut host, "grows", &[]), 1);
}

#[test]
fn byte_literals_are_checked() {
    let found = errors(
        r#"
def f(x: Slice[u8], y: Slice[u16]) -> None:
    a: Array[u8, Literal[2]] = b"abc"
    b: FixedList[u8, Literal[2]] = b"abc"
    c = b""
    d = x == y
    e = y.find(b"a")
    g = x.find(1)
"#,
    );
    assert_eq!(
        found,
        [
            "3: expected `Array[u8, Literal[2]]`, found `Array[u8, Literal[3]]`",
            "4: a `FixedList[u8, Literal[2]]` cannot hold these 3 bytes",
            "5: an array has at least 1 element",
            "6: expected `Slice[u8]`, found `Slice[u16]`",
            "7: `Slice[u16]` has no `find`",
            "8: expected `Slice[u8]`, found an integer",
        ]
    );
}

const TEXT: &str = r#"
from dataclasses import dataclass
from typing import Literal

SAFE = "SAFE"
type Name = FrameStr[Literal[8]]

@derive(Copy)
@dataclass
class Command:
    name: Name
    n: i32

@derive(Copy)
@dataclass
class Other:
    n: i32

def same(a: str, b: str) -> bool:
    return a == b

def find(a: str, b: str) -> i64:
    at = a.find(b)
    if at is None:
        return -1
    return i64(at)

def has(a: str, b: str) -> bool:
    return b in a

def lacks(a: str, b: str) -> bool:
    return b not in a

def starts(a: str, b: str) -> bool:
    return a.startswith(b)

def ends(a: str, b: str) -> bool:
    return a.endswith(b)

def strip(a: str, b: str) -> str:
    return a.strip(b)

def trim(a: str) -> str:
    return a.strip()

def cut(a: str, start: usize, end: usize) -> str:
    return a[start:end]

def store(a: str) -> Name:
    return a

def shorten(a: Name) -> FrameStr[Literal[4]]:
    return a

def read(a: Name, b: str) -> bool:
    return a == b and len(a) == len(b) and b == a and not (a != b)

def kind(a: str) -> i32:
    match a:
        case "":
            return 0
        case "SAFE" | "HOLD":
            return 1
        case "naïve":
            return 2
        case other if other.startswith("x"):
            return i32(len(other))
        case _:
            return -1

def command(a: str, which: i32) -> i32:
    x: Command | Other | None = None
    if which == 1:
        x = Command(a, 5)
    elif which == 2:
        x = Other(7)
    match x:
        case Command(name="go", n=n):
            return n
        case Command(name="stop"):
            return 100
        case Other(n):
            return n
        case Command():
            return -1
        case None:
            return -2

def literals() -> bool:
    a: Name = SAFE
    b = Command("go", 1)
    c = Command("go", 1)
    d = Command("no", 1)
    text = "a" if b == d else "é"
    return a == "SAFE" and b == c and b != d and len(text) == 2 and SAFE == a and "" == text[2:]

def fields(a: str) -> u32:
    count: u32 = 0
    total: u32 = 0
    for part in a.split(","):
        count += 1
        if part == "skip":
            continue
        if part == "stop":
            break
        n = u32.parse(part.strip())
        if n is not None:
            total += n
    return total * 100 + count

def pieces(a: str, by: str) -> u32:
    count: u32 = 0
    for part in a.split(by):
        assert_small = part[0:0]
        count += u32(len(part)) * 10 + 1 + u32(len(assert_small))
    return count
"#;

const WORDS: [&str; 16] = [
    "",
    "a",
    "é",
    "aé",
    "éa",
    "né",
    "日本",
    "本",
    "naïve",
    "SAFE",
    "HOLD",
    "xyz",
    " \t é a\r\n",
    "a,b,,c",
    ",",
    "éaé",
];

fn text(host: &mut Host, name: &str, args: &[&str]) -> String {
    let args: Vec<_> = args.iter().map(|arg| arg.as_bytes()).collect();
    String::from_utf8(viewed(host, name, &args)).expect("text stays text")
}

fn words(args: &[&'static str]) -> Vec<&'static [u8]> {
    args.iter().map(|arg| arg.as_bytes()).collect()
}

#[test]
fn text_is_searched_as_rust_does() {
    let mut host = compile(&[("test", TEXT)], "test");
    let white = |c: char| " \t\n\r\x0b\x0c".contains(c);
    for a in WORDS {
        assert_eq!(text(&mut host, "trim", &[a]), a.trim_matches(white));
        for b in WORDS {
            let args = words(&[a, b]);
            let found = a.find(b).map_or(-1, |at| at as i64);
            assert_eq!(int(&mut host, "find", &args), found, "{a:?} {b:?}");
            for (name, right) in [
                ("same", a == b),
                ("has", a.contains(b)),
                ("lacks", !a.contains(b)),
                ("starts", a.starts_with(b)),
                ("ends", a.ends_with(b)),
            ] {
                let right = i64::from(right);
                assert_eq!(int(&mut host, name, &args), right, "{name} {a:?} {b:?}");
            }
            let stripped = a.trim_matches(|c| b.contains(c));
            assert_eq!(text(&mut host, "strip", &[a, b]), stripped, "{a:?} {b:?}");
            if !b.is_empty() {
                let parts: i64 = a.split(b).map(|part| part.len() as i64 * 10 + 1).sum();
                assert_eq!(int(&mut host, "pieces", &args), parts, "{a:?} {b:?}");
            }
        }
    }
    let [at, len] = view(&mut host, b"a");
    let [by, _] = view(&mut host, b"");
    let none = host.call("pieces", &[at, len, by, Val::I32(0)]);
    assert!(none.is_err(), "nothing to split at");
}

#[test]
fn text_is_cut_between_characters() {
    let mut host = compile(&[("test", TEXT)], "test");
    for a in WORDS {
        for start in 0..=a.len() + 1 {
            for end in 0..=a.len() + 1 {
                let [at, len] = view(&mut host, a.as_bytes());
                let out = host.alloc(16);
                let bounds = [start, end].map(|x| Val::I32(x as i32));
                let args = [
                    Val::I32(out as i32),
                    at.clone(),
                    len,
                    bounds[0].clone(),
                    bounds[1].clone(),
                ];
                let found = host.call("cut", &args);
                match a.get(start..end) {
                    Some(_) => {
                        found.expect("a good range");
                        let found = host.read(out, 16);
                        let word = |at: usize| {
                            u32::from_le_bytes(found[at..at + 4].try_into().expect("4 bytes"))
                        };
                        let base = at.i32().expect("an address") as u32;
                        assert_eq!(word(0) - base, start as u32);
                        assert_eq!(word(8), (end - start) as u32);
                    }
                    None => assert!(found.is_err(), "{a:?}[{start}:{end}]"),
                }
            }
        }
    }
}

/// What `FrameStr::truncated` in `metor-component` makes, in `size` bytes.
fn truncated(text: &str, size: usize) -> Vec<u8> {
    let text = text.split('\0').next().unwrap_or_default();
    let mut end = text.len().min(size - 1);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut bytes = text.as_bytes()[..end].to_vec();
    bytes.resize(size, 0);
    bytes
}

#[test]
fn stored_text_is_what_rust_stores() {
    let mut host = compile(&[("test", TEXT)], "test");
    let long = [
        "1234567",
        "12345678",
        "123456é",
        "12345é",
        "1234日本",
        "a\0b",
        "\0",
        "é日本é",
    ];
    for a in WORDS.into_iter().chain(long) {
        let [at, len] = view(&mut host, a.as_bytes());
        let out = host.alloc(8);
        host.call("store", &[Val::I32(out as i32), at, len])
            .expect("no trap");
        let stored = truncated(a, 8);
        assert_eq!(host.read(out, 8), stored, "{a:?}");
        let short = host.alloc(4);
        host.call("shorten", &[Val::I32(short as i32), Val::I32(out as i32)])
            .expect("no trap");
        let text = std::str::from_utf8(&stored).expect("text");
        assert_eq!(host.read(short, 4), truncated(text, 4));
    }
    // What is not text ends it, and so does the end of the bytes.
    for (bytes, text) in [
        (b"ab\xffcdefg", "ab"),
        (b"ab\0\xffdefg", "ab"),
        (b"abcdefgh", "abcdefgh"),
        (b"abcdef\xe6\x97", "abcdef"),
        (b"\x80bcdefgh", ""),
        (b"a\xed\xa0\x80efgh", "a"),
        (b"a\xc0\x80defgh", "a"),
    ] {
        let at = host.put(bytes);
        let [text, len] = view(&mut host, text.as_bytes());
        let found = host.call("read", &[Val::I32(at as i32), text, len]);
        assert_eq!(found.expect("no trap").and_then(|x| x.i32()), Some(1));
    }
}

#[test]
fn text_is_matched() {
    let mut host = compile(&[("test", TEXT)], "test");
    let kinds = [
        ("", 0),
        ("SAFE", 1),
        ("HOLD", 1),
        ("naïve", 2),
        ("xyz", 3),
        ("SAF", -1),
    ];
    for (a, kind) in kinds {
        assert_eq!(int(&mut host, "kind", &[a.as_bytes()]), kind, "{a}");
    }
    for (a, which, right) in [
        ("go", 1, 5),
        ("stop", 1, 100),
        ("other", 1, -1),
        ("go", 2, 7),
        ("go", 0, -2),
    ] {
        let [at, len] = view(&mut host, a.as_bytes());
        let found = host.call("command", &[at, len, Val::I32(which)]);
        assert_eq!(found.expect("no trap").and_then(|x| x.i32()), Some(right));
    }
    assert_eq!(int(&mut host, "literals", &[]), 1);
    for (a, right) in [
        ("", 1),
        ("1,2,3", 603),
        ("1, 20 ,skip,x,-1,+5", 2606),
        ("4,,stop,9", 403),
        (",", 2),
    ] {
        assert_eq!(int(&mut host, "fields", &[a.as_bytes()]), right, "{a}");
    }
}

const PARSE: &str = r#"
def f(s: str) -> f64 | None:
    return f64.parse(s)

def g(s: str) -> f32 | None:
    return f32.parse(s)

def h(s: str) -> i64 | None:
    return i64.parse(s)

def i(s: str) -> i8 | None:
    return i8.parse(s)

def j(s: str) -> usize | None:
    return usize.parse(s)

def k(s: str) -> u64 | None:
    return u64.parse(s)
"#;

#[test]
fn numbers_are_parsed_as_rust_does() {
    let mut host = compile(&[("test", PARSE)], "test");
    for a in [
        "0",
        "-0",
        "+7",
        "007",
        "1.5",
        ".5",
        "5.",
        "-2e-3",
        "1E400",
        "nan",
        "-inf",
        "infinity",
        " 1",
        "1 ",
        "1_000",
        "",
        "-",
        "127",
        "128",
        "-128",
        "-129",
        "4294967295",
        "4294967296",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775808",
        "0x10",
        "é",
        ".",
        "2.2250738585072011e-308",
        "0.1",
        "16777217",
        "1e",
        "--1",
    ] {
        let mut check = |name: &str, right: Option<Vec<u8>>, size: usize| {
            let out = host.alloc(2 * size);
            let [at, len] = view(&mut host, a.as_bytes());
            host.call(name, &[Val::I32(out as i32), at, len])
                .expect("no trap");
            let found = host.read(out, size + 1);
            assert_eq!(found[size], u8::from(right.is_some()), "{name} {a:?}");
            if let Some(right) = right {
                assert_eq!(found[..size], right, "{name} {a:?}");
            }
        };
        let bytes = |x: f64| x.to_le_bytes().to_vec();
        check("f", a.parse().ok().map(bytes), 8);
        check(
            "g",
            a.parse().ok().map(|x: f32| x.to_le_bytes().to_vec()),
            4,
        );
        check(
            "h",
            a.parse().ok().map(|x: i64| x.to_le_bytes().to_vec()),
            8,
        );
        check("i", a.parse().ok().map(|x: i8| x.to_le_bytes().to_vec()), 1);
        check(
            "j",
            a.parse().ok().map(|x: u32| x.to_le_bytes().to_vec()),
            4,
        );
        check(
            "k",
            a.parse().ok().map(|x: u64| x.to_le_bytes().to_vec()),
            8,
        );
    }
}

#[test]
fn text_is_checked() {
    let found = errors(
        r#"
from dataclasses import dataclass
from typing import Literal

@dataclass
class A:
    s: str

def f(s: str, b: Slice[u8], name: FrameStr[Literal[4]]) -> str:
    a: FrameStr[Literal[4]] = "SAFE"
    c = s[0]
    d = s + name
    e = s == b
    g = s < name
    h = 1 in s
    for x in s:
        pass
    y = s.split(",")
    for z in s.split(""):
        pass
    i: Slice[u8] = s
    j: FrameStr[Literal[4]] = "a\0"
    s = "x"
    k = [s, s]
    match s:
        case 1:
            pass
    match s:
        case "a":
            pass
    return name

def g(b: Slice[u8]) -> str:
    return b
"#,
    );
    assert_eq!(
        found,
        [
            "7: a struct cannot store a borrow",
            "10: a `FrameStr[Literal[4]]` holds at most 3 bytes, and this has 4",
            "11: text has no single bytes; write `s.as_bytes()[i]`, or `s[i:j]` for text",
            "12: text does not join with `+`; write `f\"{a}{b}\"`",
            "13: expected `str`, found `Slice[u8]`",
            "14: text has no order here; it compares with `==`",
            "15: `in` looks for text in text, not a `i64` in a `str`",
            "16: loop over `s.split(\",\")` or `s.as_bytes()`",
            "18: `split` only works in a `for`",
            "19: this has to split at something",
            "21: expected `Slice[u8]`, found `str`",
            "22: a NUL would end this text",
            "23: `s` is a parameter; assign to a new name",
            "24: a list needs a type here, as in `v: Vec3 = [1.0, 2.0, 3.0]`",
            "26: a case for text is text in quotes",
            "28: this `match` needs a `case _`",
            "31: `name` does not outlive this call",
            "34: expected `str`, found `Slice[u8]`",
        ],
    );
}

#[test]
fn text_borrows_what_it_looks_at() {
    let found = errors(
        r#"
from typing import Literal

def f() -> str:
    name: FrameStr[Literal[4]] = "abc"
    return name[1:]

def g() -> bool:
    name: FrameStr[Literal[4]] = "abc"
    part = name[1:]
    name = "x"
    return part == "bc"

def h() -> bool:
    name: FrameStr[Literal[4]] = "abc"
    part = name[1:]
    name = part
    return name == "bc"
"#,
    );
    assert_eq!(
        found,
        [
            "6: `name` does not outlive this call",
            "11: `part` still borrows `name`",
        ]
    );
}

/// Calls `name`, which returns a `FrameStr` of `size` bytes.
fn framed(host: &mut Host, name: &str, args: &[Val], size: usize) -> String {
    let out = host.alloc(size);
    framed_at(host, name, args, out, size)
}

fn framed_at(host: &mut Host, name: &str, args: &[Val], out: u32, size: usize) -> String {
    let mut all = vec![Val::I32(out as i32)];
    all.extend_from_slice(args);
    host.call(name, &all).expect("no trap");
    let bytes = host.read(out, size);
    let end = bytes.iter().position(|byte| *byte == 0).expect("a NUL");
    assert!(bytes[end..].iter().all(|byte| *byte == 0), "{bytes:?}");
    String::from_utf8(bytes[..end].to_vec()).expect("it is text")
}

#[cfg(feature = "verify")]
const FLOAT_FORMATS: [&str; 32] = [
    "",
    ".0f",
    ".1f",
    ".2f",
    ".3f",
    "f",
    ".17f",
    ".100f",
    ".0e",
    ".2e",
    "e",
    ".100e",
    "+",
    " ",
    "-",
    "+.1f",
    " .1f",
    "010.2f",
    "+010.2f",
    "05",
    ">12",
    "<12.2f",
    "^13.1f",
    "*^+13.1f",
    "=+10.1f",
    "é>9.1f",
    "]>9.1f",
    "<010.1f",
    "x=30",
    "40",
    "é^400",
    "日=+300.1e",
];

#[cfg(feature = "verify")]
const INT_FORMATS: [&str; 28] = [
    "", "d", "5", "05", "+", " d", "x", "X", "o", "b", "#x", "#X", "#o", "#b", "#06x", "#010b",
    "+#x", "<6", "^7", ">30", "*=+8", "é^90b", ".2f", "f", ".0f", "+012.1e", "e", "<05",
];

/// Every value is also formatted into text of the size the compiler picks,
/// whose length shows that nothing was cut.
#[cfg(feature = "verify")]
#[test]
fn numbers_are_formatted_as_python_does() {
    let mut seed = 7_u64;
    let mut random = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed ^ (seed >> 29)
    };
    let mut floats: Vec<f64> = vec![
        0.0,
        -0.0,
        1.0,
        0.1,
        -1.5,
        0.5,
        2.5,
        1e15,
        1e16,
        -123_456_789_012_345_680.0,
        1e-4,
        1e-5,
        9.999e-5,
        1e22,
        5e-324,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.125,
        0.375,
        2.675,
        -1e100,
        1.0 / 3.0,
        99_999.5,
        0.05,
        -0.04,
        1234.5678,
        -2.225_073_858_507_201_4e-308,
        -0.000_123_456_789_012_345_67,
        9_007_199_254_740_993.0,
    ];
    floats.extend((0..24).map(|_| f64::from_bits(random())));
    floats.extend((0..8).map(|_| (random() % 20_001) as f64 / 1000.0 - 10.0));
    let mut ints = vec![0, 1, 7, 255, u64::MAX, u64::MAX - 254];
    for bits in [8, 16, 32, 64] {
        ints.extend([(1 << (bits - 1)) - 1, 1 << (bits - 1)]);
    }
    ints.extend((0..8).map(|_| random()));

    let mut cases = Vec::new();
    for (ty, formats) in [
        ("f64", &FLOAT_FORMATS[..]),
        ("f32", &FLOAT_FORMATS),
        ("i64", &INT_FORMATS),
        ("u64", &INT_FORMATS),
        ("i32", &INT_FORMATS),
        ("u32", &INT_FORMATS),
        ("i16", &INT_FORMATS),
        ("u16", &INT_FORMATS),
        ("i8", &INT_FORMATS),
        ("u8", &INT_FORMATS),
    ] {
        for format in formats {
            // CPython has no `f32` to give the shortest digits of.
            let has_digits = format.ends_with(['f', 'e']);
            if ty == "f32" && !has_digits {
                continue;
            }
            cases.push((ty, *format));
        }
    }
    let mut source = String::from("from typing import Literal\n");
    for (i, (ty, format)) in cases.iter().enumerate() {
        source += &format!(
            "
def format{i}(x: {ty}) -> FrameStr[Literal[1024]]:
    return f\"{{x:{format}}}\"

def len{i}(x: {ty}) -> usize:
    return len(f\"{{x:{format}}}\")
"
        );
    }
    let mut asked = Vec::new();
    let mut args = Vec::new();
    for (i, (ty, format)) in cases.iter().enumerate() {
        let values: Vec<(u64, Val)> = match *ty {
            "f64" => floats
                .iter()
                .map(|x| (x.to_bits(), Val::F64((*x).into())))
                .collect(),
            "f32" => floats
                .iter()
                .map(|x| *x as f32)
                .map(|x| (x.to_bits().into(), Val::F32(x.into())))
                .collect(),
            "i64" | "u64" => ints.iter().map(|x| (*x, Val::I64(*x as i64))).collect(),
            "i32" | "u32" => ints.iter().map(|x| (*x, Val::I32(*x as i32))).collect(),
            "i16" => ints
                .iter()
                .map(|x| (*x, Val::I32((*x as i16).into())))
                .collect(),
            "u16" => ints
                .iter()
                .map(|x| (*x, Val::I32((*x as u16).into())))
                .collect(),
            "i8" => ints
                .iter()
                .map(|x| (*x, Val::I32((*x as i8).into())))
                .collect(),
            _ => ints
                .iter()
                .map(|x| (*x, Val::I32((*x as u8).into())))
                .collect(),
        };
        for (bits, value) in values {
            asked.push((*ty, bits, *format));
            args.push((i, value));
        }
    }
    let wanted = oracle::format(&asked);
    let mut host = compile(&[("test", &source)], "test");
    // One place for them all, since every call compares all of memory.
    let out = host.alloc(1024);
    for (((i, value), asked), wanted) in args.into_iter().zip(&asked).zip(wanted) {
        let name = format!("format{i}");
        let args = std::slice::from_ref(&value);
        let found = framed_at(&mut host, &name, args, out, 1024);
        assert_eq!(found, wanted, "{asked:?}");
        let len = host.call(&format!("len{i}"), &[value]).expect("no trap");
        assert_eq!(
            len.and_then(|x| x.i32()),
            Some(wanted.len() as i32),
            "{asked:?}"
        );
    }
}

const FORMAT: &str = r#"
from dataclasses import dataclass
from typing import Literal

type Name = FrameStr[Literal[8]]
type Line = FrameStr[Literal[64]]

class Mode(Enum):
    IDLE = 0
    SAFE = 1
    DÉTUMBLE = 7

@dataclass
class Status:
    name: Name
    lines: Array[i32, Literal[2]]

    @mut
    def bump(self) -> i32:
        self.name += "!"
        self.lines[0] += 1
        return self.lines[0]

def mixed(mode: Mode, x: f64, on: bool, n: Name) -> Line:
    return f"{mode}|{mode:>9}|{on}|{n}|{n:.2}|{n:^8}|{{{x:.2f}}}" f" {'q'}" "!"

def arrays(v: Vec3, m: Array[u8, Literal[2], Literal[2]]) -> FrameStr[Literal[128]]:
    return f"{v} {v:.1f} {m:02x} {[1, 2]} {v[1]} {m[1]}"

def f32s(x: f32) -> Line:
    return f"{x}"

def short(s: str) -> Name:
    return f"{s}{s}"

def order() -> Line:
    s = Status("ab", [1, 2])
    return f"{s.name} {s.lines} {s.bump()} {s.name} {s.lines[0]} {s.bump() + s.lines[0]} {s.name}"

def builds(s: str) -> Line:
    line: Line = ""
    for part in s.split(","):
        if len(line) > 0:
            line += "; "
        line += f"{part.strip()}={len(part)}"
    return line

def appends(s: str) -> Name:
    n: Name = s
    n += n
    n += f"<{n}>"
    return n

def fields(s: str) -> Line:
    at = Status(s, [0, 0])
    at.name += "é"
    at.name += at.name[:1]
    all: Array[Name, Literal[2]] = ["x", "y"]
    all[1] += at.name
    return f"{at.name},{all[0]},{all[1]}"

def again(s: str) -> Name:
    n: Name = s
    n = f"[{n}]"
    n = f"{n[1:]}{n}"
    return n

def optional(s: str) -> Line:
    n: Name | None = f"{s}?"
    if n is None:
        return ""
    return f"{n}{n}" if len(n) > 1 else "none"

def measured[N: int](s: FrameStr[N]) -> usize:
    return len(f"{s}{s}")

def generic(s: str) -> bool:
    n: Name = s
    return f"{n}" == s and measured(n) == 2 * len(s) and f"{s:.3}" in s and len(f"") == 0
"#;

#[test]
fn text_is_built() {
    let mut host = compile(&[("test", FORMAT)], "test");
    let name = |host: &mut Host, text: &str| {
        let mut bytes = text.as_bytes().to_vec();
        bytes.resize(8, 0);
        Val::I32(host.put(&bytes) as i32)
    };
    for (mode, x, on, n, right) in [
        (
            0,
            1.0,
            1,
            "né",
            "IDLE|     IDLE|True|né|né|   né   |{1.00} q!",
        ),
        (
            7,
            -0.125,
            0,
            "",
            "DÉTUMBLE| DÉTUMBLE|False|||        |{-0.12} q!",
        ),
        (
            1,
            1e9,
            0,
            "abcdefg",
            "SAFE|     SAFE|False|abcdefg|ab|abcdefg |{1000000000.00} q!",
        ),
    ] {
        let n = name(&mut host, n);
        let args = [Val::I32(mode), Val::F64(x.into()), Val::I32(on), n];
        // It is cut at 63 bytes.
        let mut end = right.len().min(63);
        while !right.is_char_boundary(end) {
            end -= 1;
        }
        assert_eq!(framed(&mut host, "mixed", &args, 64), right[..end]);
    }
    let v = host.put(&[0.5_f64, -1e20, f64::NAN].map(f64::to_le_bytes).concat());
    let m = host.put(&[1, 2, 255, 0]);
    assert_eq!(
        framed(
            &mut host,
            "arrays",
            &[v, m].map(|x| Val::I32(x as i32)),
            128
        ),
        "[0.5, -1e+20, nan] [0.5, -100000000000000000000.0, nan] \
         [[01, 02], [ff, 00]] [1, 2] -1e+20 [255, 0]"
    );
    for (x, right) in [
        (0.1_f32, "0.1"),
        (f32::MAX, "3.4028235e+38"),
        (-1_234_567_900_000_000.0, "-1234568000000000.0"),
        (1e-45, "1e-45"),
        (16_777_216.0, "16777216.0"),
    ] {
        assert_eq!(framed(&mut host, "f32s", &[Val::F32(x.into())], 64), right);
    }
    assert_eq!(
        framed(&mut host, "order", &[], 64),
        "ab [1, 2] 2 ab! 2 6 ab!!"
    );
    for (function, size, given, right) in [
        ("short", 8, "ab", "abab"),
        ("short", 8, "naïve", "naïven"),
        ("short", 8, "日本", "日本"),
        ("builds", 64, " a,bc ,", "a=2; bc=3; =0"),
        ("appends", 8, "a", "aa<aa>"),
        ("appends", 8, "ab", "abab<ab"),
        ("fields", 64, "ab", "abéa,x,yabéa"),
        ("fields", 64, "abcdef", "abcdefa,x,yabcdef"),
        ("again", 8, "ab", "ab][ab]"),
        ("optional", 64, "ab", "ab?ab?"),
        ("optional", 64, "", "none"),
    ] {
        let args = view(&mut host, given.as_bytes());
        assert_eq!(
            framed(&mut host, function, &args, size),
            right,
            "{function}"
        );
    }
    assert_eq!(int(&mut host, "generic", &["né".as_bytes()]), 1);
}

#[test]
fn text_formats_are_checked() {
    let body = |line: &str| {
        errors(&format!(
            "from typing import Literal\ntype Name = FrameStr[Literal[8]]\n\
             def f(x: f64, i: i32, s: str, on: bool, o: f64 | None, t: Timestamp, \
             big: Array[f64, Literal[17]], n: Name) -> None:\n    {line}\n"
        ))
    };
    for (line, message) in [
        (
            "a = f\"{x:g}\"",
            "`g` does not format a float; `f` and `e` would",
        ),
        ("a = f\"{i:%}\"", "`%` does not format an integer"),
        (
            "a = f\"{x:.3}\"",
            "say how to write the digits, as in `.3f` or `.3e`",
        ),
        ("a = f\"{i:.3d}\"", "an integer has no precision"),
        ("a = f\"{i:,}\"", "`,` is not a format that is supported"),
        ("a = f\"{i:_x}\"", "`_x` is not a format that is supported"),
        ("a = f\"{x:.101f}\"", "a precision is at most 100"),
        ("a = f\"{x:9999999999}\"", "a width is at most 1024"),
        ("a = f\"{x:.f}\"", "the `.` needs a precision"),
        ("a = f\"{x:#.1f}\"", "`#` goes with `x`"),
        ("a = f\"{on:>5}\"", "a `bool` takes no format"),
        ("a = f\"{n:05}\"", "`05` only formats numbers"),
        ("a = f\"{n:=5}\"", "`=5` only formats numbers"),
        ("a = f\"{x!r}\"", "`!r`, `!s`, and `!a` are not supported"),
        ("a = f\"{x=}\"", "`{x=}` is not supported; write `x={x}`"),
        ("a = f\"{x:{i}}\"", "a format cannot depend on a value"),
        ("a = f\"{o}\"", "a `f64 | None` cannot go in text"),
        ("a = f\"{t}\"", "a `Timestamp` cannot go in text"),
        ("a = f\"{None}\"", "a `None` cannot go in text"),
        (
            "a = f\"{big}\"",
            "a `Array[f64, Literal[17]]` has more than 16 elements",
        ),
        ("a = f\"{missing}\"", "nothing is named `missing`"),
        (
            "a = f\"n {s}\"",
            "this could be of any length, so give the text a type",
        ),
        ("n += \"a\"", "`n` is a parameter; assign to a new name"),
        (
            "a = \"a\"\n    a += \"b\"",
            "a `str` is a view, which cannot grow",
        ),
        (
            "a: Name = \"\"\n    a += 1",
            "a `i64` does not join text; write `f\"{x}\"`",
        ),
    ] {
        let found = body(line);
        assert!(
            found.iter().any(|error| error.contains(message)),
            "{line}: {found:?}"
        );
        assert_eq!(found.len(), 1, "{line}: {found:?}");
    }
    let escaped = errors("def f(x: f64) -> str:\n    return f\"{x}\"\n");
    assert_eq!(escaped.len(), 1, "{escaped:?}");
    let kept = |last: &str| {
        errors(&format!(
            "def f(n: usize) -> usize:\n    a: str = \"\"\n    b: str = \"\"\n    \
             for i in range(n):\n        b = a\n        a = f\"{{i}}\"\n    return len({last})\n"
        ))
    };
    assert_eq!(kept("a"), [""; 0]);
    let kept = kept("b");
    assert_eq!(
        kept.len(),
        1,
        "this is the text of the turn before: {kept:?}"
    );
}
