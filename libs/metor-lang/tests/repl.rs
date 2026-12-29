//! What the prompt answers.
#![cfg(feature = "repl")]

use metor_lang::repl::{Reply, Session, is_incomplete};

/// Enters each, and returns what the last one answers.
fn last(entries: &[&str]) -> Reply {
    let mut session = Session::default();
    let replies = entries.iter().map(|entry| session.enter(entry));
    replies.last().expect("an entry")
}

fn value(entries: &[&str]) -> String {
    let shown = last(entries).result.expect("no error");
    shown.expect("a value")
}

const TYPES: &str = "from dataclasses import dataclass
from enum import Enum
class Mode(Enum):
    OFF = 0
    ON = 300
@dataclass
class Point:
    at: Vec3
    mode: Mode = Mode.ON
@dataclass
class Tick:
    n: u8
def pick(n: i32) -> Point | Tick | None:
    if n == 0:
        return None
    return Tick(7) if n == 1 else Point([1.0, 2.0, 3.0])
def both() -> tuple[Tick, f32]:
    return Tick(1), 0.5
";

#[test]
fn values_of_every_type_are_shown() {
    for (entry, shown) in [
        ("1 + 2", "3 : i64"),
        ("-2 * 1.5", "-3.0 : f64"),
        ("i8(-3)", "-3 : i8"),
        ("f32(0.1)", "0.1 : f32"),
        ("1.0 < 2.0", "True : bool"),
        ("\"naïve\"[:4]", "\"naï\" : str"),
        (
            "s: FrameStr[Literal[8]] = \"SAFE\"\ns",
            "\"SAFE\" : FrameStr[Literal[8]]",
        ),
        ("Mode.ON", "Mode.ON : Mode"),
        ("vec3(1.0, 2.0, 3.0) * 2.0", "[2.0, 4.0, 6.0] : Vec3"),
        (
            "Point([0.5] * 3)",
            "Point(at=[0.5, 0.5, 0.5], mode=Mode.ON) : Point",
        ),
        ("pick(0)", "None : Point | Tick | None"),
        ("pick(1)", "Tick(n=7) : Point | Tick | None"),
        (
            "pick(2)",
            "Point(at=[1.0, 2.0, 3.0], mode=Mode.ON) : Point | Tick | None",
        ),
        ("both()", "(Tick(n=1), 0.5) : tuple[Tick, f32]"),
        (
            "xs: FixedList[Tick, Literal[4]] = [Tick(1), Tick(2)]\nxs",
            "[Tick(n=1), Tick(n=2)] : FixedList[Tick, Literal[4]]",
        ),
        (
            "xs: FixedList[Tick, Literal[4]] = [Tick(1), Tick(2)]\nxs[1:]",
            "[Tick(n=2)] : Slice[Tick]",
        ),
        (
            "m: Array[i32, Literal[2], Literal[2]] = [[1, 2], [3, 4]]\nm",
            "[[1, 2],\n [3, 4]] : Array[i32, Literal[2], Literal[2]]",
        ),
        (
            "a: Array[u8, Literal[1000]] = [1] * 1000\na",
            &format!(
                "[{}... 900 more] : Array[u8, Literal[1000]]",
                "1, ".repeat(100)
            ),
        ),
    ] {
        assert_eq!(value(&[TYPES, entry]), shown, "{entry}");
    }
    assert_eq!(
        last(&["def f() -> None:\n    pass", "f()"]).result,
        Ok(None)
    );
}

#[test]
fn entries_build_on_each_other() {
    let list = "xs: FixedList[i32, Literal[4]] = [1]";
    assert_eq!(
        value(&[list, "xs.append(2)", "xs[0] = 5", "xs"]),
        "[5, 2] : FixedList[i32, Literal[4]]"
    );
    let moved = last(&[list, "ys = xs", "xs"]).result;
    let moved = moved.expect_err("it moved");
    assert!(
        moved.starts_with("  xs\n  ^ `xs` was moved to `ys`"),
        "{moved}"
    );
    // A constant is seen by functions, and both can be replaced.
    let f = "def f() -> i32:\n    return MOST * 2";
    let entries = ["MOST: i32 = 5", f, "MOST: i32 = 6", "f()"];
    assert_eq!(value(&entries), "12 : i32");
    let imports = [
        "from math import sin",
        "from math import sin, cos",
        "cos(0.0)",
    ];
    assert_eq!(value(&imports), "1.0 : f64");
}

