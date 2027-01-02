//! The Rust module that calls machine code. `metor-lang-example` compiles and uses one.

use metor_lang_next::{Compiler, NativeError};

const HEAD: &str = "from typing import Literal

class Mode(Enum):
    Off = 0
    On = 1

@dataclass
class Plain:
    x: f64

@dataclass
class View:
    xs: Slice[f64]

@dataclass
class Of[M: Mode]:
    x: f64

@dataclass
class One[T]:
    x: T

@dataclass
class Two[T]:
    either: One[T] | Plain

";

fn rust(source: &str, existing: &[(&str, &str)]) -> Result<String, NativeError> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", format!("{HEAD}{source}"));
    let existing = existing
        .iter()
        .map(|(name, path)| ((*name).into(), (*path).into()));
    compiler.rust_module(&existing.collect::<Vec<_>>())
}

#[test]
fn what_rust_cannot_have_is_an_error() {
    for (param, message) in [
        (
            "ref[View]",
            "Rust cannot have a class with a `Slice` in it yet",
        ),
        (
            "Slice[Slice[f64]]",
            "Rust cannot have a class with a `Slice` in it yet",
        ),
        (
            "ref[Of[Literal[Mode.On]]]",
            "Rust cannot have the enum `M` as a parameter of `Of`",
        ),
        (
            "ref[Two[f64]]",
            "Rust cannot have `One[T] | Plain`, as a generic class has it",
        ),
    ] {
        let source = format!("@export\ndef f(x: {param}) -> None:\n    pass\n");
        let Err(NativeError::Source(errors)) = rust(&source, &[]) else {
            panic!("`{param}` is fine");
        };
        let found = errors.iter().map(|e| (&*e.message, e.line as usize));
        let line = HEAD.lines().count() + 2;
        assert_eq!(found.collect::<Vec<_>>(), [(message, line)]);
    }
}

#[test]
fn an_existing_type_has_to_be_used() {
    let source = "@export\ndef f(x: ref[Plain]) -> None:\n    pass\n";
    let text = rust(source, &[("test.Plain", "crate::Mine")]).expect("nothing is wrong");
    assert!(text.contains("x: &crate::Mine"), "{text}");
    assert!(!text.contains("struct"), "{text}");
    let unused = rust(source, &[("test.Mode", "crate::Mode")]);
    assert_eq!(unused, Err(NativeError::Unused("test.Mode".into())));
}

#[test]
fn a_generic_class_is_written_once() {
    let f = "@export\ndef f(x: ref[One[f64]]) -> None:\n    pass\n";
    let text = rust(
        &format!("{f}{}", f.replace("def f", "def g").replace("f64", "i8")),
        &[],
    );
    let text = text.expect("nothing is wrong");
    assert_eq!(text.matches("pub struct One<T>").count(), 1, "{text}");
    for (ty, size) in [("f64", 8), ("i8", 1)] {
        let check = format!("size_of::<super::test::One<{ty}>>() == {size}");
        assert_eq!(text.matches(&check).count(), 1, "{text}");
    }
}
