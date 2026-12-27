//! What is offered while code is typed.

#![cfg(feature = "compiler")]

use metor_lang::Compiler;
use metor_lang::complete::{self, Item, Kind};

/// What is offered at `¦` in `code`.
fn items(code: &str) -> Vec<Item> {
    let cursor = code.find('¦').expect("a cursor");
    let text = code.replacen('¦', "", 1);
    let Some(marked) = complete::mark(&text, cursor) else {
        return Vec::new();
    };
    let mut compiler = Compiler::default();
    compiler.set_file("test", marked);
    compiler.complete("test")
}

fn names(code: &str) -> Vec<String> {
    items(code).into_iter().map(|item| item.name).collect()
}

fn find(code: &str, name: &str) -> Item {
    let items = items(code);
    let found = items.iter().find(|item| item.name == name).cloned();
    found.unwrap_or_else(|| panic!("no `{name}` in {code}: {items:?}"))
}

const HEAD: &str = "
class Mode(Enum):
    IDLE = 0
    SAFE = 1

class Rate(Frame):
    omega: Vec3
    mode: Mode

class Inner:
    depth: f32

    @mut
    def sink(self, by: f32) -> None:
        self.depth += by

class Held(State):
    inner: Inner = Inner(depth=0.0)
    count: i32 = 0

LIMIT = 3.0

def twice(x: f64, *, gain: f64 = 2.0) -> f64:
    return x * gain

";

fn system(body: &str) -> String {
    let body = body.replace('\n', "\n    ");
    format!(
        "{HEAD}@system\ndef run(ctx: Mut[Ctx[Held]], *, rate: Rate, last: Rate | None = None) -> None:\n    {body}\n\ndef after(x: f64) -> f64:\n    return x\n"
    )
}

#[test]
fn a_dot_offers_what_the_type_has() {
    for (body, expected) in [
        ("x = rate.¦", vec!["timestamp", "omega", "mode"]),
        ("x = rate.om¦", vec!["timestamp", "omega", "mode"]),
        ("ctx.¦", vec!["now", "state"]),
        ("ctx.state.¦", vec!["inner", "count"]),
        ("ctx.state.inner.¦", vec!["depth", "sink"]),
        (
            "held = copy(ctx.state.inner)\nheld.¦",
            vec!["depth", "sink"],
        ),
        ("if rate.mode == Mode.¦", vec!["IDLE", "SAFE"]),
        (
            "if last is not None and last.¦",
            vec!["timestamp", "omega", "mode"],
        ),
        ("log.¦", vec!["debug", "info", "warn", "error"]),
        ("m = eye()\nx: Mat3 = eye()\nn = x.¦", vec!["rows", "cols"]),
        ("y = norm(rate.¦", vec!["timestamp", "omega", "mode"]),
        (
            "y = undefined(1.0, rate.¦)",
            vec!["timestamp", "omega", "mode"],
        ),
        ("x = rate.omega.¦", vec![]),
        ("x = 1.¦", vec![]),
        ("log.info(\"rate.¦\")", vec![]),
        ("# rate.¦", vec![]),
    ] {
        assert_eq!(names(&system(body)), expected, "{body}");
    }
}

#[test]
fn a_name_offers_what_is_in_scope_with_its_type() {
    let code = system("speed = norm(rate.omega)\nif speed > LIMIT:\n    x = sp¦\nlater = 1.0");
    assert_eq!(find(&code, "speed").detail, "f64");
    assert_eq!(find(&code, "rate").detail, "Rate");
    assert_eq!(find(&code, "ctx").kind, Kind::Variable);
    assert_eq!(find(&code, "LIMIT").kind, Kind::Constant);
    let twice = find(&code, "twice").signature.unwrap().to_string();
    assert_eq!(twice, "(x: f64, gain: f64 = 2.0) -> f64");
    let norm = find(&code, "norm").signature.unwrap().to_string();
    assert_eq!(norm, "(v: Tensor[T, N]) -> T");
    let names = names(&code);
    for hidden in ["later", "x", "sink", "object", "system", "return", "_Log"] {
        assert!(!names.iter().any(|name| name == hidden), "{hidden}");
    }
    assert!(names.iter().any(|name| name == "not"));
    assert_eq!(find(&system("ret¦"), "return").kind, Kind::Keyword);
}