#[test]
fn what_fails_is_not_kept() {
    let mut session = Session::default();
    assert_eq!(session.enter("x: i32 = 1").result, Ok(None));
    let deep = "while True:\n    x = x + 1\n";
    for (entry, message) in [
        ("x = 2.5", "expected `i32`, found `f64`"),
        ("x = 5\nx // (x - x)", "trapped: "),
        (deep, "stopped: this takes too long"),
        (
            "return 4",
            "  return 4\n  ^ there is no function to return from",
        ),
        ("x = = 2", "  x = = 2\n      ^ "),
        ("import math", "import"),
    ] {
        let error = session.enter(entry).result.expect_err(entry);
        assert!(error.contains(message), "{entry}: {error}");
        let x = session.enter("x").result;
        assert_eq!(x, Ok(Some("1 : i32".into())), "{entry}");
    }
    assert_eq!(session.enter("x += 1").result, Ok(None));
    assert_eq!(session.source(), "x: i32 = 1\nx += 1");
}

#[test]
fn undo_and_reset_forget() {
    let mut session = Session::default();
    let _ = session.enter("x: i32 = 1");
    let _ = session.enter("x = 2");
    assert!(session.undo());
    assert_eq!(session.source(), "x: i32 = 1");
    session.reset();
    assert!(!session.undo());
    assert!(session.enter("x").result.is_err());
}

/// Even though those before it run again.
#[test]
fn only_the_new_entry_logs() {
    let f = "def f(n: i32) -> i32:\n    log.info(\"ran\", n=n, on=n > 1, who=\"f\")\n    return n";
    let reply = last(&[f, "a = f(1)", "log.warn(\"no\")", "a + f(2)"]);
    assert_eq!(reply.logs, ["info: ran n=2 on=True who=f"]);
    assert_eq!(reply.result, Ok(Some("3 : i32".into())));
    let trap = last(&["log.info(\"before\")\nx: i32 = 0\n1 // x"]);
    assert_eq!(trap.logs, ["info: before"]);
    assert!(trap.result.is_err());
}

#[test]
fn files_can_be_imported() {
    let path = std::env::temp_dir().join(format!("repl_{}.py", std::process::id()));
    let name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .expect("a name");
    let write = |n: i32| std::fs::write(&path, format!("def f() -> i32:\n    return {n}\n"));
    write(1).expect("writes");
    let mut session = Session::default();
    session.add_file(path.clone());
    assert_eq!(session.check(), Ok(()));
    let first = session.enter(&format!("from {name} import f\nf()")).result;
    write(2).expect("writes");
    let second = session.enter("f()").result;
    std::fs::remove_file(&path).expect("it exists");
    assert_eq!(first, Ok(Some("1 : i32".into())));
    assert_eq!(second, Ok(Some("2 : i32".into())));
}

#[test]
fn blocks_wait_for_an_empty_line() {
    for text in [
        "def f() -> None:",
        "def f() -> None:\n    pass",
        "@derive(Copy)",
        "x = f(1,",
        "if x:",
    ] {
        assert!(is_incomplete(text), "{text}");
        assert!(!is_incomplete(&format!("{text}\n")), "{text}");
    }
    for text in ["", "x", "x = 1", "x = = 2", "f(1,\n  2)"] {
        assert!(!is_incomplete(text), "{text}");
    }
}

#[test]
fn strings_keep_their_lines() {
    assert_eq!(value(&["\"\"\"a\n  b\"\"\""]), "\"a\\n  b\" : str");
    assert_eq!(value(&["s = \"\"\"a\n  b\"\"\"", "len(s)"]), "5 : usize");
    assert_eq!(value(&["len(\n  \"\"\"a\nb\"\"\"\n)"]), "3 : usize");
    let text = "n = 1\ns: FrameStr[Literal[8]] = f\"\"\"{n}\n {n}\"\"\"";
    assert_eq!(value(&[text, "len(s)"]), "4 : usize");
}
