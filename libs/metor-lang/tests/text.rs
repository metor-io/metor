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
