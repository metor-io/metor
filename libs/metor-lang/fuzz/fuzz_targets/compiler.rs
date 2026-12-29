//! Any text is refused with errors, or compiles to a valid module. An edit
//! gives what a new compiler would.

#![no_main]

use std::cell::RefCell;

use libfuzzer_sys::{Corpus, fuzz_target};
use metor_lang::Compiler;

/// Exports each function that can be, because only what is exported is compiled
/// to code.
fn exported(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut marked = false;
    for line in text.split_inclusive('\n') {
        let name = line.strip_prefix("def ").and_then(|rest| rest.split('(').next());
        if name.is_some_and(|name| !name.contains('[')) && !marked {
            out.push_str("@export\n");
        }
        marked = line.starts_with('@');
        out.push_str(line);
    }
    out
}

fn compiler() -> Compiler {
    let mut compiler = Compiler::default();
    let module = include_str!("../../../metor-fsw-3/src/wasm/lang/fsw.py");
    compiler.set_file("metor.fsw", module);
    compiler.set_file(metor_lang::NODES.0, metor_lang::NODES.1);
    compiler
}

thread_local! {
    /// Kept between inputs, as an editor keeps one between edits.
    static KEPT: RefCell<Compiler> = RefCell::new(compiler());
}

fuzz_target!(|text: &str| -> Corpus {
    let text = &*exported(text);
    let mut compiler = compiler();
    compiler.set_file("test", text);
    let fresh = compiler.compile("test");
    if let Err(errors) = &fresh {
        for error in errors {
            assert!(
                !error.message.contains("the compiler has a bug"),
                "{error}"
            );
        }
    }
    if let Ok(module) = &fresh {
        wasmparser::validate(module.wasm).expect("the module is valid");
    }
    KEPT.with_borrow_mut(|kept| {
        kept.set_file("test", text);
        let fresh = fresh.map(|module| module.wasm);
        let edited = kept.compile("test").map(|module| module.wasm);
        assert!(fresh == edited, "an edit gives something else");
    });
    Corpus::Keep
});
