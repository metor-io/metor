//! What an edit makes the compiler redo.

use std::sync::{Arc, Mutex};

use salsa::{Database, EventKind};

use crate::Compiler;
use crate::compiler::Db;
use crate::db::{Project, items};
use crate::inline::inlined;
use crate::types::Instance;
use crate::wasm::frame_size;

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
            let errors = self.compiler.compile().err();
            assert_eq!(errors, None);
        });
        let mut ran = std::mem::take(&mut *self.ran.lock().expect("not poisoned"));
        ran.sort();
        ran
    }
}

/// How many times the query `name` ran.
fn count(ran: &[String], name: &str) -> usize {
    ran.iter().filter(|query| *query == name).count()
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
fn an_edit_recompiles_only_what_it_moves() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    watched.compile();
    // `b` moves, but `a` is before it and `helper` is in another file.
    let edited = TEST.replace("helper(x) + 1.0", "helper(x) + 10.0");
    watched.compiler.set_file("test", edited);
    let ran = watched.compile();
    assert_eq!(
        (count(&ran, "items"), count(&ran, "body")),
        (1, 2),
        "{ran:?}"
    );
    // Nothing that `b` does is different.
    let edited = TEST.replace("x - 1.0", "x - 2.0");
    watched.compiler.set_file("test", TEST);
    watched.compile();
    watched.compiler.set_file("test", edited);
    let ran = watched.compile();
    assert_eq!(
        (count(&ran, "body"), count(&ran, "code")),
        (1, 1),
        "{ran:?}"
    );
}

#[test]
fn editing_a_constant_recompiles_its_readers() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    watched.compile();
    watched.compiler.set_file("lib", LIB.replace("2.0", "3.0"));
    let ran = watched.compile();
    // Only `helper` uses it, which is in place in `a`.
    assert_eq!(
        (count(&ran, "body"), count(&ran, "code")),
        (1, 1),
        "{ran:?}"
    );
}

/// Only what is used of the prelude is checked elsewhere, and only its types.
#[test]
fn the_prelude_has_no_errors() {
    let compiler = Compiler::default();
    let prelude = Project::get(&compiler.db).prelude(&compiler.db);
    assert_eq!(items(&compiler.db, prelude).errors, []);
    assert_eq!(compiler.file_errors(prelude).collect::<Vec<_>>(), []);
}

/// ty sees the public functions and methods of the prelude as the compiler does.
#[test]
fn the_stubs_repeat_the_prelude() {
    let stubs = include_str!("../typeshed/stdlib/builtins.pyi");
    let stubs = stubs.replace(", metaclass=_ProtocolMeta", "");
    let is_public = |line: &&str| {
        let name = line.trim_start().strip_prefix("def ");
        let is_operator = line.contains("__") && !line.contains("__init__(");
        line.starts_with("class ")
            || name.is_some_and(|name| !name.starts_with("_") || !is_operator)
    };
    let prelude = include_str!("prelude.py").lines();
    let heads: Vec<_> = prelude
        .filter(is_public)
        // ty has a size for each dimension of an array.
        .filter(|line| !line.starts_with("def _") && !line.starts_with("class Array["))
        .collect();
    assert_eq!(heads.len(), 25);
    for head in heads {
        // Those without a docstring have a `...` after them.
        assert!(stubs.lines().any(|line| line.starts_with(head)), "{head}");
    }
}

/// The names of what `name` in the module `test` calls once small functions are
/// in place, and the size of its frame.
fn compiled(source: &str, name: &str) -> (Vec<String>, u32) {
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    assert_eq!(compiler.check(), []);
    let db = &compiler.db;
    let file = Project::find(db, "test").expect("it is set");
    let defs = &items(db, file).defs;
    let def = defs.iter().find(|def| *def.name(db) == *name);
    let instance = Instance::new(db, *def.expect("it is there"), Vec::new());
    let function = inlined(db, instance).as_ref().expect("nothing is wrong");
    let calls = function.calls.iter().map(|call| call.callee.show(db));
    (calls.collect(), frame_size(function))
}

const CALLS: &str = "
@derive(Copy)
@dataclass
class V:
    x: f64
    y: f64

def add(a: ref[V], b: ref[V]) -> V:
    out = V(a.x + b.x, a.y + b.y)
    return out

def adds(a: ref[V], b: ref[V]) -> V:
    return add(add(a, b), add(b, a))

def fall(n: i32) -> i32:
    return 0 if n == 0 else fall(n - 1)

def around(n: i32) -> i32:
    return fall(n)

def early(n: i32) -> i32:
    if n < 0:
        return 0
    return n

def short() -> f64:
    v = V(1.0, 2.0)
    v = add(v, v)
    v = adds(v, v)
    return max(v.x, v.y)

def long() -> f64:
    v = V(1.0, 2.0)
    v = add(v, v)
    v = adds(v, v)
    v = add(v, v)
    v = adds(v, v)
    v = add(v, v)
    v = adds(v, v)
    return max(v.x, v.y)

def stays(n: i32) -> i32:
    return around(n) + early(n)
";

#[test]
fn only_small_functions_are_put_in_place() {
    assert_eq!(compiled(CALLS, "short").0, [""; 0]);
    assert_eq!(compiled(CALLS, "stays").0, ["around", "early"]);
    assert_eq!(compiled(CALLS, "fall").0, ["fall"]);
}

#[test]
fn what_is_put_in_place_shares_locals() {
    // Each result still has a place of its own, of 16 bytes.
    let (short, long) = (compiled(CALLS, "short").1, compiled(CALLS, "long").1);
    assert_eq!(long - short, 4 * 16);
}

#[test]
fn a_long_chain_of_small_functions_compiles() {
    let mut source = String::from("def step0(x: f64) -> f64:\n    return x\n");
    for i in 1..5000 {
        let last = i - 1;
        source += &format!("def step{i}(x: f64) -> f64:\n    return step{last}(x)\n");
    }
    source += "@export\ndef f(x: f64) -> f64:\n    return step4999(x)\n";
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    assert_eq!(compiler.compile().err(), None);
}

/// A caller has a small body in it, so only a large one can change on its own.
#[test]
fn callers_depend_on_small_bodies_only() {
    let test = TEST.replace("x - 1.0", "helper(x) - 1.0");
    let steps = "    y = y * 1.5 + x\n".repeat(30);
    let large = format!("    y = x * K\n{steps}    return y\n");
    let large = LIB.replace("    return x * K\n", &large);
    for (lib, recompiled) in [(LIB, 2), (&*large, 1)] {
        let mut watched = Watched::new(&[("lib", lib), ("test", &test)]);
        watched.compile();
        let edited = lib.replace("x * K", "K * x");
        watched.compiler.set_file("lib", edited);
        let ran = watched.compile();
        let counts = (count(&ran, "body"), count(&ran, "code"));
        assert_eq!(counts, (1, recompiled), "{ran:?}");
    }
}
