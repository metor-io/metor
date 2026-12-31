//! What an edit makes the compiler redo.

use std::sync::{Arc, Mutex};

use salsa::{Database, EventKind};

use crate::Compiler;
use crate::compiler::Db;
use crate::db::{Project, items};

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
fn callers_do_not_depend_on_a_body() {
    let mut watched = Watched::new(&[("lib", LIB), ("test", TEST)]);
    watched.compile();
    watched
        .compiler
        .set_file("lib", LIB.replace("x * K", "K * x"));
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
    // Only `helper` uses it.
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
