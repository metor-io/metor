//! What an edit makes the compiler redo.

use std::sync::{Arc, Mutex};

use salsa::{Database, EventKind};

use crate::Compiler;
use crate::compiler::Db;

/// A compiler that records which queries run.
struct Watched {
    compiler: Compiler,
    ran: Arc<Mutex<Vec<String>>>,
}

impl Watched {
    fn new(files: &[(&str, &str)]) -> Watched {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let log = ran.clone();
        let storage = salsa::Storage::new(Some(Box::new(move |event: salsa::Event| {
            if let EventKind::WillExecute { database_key } = event.kind {
                let query = format!("{database_key:?}");
                let name = query.split('(').next().unwrap_or_default().to_string();
                log.lock().expect("not poisoned").push(name);
            }
        })));
        let mut compiler = Compiler::from_db(Db { storage });
        for (name, text) in files {
            compiler.set_file(name, *text);
        }
        Watched { compiler, ran }
    }

    /// Compiles `test`, returning the queries that ran, sorted.
    fn compile(&self) -> Vec<String> {
        self.ran.lock().expect("not poisoned").clear();
        self.compiler.db.attach(|_| {
            let errors = self.compiler.compile("test").err();
            assert_eq!(errors, None);
        });
        let mut ran = std::mem::take(&mut *self.ran.lock().expect("not poisoned"));
        ran.sort();
        ran
    }
}

const LIB: &str = "
K: f64 = 2.0

def helper(x: f64) -> f64:
    return x * K
";
const TEST: &str = "
from lib import helper

@export
def a(x: f64) -> f64:
    return helper(x) + 1.0

@export
def b(x: f64) -> f64:
    return x - 1.0
";

#[test]
fn nothing_reruns_without_a_change() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    assert!(!watched.compile().is_empty());
    assert_eq!(watched.compile(), [""; 0]);
    watched.compiler.set_file("test", TEST);
    assert_eq!(watched.compile(), [""; 0]);
}

#[test]
fn moving_a_definition_only_reparses_and_links() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    watched.compile();
    watched
        .compiler
        .set_file("test", format!("# A comment.\n{TEST}"));
    let ran = watched.compile();
    // It links again because the manifest says which line each function is on.
    assert!(
        !ran.iter()
            .any(|q| ["lower", "code", "signature"].contains(&&**q)),
        "{ran:?}"
    );
}

#[test]
fn editing_a_body_recompiles_only_it() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    watched.compile();
    watched
        .compiler
        .set_file("lib", LIB.replace("x * K", "K * x"));
    let ran = watched.compile();
    // `fault` runs for it and for what calls it.
    assert_eq!(ran, ["code", "fault", "fault", "items", "link", "lower"]);
}

#[test]
fn editing_a_method_recompiles_only_it() {
    let class = "
class C:
    n: i32

    def __init__(self) -> None:
        self.n = 1

    def next(self: mut[Self]) -> i32:
        self.n += 1
        return self.n

    def peek(self) -> i32:
        return self.n

@export
def f() -> i32:
    c = C()
    return c.next() + c.peek()
";
    let mut watched = Watched::new(&[("test", class)]);
    watched.compile();
    watched
        .compiler
        .set_file("test", class.replace("+= 1", "+= 2"));
    let ran = watched.compile();
    let count = |name: &str| ran.iter().filter(|query| *query == name).count();
    assert_eq!(
        (count("lower"), count("code"), count("class")),
        (1, 1, 0),
        "{ran:?}"
    );
}

#[test]
fn editing_a_constant_recompiles_its_readers() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    watched.compile();
    watched.compiler.set_file("lib", LIB.replace("2.0", "3.0"));
    let ran = watched.compile();
    assert_eq!(
        ran.iter().filter(|query| *query == "lower").count(),
        1,
        "{ran:?}"
    );
}

#[test]
fn editing_a_generic_body_recompiles_only_its_versions() {
    let source = "
def total[N: int](v: Array[f64, N]) -> f64:
    return v[0] + 1.0
@export
def f(v: Vec3, q: Array[f64, Literal[4]]) -> f64:
    return total(v) + total(q)
";
    let mut watched = Watched::new(&[("test", source)]);
    watched.compile();
    watched
        .compiler
        .set_file("test", source.replace("+ 1.0", "+ 2.0"));
    let ran = watched.compile();
    let count = |name: &str| ran.iter().filter(|query| *query == name).count();
    // As it is written, then for each size.
    assert_eq!((count("lower"), count("code")), (3, 2), "{ran:?}");
}

#[test]
fn the_prelude_has_no_errors() {
    let compiler = Compiler::default();
    let prelude = crate::db::Project::get(&compiler.db).prelude(&compiler.db);
    assert_eq!(compiler.check_file(prelude), []);
}

/// The names ty sees have the heads the compiler does.
#[test]
fn the_stubs_repeat_the_prelude() {
    let squeeze = |text: &str| -> String { text.split_whitespace().collect() };
    let stubs = squeeze(include_str!("../docs/typeshed/stdlib/builtins.pyi"));
    let prelude = include_str!("prelude.py");
    for alias in prelude.lines().filter(|line| line.starts_with("type ")) {
        assert!(stubs.contains(&squeeze(alias)), "{alias}");
    }
    let heads = prelude.split("\ndef ").skip(1);
    let public: Vec<_> = heads.filter(|def| !def.starts_with('_')).collect();
    assert_eq!(public.len(), 8);
    for def in public {
        let (args, returns) = def.split_once(" -> ").expect("a result");
        let (returns, _) = returns.split_once(":").expect("a body");
        let head = squeeze(&format!("def {args} -> {returns}: ..."));
        assert!(stubs.contains(&head), "{head}");
    }
}

/// What the interpreter and the prover may take for granted about parameters.
#[test]
fn parameters_say_what_is_lent() {
    use crate::mir::Borrow;
    let source = "
from dataclasses import dataclass

@dataclass
class Box:
    n: i32
    m: f64

def f(a: i32, b: Box, c: mut[Box], d: own[Box], e: Slice[i32], g: i32 | None) -> Box:
    return Box(a, 1.0)
";
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    let errors = compiler.check();
    assert!(errors.is_empty(), "{errors:?}");
    let db = &compiler.db;
    let file = crate::db::Project::get(db).files(db)[0];
    let def = crate::db::defs(db, file)
        .iter()
        .find(|def| def.name(db) == "f")
        .expect("it is there");
    let lowered = crate::lower::lower(db, crate::db::Instance::plain(db, *def));
    assert_eq!(
        lowered.function.borrows,
        [
            Borrow::Out(16),
            Borrow::None,
            Borrow::Shared(16),
            Borrow::Exclusive(16),
            Borrow::Owned(16),
            Borrow::View(4),
            Borrow::None,
            Borrow::Shared(4),
        ]
    );
}
