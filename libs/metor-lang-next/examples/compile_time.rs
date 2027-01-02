//! Prints how long compiling takes, cold and after an edit, here and in
//! metor-lang.
//!
//! `cargo run --release -p metor-lang-next --example compile_time`

use std::fmt::Write;
use std::hint::black_box;
use std::time::{Duration, Instant};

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

/// Reports a cold compile of `text`, then one after `from` becomes `to` in it.
macro_rules! report {
    ($label:expr, $compiler:ty, $compile:expr, $runs:expr, $text:expr, $from:expr, $to:expr) => {{
        let edited = $text.replacen($from, $to, 1);
        assert_ne!(edited, $text);
        let load = || {
            let mut compiler = <$compiler>::default();
            compiler.set_file("test", $text);
            compiler
        };
        let cold = median(
            $runs,
            || (),
            |()| {
                black_box($compile(&load()));
            },
        );
        let compiled = || {
            let compiler = load();
            $compile(&compiler);
            compiler
        };
        let edit = median($runs, compiled, |compiler| {
            compiler.set_file("test", &*edited);
            black_box($compile(compiler));
        });
        println!(
            "{:<16} {:>6} lines {:>7} bytes  cold {:>8.3} ms  edit {:>8.3} ms",
            $label,
            $text.lines().count(),
            $compile(&load()),
            cold.as_secs_f64() * 1e3,
            edit.as_secs_f64() * 1e3,
        );
    }};
}

fn main() {
    let small = "@export\ndef f(x: f64) -> f64:\n    return x * 2.0\n";
    let mut large = String::new();
    for i in 0..1000 {
        let _ = write!(
            large,
            "@export\ndef step{i}(x: f64, n: i32) -> f64:\n    total = 0.0\n    k: i32 = 0\n    \
             while k < n:\n        if x > total:\n            total += x * {i}.0 + 1.0\n        \
             k += 1\n    return total\n\n"
        );
    }
    let new =
        |compiler: &metor_lang_next::Compiler| compiler.compile().expect("no errors").wasm.len();
    let old =
        |compiler: &metor_lang::Compiler| compiler.compile("test").expect("no errors").wasm.len();
    let edits = [
        (small, 500, "2.0", "3.0"),
        (&large, 40, "500.0", "501.0"),
        // This moves all that comes after it, which is nearly everything.
        (&large, 40, "x * 0.0", "x * 10.0"),
    ];
    for (text, runs, from, to) in edits {
        println!("`{from}` to `{to}`");
        report!(
            "metor-lang-next",
            metor_lang_next::Compiler,
            new,
            runs,
            text,
            from,
            to
        );
        report!(
            "metor-lang",
            metor_lang::Compiler,
            old,
            runs,
            text,
            from,
            to
        );
    }
}
