//! What `Compiler::returned` says about a function.

use metor_lang::Compiler;
use metor_lang::manifest::Type;

/// The type of `value`, given a few parameters, as the source writes it.
fn type_of(value: &str) -> Option<String> {
    let mut compiler = Compiler::default();
    compiler.set_file(
        "m",
        format!(
            "from math import sqrt\n\n@export\n\
             def f(x: f64, v: Vec3, m: Array[f64, Literal[2], Literal[3]], at: Timestamp) -> None:\n    \
             return ({value})\n"
        ),
    );
    compiler.returned("m", "f").map(|found| found.name)
}

#[test]
fn an_expression_has_a_type_without_being_asked_for_one() {
    for (value, ty) in [
        ("x * 2", "f64"),
        ("x > 2", "bool"),
        ("1", "i64"),
        ("len(v)", "usize"),
        ("v * 2.0", "Vec3"),
        ("m @ v", "Array[f64, Literal[2]]"),
        ("[x, sqrt(x)]", "Array[f64, Literal[2]]"),
        ("Quat.identity()", "Quat"),
        ("at - at", "Duration"),
    ] {
        assert_eq!(type_of(value).as_deref(), Some(ty), "{value}");
    }
}

#[test]
fn what_is_wrong_has_no_type() {
    assert_eq!(type_of("missing"), None);
    assert_eq!(type_of("x + v[0:2]"), None);
}

#[test]
fn only_plain_functions_have_one() {
    let mut compiler = Compiler::default();
    compiler.set_file(
        "m",
        "def two() -> i32:\n    n = 2.0\n    return n\n\ndef nothing() -> None:\n    pass\n",
    );
    // What it returns, not what it says.
    let two = compiler.returned("m", "two").expect("it has a type");
    assert_eq!(two.ty, Type::Scalar("f64".into()));
    assert_eq!(compiler.returned("m", "nothing").unwrap().ty, Type::None);
    assert_eq!(compiler.returned("m", "three"), None);
    assert_eq!(compiler.returned("other", "two"), None);
}

#[test]
fn it_follows_an_edit() {
    let mut compiler = Compiler::default();
    for (value, ty) in [
        ("1.0", "f64"),
        ("True", "bool"),
        ("oops", ""),
        ("2.0", "f64"),
    ] {
        compiler.set_file("m", format!("def f() -> None:\n    return {value}\n"));
        let found = compiler.returned("m", "f").map(|found| found.name);
        assert_eq!(found.unwrap_or_default(), ty, "{value}");
    }
}
