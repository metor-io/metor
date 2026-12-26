//! Modules built from every system in a project.

use metor_lang::Compiler;
use metor_lang::manifest::{Manifest, SECTION, VERSION};

fn project(files: &[(&str, &str)]) -> Compiler {
    let mut compiler = Compiler::default();
    for (name, text) in files {
        compiler.set_file(name, *text);
    }
    compiler
}

const FRAMES: &str = "class Ping(Frame):\n    n: u32\n";

fn system(name: &str) -> String {
    format!(
        "from frames import Ping\n\ndef helper() -> u32:\n    return 1\n\n@system\n\
         def {name}(ctx: Ctx) -> Ping:\n    \"\"\"Says one.\n\n    Every cycle.\n    \"\"\"\n    \
         return Ping(n=helper())\n"
    )
}

#[test]
fn the_module_carries_its_manifest() {
    let compiler = project(&[
        ("b", &system("beta")),
        ("a", &system("alpha")),
        ("frames", FRAMES),
    ]);
    let module = compiler.compile_systems().expect("no errors");
    let engine = wasmi::Engine::default();
    let loaded = wasmi::Module::new(&engine, module.wasm).expect("a valid module");

    let mut sections = loaded.custom_sections();
    let section = sections.find(|section| section.name() == SECTION);
    let found: Manifest =
        serde_json::from_slice(section.expect("a manifest").data()).expect("it decodes");
    assert_eq!(&found, module.manifest);
    assert_eq!(found.version, VERSION);
    let systems: Vec<_> = found.systems.iter().map(|s| (&*s.name, &*s.doc)).collect();
    let doc = "Says one.\n\nEvery cycle.";
    assert_eq!(systems, [("alpha", doc), ("beta", doc)]);

    // Both files' `helper` is there, and neither is exported.
    let exports: Vec<_> = loaded.exports().map(|export| export.name()).collect();
    assert_eq!(
        exports,
        [
            "alpha.params",
            "alpha.step",
            "beta.params",
            "beta.step",
            "heap_base"
        ]
    );
    let imports: Vec<_> = loaded.imports().map(|import| import.name()).collect();
    assert_eq!(imports, ["memory"]);
}

#[test]
fn two_systems_cannot_share_a_name() {
    let compiler = project(&[
        ("a", &system("twice")),
        ("b", &system("twice")),
        ("frames", FRAMES),
    ]);
    let errors = compiler.compile_systems().expect_err("a repeated name");
    let errors: Vec<_> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(errors, ["b.py:7:5: `a` already has a system named `twice`"]);
}

#[test]
fn any_error_refuses_the_whole_project() {
    let compiler = project(&[
        ("a", "def f() -> i32:\n    return 1.5\n"),
        ("b", &system("fine")),
        ("frames", FRAMES),
    ]);
    let errors = compiler.compile_systems().expect_err("a type error");
    assert_eq!(
        (errors.len(), &*errors[0].file, errors[0].line),
        (1, "a", 2)
    );
}
