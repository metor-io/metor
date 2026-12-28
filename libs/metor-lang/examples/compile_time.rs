//! Prints how long compiling takes, cold and after an edit.
//!
//! `cargo run --release -p metor-lang --example compile_time`
//! `--features native` adds machine code.

use std::time::{Duration, Instant};

use metor_lang::Compiler;

const RUNS: usize = 200;

/// The median time `f` takes after `setup`.
fn median<T>(runs: usize, mut setup: impl FnMut() -> T, mut f: impl FnMut(&mut T)) -> Duration {
    let mut times: Vec<_> = (0..runs)
        .map(|_| {
            let mut input = setup();
            let start = Instant::now();
            f(&mut input);
            start.elapsed()
        })
        .collect();
    times.sort();
    times[runs / 2]
}

fn load(files: &[(&str, &str)]) -> Compiler {
    let mut compiler = Compiler::default();
    for (name, text) in files {
        compiler.set_file(name, *text);
    }
    compiler
}

fn compile(compiler: &Compiler, name: &str) -> usize {
    compiler.compile(name).expect("no errors").wasm.len()
}

/// Reports a cold compile of the last file, then one after `from` becomes `to`
/// in it.
fn report(label: &str, runs: usize, files: &[(&str, &str)], from: &str, to: &str) {
    let (name, text) = files[files.len() - 1];
    let edited = text.replacen(from, to, 1);
    assert_ne!(edited, text);
    let cold = median(
        runs,
        || (),
        |()| {
            compile(&load(files), name);
        },
    );
    let compiled = || {
        let compiler = load(files);
        compile(&compiler, name);
        compiler
    };
    let edit = median(runs, compiled, |compiler| {
        compiler.set_file(name, &*edited);
        compile(compiler, name);
    });
    let lines: usize = files.iter().map(|(_, text)| text.lines().count()).sum();
    let bytes = compile(&load(files), name);
    println!(
        "{label:<24} {lines:>6} lines {bytes:>7} bytes  cold {:>9.3} ms  edit {:>9.3} ms",
        cold.as_secs_f64() * 1e3,
        edit.as_secs_f64() * 1e3,
    );
    #[cfg(feature = "native")]
    native(files, name, runs.min(20));
}

/// Reports how much longer machine code takes, once the project is checked.
#[cfg(feature = "native")]
fn native(files: &[(&str, &str)], name: &str, runs: usize) {
    for level in ["unoptimized", "proven", "optimized"] {
        let machine = metor_lang::Machine::host(level == "optimized");
        if level == "proven" && !cfg!(feature = "verify") {
            continue;
        }
        let checked = || {
            let compiler = load(files);
            compile(&compiler, name);
            compiler
        };
        let time = median(runs, checked, |compiler| {
            #[cfg(feature = "verify")]
            if level == "proven" {
                let proven = compiler.compile_proven(name, &machine);
                proven.expect("LLVM compiles it");
                return;
            }
            let object = compiler.compile_native(name, &machine);
            object.expect("LLVM compiles it");
        });
        println!(
            "    native, {level:<12} {:>9.3} ms",
            time.as_secs_f64() * 1e3
        );
    }
}

fn main() {
    let sample = |name: &str| {
        let path = format!("{}/docs/samples/{name}.py", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).expect("the sample exists")
    };
    let contracts = sample("contracts");
    let small = "def f(x: f64) -> f64:\n    return x * 2.0\n";
    report("two lines", RUNS, &[("small", small)], "2.0", "3.0");
    let files = [("contracts", &*contracts), ("mode", &*sample("mode"))];
    report(
        "mode.py",
        RUNS,
        &files,
        "mode=mode)",
        "mode=mode, timestamp=Timestamp(0))",
    );
    let files = [
        ("contracts", &*contracts),
        ("detumble", &*sample("detumble")),
    ];
    report("detumble.py", RUNS, &files, "1e-18", "1e-17");

    let start = Instant::now();
    compile(
        &load(&[("f", "def f(a: Mat3) -> Mat3:\n    return a @ a\n")]),
        "f",
    );
    println!(
        "the first use of nox     {:>43.3} ms",
        start.elapsed().as_secs_f64() * 1e3
    );
    let files = [("contracts", &*contracts), ("kalman", &*sample("kalman"))];
    report("kalman.py", RUNS, &files, "0.5", "0.25");

    let files = [("ubx", &*sample("ubx"))];
    report("ubx.py", RUNS, &files, "Discard(junk)", "Discard(junk + 0)");

    let mut large = String::new();
    for i in 0..1000 {
        large += &format!(
            "def step{i}(x: f64, n: i32) -> f64:\n    v = vec3(x, {i}.0, 1.0)\n    total = 0.0\n    \
             k: i32 = 0\n    while k < n:\n        if v[0] > total:\n            total += dot(v, v)\n        \
             k += 1\n    return total\n\n"
        );
    }
    report(
        "1,000 functions",
        20,
        &[("large", &large)],
        "500.0",
        "501.0",
    );
}