#[test]
fn a_call_offers_its_arguments() {
    let gain = find(&system("y = twice(1.0, ¦"), "gain");
    assert_eq!((gain.kind, &*gain.detail), (Kind::Argument, "f64 = 2.0"));
    assert_eq!(find(&system("r = Inner(¦)"), "depth").kind, Kind::Argument);
    assert_eq!(find(&system("ctx.state.inner.sink(¦)"), "by").detail, "f32");
    let left = |code: &str| -> Vec<String> {
        let items = items(&system(code)).into_iter();
        let arguments = items.filter(|item| item.kind == Kind::Argument);
        arguments.map(|item| item.name).collect()
    };
    assert_eq!(left("y = twice(¦)"), ["x", "gain"]);
    assert_eq!(left("y = twice(1.0, ¦)"), ["gain"]);
    assert_eq!(left("y = twice(gain=1.0, ¦)"), ["x"]);
    assert_eq!(find(&system("¦"), "run").kind, Kind::System);
    let given = items(&system("y = twice(1.0, gain=¦)"));
    assert!(given.iter().all(|item| item.kind != Kind::Argument));
}

#[test]
fn a_call_has_a_signature() {
    for (body, expected) in [
        ("y = twice(1.0, gain=2¦", "(x: f64, gain: f64 = 2.0) -> f64"),
        ("ctx.state.inner.sink(1.0¦)", "(by: f32)"),
        ("log.info(\"a, b¦", "(message: str, **fields: object)"),
        ("r = Rate(¦)", "(omega: Vec3, mode: Mode) -> Rate"),
        ("y = sqrt(norm(rate.omega¦))", "(v: Tensor[T, N]) -> T"),
    ] {
        let code = system(body);
        let cursor = code.find('¦').unwrap();
        let text = code.replacen('¦', "", 1);
        let call = complete::call_at(&text, cursor).unwrap();
        let mut compiler = Compiler::default();
        compiler.set_file("test", complete::mark(&text, call.start).unwrap());
        let signature = compiler.signature_at("test").map(|it| it.to_string());
        assert_eq!(signature.as_deref(), Some(expected), "{body}");
    }
}

#[test]
fn types_and_decorators_have_their_own_names() {
    let types = names(&format!("{HEAD}def f(x: ¦"));
    for name in ["Mode", "Rate", "f64", "Vec3", "Slice", "Literal"] {
        assert!(types.iter().any(|ty| ty == name), "{name}: {types:?}");
    }
    assert!(!types.iter().any(|ty| ty == "twice" || ty == "sqrt"));
    let decorators = names(&format!("{HEAD}@¦\ndef f() -> None:\n    pass\n"));
    assert!(
        decorators.iter().any(|name| name == "system"),
        "{decorators:?}"
    );
    assert!(!decorators.iter().any(|name| name == "Mode"));
}

#[test]
fn nothing_is_offered_for_a_new_name() {
    for code in ["def ¦", "def f(¦", "class ¦", "for ¦", "x = 1¦"] {
        assert_eq!(names(&format!("{HEAD}{code}")), [] as [&str; 0], "{code}");
    }
}

#[test]
fn unfinished_code_is_finished() {
    for code in [
        "for x in ra¦",
        "while ra¦",
        "x = [ra¦",
        "x = twice(ra¦\ny = 2.0",
        "if ra¦\n    y = 1.0",
        "if True:\n    x = (1.0 + ra¦",
        "return ra¦",
        "elapsed = 1.0 if ra¦",
    ] {
        let names = names(&system(code));
        assert!(names.iter().any(|name| name == "rate"), "{code}");
    }
}

#[test]
fn the_call_around_the_cursor() {
    let call = |code: &str| {
        let cursor = code.find('¦').unwrap();
        let call = complete::call_at(&code.replacen('¦', "", 1), cursor)?;
        Some((code[call.callee].to_string(), call.index, call.keyword))
    };
    let at = |name: &str, index, keyword: Option<&str>| {
        Some((name.to_string(), index, keyword.map(str::to_string)))
    };
    assert_eq!(call("f(¦"), at("f", 0, None));
    assert_eq!(call("f(1, g(2), [3, 4¦"), at("f", 2, None));
    assert_eq!(
        call("x.append(\"a, b\", n=¦)"),
        at("x.append", 1, Some("n"))
    );
    assert_eq!(call("f(a == ¦"), at("f", 0, None));
    assert_eq!(call("f(1)¦"), None);
    assert_eq!(call("def f(¦"), None);
    assert_eq!(call("(1, ¦"), None);
}
