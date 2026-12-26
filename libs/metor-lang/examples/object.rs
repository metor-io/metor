//! Compiles the given `.py` files' systems to an object file:
//! `cargo run --features native --example object -- TRIPLE OUT.o FILE.py...`

use std::path::Path;

use metor_lang::{Compiler, Machine};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [triple, out, files @ ..] = &args[..] else {
        panic!("usage: object TRIPLE OUT.o FILE.py...");
    };
    let mut compiler = Compiler::default();
    for file in files {
        let name = Path::new(file).file_stem().expect("a file");
        let text = std::fs::read_to_string(file).expect("a readable file");
        compiler.set_file(&name.to_string_lossy(), text);
    }
    let machine = Machine {
        triple: triple.clone(),
        optimize: true,
    };
    match compiler.compile_systems_native(&machine) {
        Ok(object) => std::fs::write(out, object.bytes).expect("writes"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
