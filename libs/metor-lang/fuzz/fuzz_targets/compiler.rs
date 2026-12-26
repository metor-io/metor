//! Any text is refused with errors, or compiles to a valid module. An edit
//! gives what a new compiler would.

#![no_main]

use std::cell::RefCell;

use libfuzzer_sys::{Corpus, fuzz_target};
use metor_lang::Compiler;

thread_local! {
    /// Kept between inputs, as an editor keeps one between edits.
    static KEPT: RefCell<Compiler> = RefCell::default();
}

fuzz_target!(|text: &str| -> Corpus {
    let mut compiler = Compiler::default();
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
