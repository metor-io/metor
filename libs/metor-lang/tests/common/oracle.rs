//! Asks CPython what a program does. See `oracle.py`.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

pub struct Program<'a> {
    pub source: &'a str,
    pub name: &'a str,
    /// The arguments of each call.
    pub calls: Vec<Value>,
}

/// What each call of each program returns, or `None` if it traps.
///
/// It needs Python 3.12 or later, as `python3` or what `METOR_PYTHON` names.
/// Going without would hide what only this can find, so it panics then.
pub fn run(programs: &[Program<'_>]) -> Vec<Vec<Option<Value>>> {
    let parts = programs.chunks(programs.len().div_ceil(8).max(1));
    std::thread::scope(|scope| {
        let parts: Vec<_> = parts.map(|part| scope.spawn(|| run_part(part))).collect();
        let parts = parts.into_iter();
        parts
            .flat_map(|part| part.join().expect("CPython runs it"))
            .collect()
    })
}

fn run_part(programs: &[Program<'_>]) -> Vec<Vec<Option<Value>>> {
    let asked = programs.iter().map(
        |program| json!({"source": program.source, "name": program.name, "calls": program.calls}),
    );
    let answers = python(include_str!("oracle.py"), &Value::Array(asked.collect()));
    let answers: Vec<Vec<Value>> = serde_json::from_slice(&answers).expect("JSON");
    assert_eq!(answers.len(), programs.len());
    let answers = answers.into_iter().zip(programs);
    let read = |(answers, program): (Vec<Value>, &Program<'_>)| {
        let read = |mut answer: Value| {
            if let Some(why) = answer["error"].as_str() {
                panic!("the oracle cannot run this: {why}\n{}", program.source);
            }
            (answer.get("trap").is_none()).then(|| answer["ok"].take())
        };
        answers.into_iter().map(read).collect()
    };
    answers.map(read).collect()
}

/// Formats each number, given as a type, its bits, and a format.
pub fn format(asked: &[(&str, u64, &str)]) -> Vec<String> {
    let answers = python(include_str!("format.py"), &json!(asked));
    let answers: Vec<String> = serde_json::from_slice(&answers).expect("JSON");
    assert_eq!(answers.len(), asked.len());
    answers
}

/// Works out `a // b` or `a % b` on `f64`s. Everything is bits, because reading
/// a float from JSON can change its last digits.
#[allow(dead_code, reason = "not every test asks")]
pub fn divide(asked: &[(&str, u64, u64)]) -> Vec<u64> {
    let script = "
import json, struct, sys
read = lambda bits: struct.unpack('d', struct.pack('Q', bits))[0]
divide = lambda op, a, b: a // b if op == '//' else a % b
results = [divide(op, read(a), read(b)) for op, a, b in json.load(sys.stdin)]
json.dump([struct.unpack('Q', struct.pack('d', x))[0] for x in results], sys.stdout)
";
    let answers: Vec<u64> = serde_json::from_slice(&python(script, &json!(asked))).expect("JSON");
    assert_eq!(answers.len(), asked.len());
    answers
}

/// Gives `asked` to a script, and returns what it prints.
fn python(script: &str, asked: &Value) -> Vec<u8> {
    let asked = asked.to_string();
    let python = std::env::var("METOR_PYTHON").unwrap_or_else(|_| "python3".into());
    let mut child = Command::new(&python)
        .args(["-I", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|why| panic!("`{python}` does not run: {why}"));
    let mut input = child.stdin.take().expect("it is piped");
    // It reads everything before it writes anything.
    input.write_all(asked.as_bytes()).expect("CPython reads");
    drop(input);
    let output = child.wait_with_output().expect("CPython ends");
    assert!(output.status.success(), "the oracle failed");
    output.stdout
}
