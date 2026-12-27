//! Bytes and text.

mod common;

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
