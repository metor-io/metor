//! Random programs that change numbers and classes through `mut` and `borrow`.
//!
//! Each is written in two ways: with plain variables, and with every variable as
//! an array of one, whose element is what changes. Both have to be refused at the
//! same lines or not at all, and do the same in WASM and in the interpreter. The
//! second also has to do what it does as metor-lang compiles it.
//!
//! `METOR_PROGRAMS` sets how many there are, and `METOR_SEED` where they start.

mod common;

use std::fmt::Write;

use common::{Host, Random, number, without};
use metor_lang_next::Compiler;
use metor_lang_next::verify::{self, Stop};
use wasmi::Val;

/// In these, `<x>` is the value of a variable, and `<&x>` is the variable, which
/// is a `<:T>`. Only metor-lang needs the `own[..]`.
const HEAD: &str = "from dataclasses import dataclass

@dataclass
class Box:
    n: i32
    small: u8

def grow(n: mut<:i32>, by: i32) -> i32:
    <n> += by
    return <n> * 2

def twice(n: mut<:i32>) -> i32:
    return grow(<&n>, <n>) - grow(<&n>, 1)

def renew(b: mut<:Box>, n: i32) -> i32:
    <b> = Box(<b>.n + n, <b>.small)
    <b>.n += 1
    return n

def swap[T](a: mut<:T>, b: mut<:T>) -> i32:
    old = copy(<a>)
    <a> = copy(<b>)
    <b> = old
    return 6

def replace[T](to: mut<:T>, new: own[T]) -> T:
    old = copy(<to>)
    <to> = new
    return old

def either[T](a: mut<:T>, b: mut<:T>, first: bool) -> mut<:T>:
    if first:
        return <&a>
    return <&b>

def sum(a: i32, b: i32) -> i32:
    return a * 3 + b

";

/// How a program is written.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    Plain,
    Arrays,
}

fn write(text: &str, form: Form) -> String {
    let mut out = String::new();
    let mut parts = text.split('<');
    out += parts.next().unwrap_or_default();
    for part in parts {
        // `a < b` has a space after it.
        let Some((name, rest)) = part.split_once('>').filter(|_| !part.starts_with(' ')) else {
            out += "<";
            out += part;
            continue;
        };
        out += &match (name.split_at(1), form) {
            (("&", name), _) => name.to_string(),
            ((":", ty), Form::Plain) => format!("[{ty}]"),
            ((":", ty), Form::Arrays) => format!("[Array[{ty}, Literal[1]]]"),
            (_, Form::Plain) => name.to_string(),
            (_, Form::Arrays) => format!("{name}[0]"),
        };
        out += rest;
    }
    out
}

struct Writer {
    random: Random,
    form: Form,
    text: String,
    vars: Vec<(String, &'static str)>,
    names: usize,
}

impl Writer {
    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }

    fn var(&mut self, ty: &str) -> String {
        let all: Vec<_> = self.vars.iter().filter(|(_, of)| *of == ty).collect();
        all[self.random.below(all.len())].0.clone()
    }

    /// Two variables, which mostly differ.
    fn two(&mut self, ty: &str) -> [String; 2] {
        let first = self.var(ty);
        let mut second = self.var(ty);
        for _ in 0..4 {
            if first == second {
                second = self.var(ty);
            }
        }
        [first, second]
    }

    fn expr(&mut self, ty: &str, depth: usize) -> String {
        let d = depth.saturating_sub(1);
        if depth > 0 && ty != "bool" && self.random.chance(20) {
            let var = self.var(ty);
            return format!("replace(<&{var}>, {})", self.expr(ty, d));
        }
        match (ty, self.random.below(if depth == 0 { 3 } else { 12 })) {
            ("bool", _) => {
                let op = self.random.of(&["< ", ">= ", "== "]);
                format!("{} {op}{}", self.expr("i32", d), self.expr("i32", d))
            }
            ("Box", 0..4) => format!("copy(<{}>)", self.var(ty)),
            ("Box", _) => format!("Box({}, {})", self.expr("i32", d), self.random.below(256)),
            (_, 0) => self.random.below(9).to_string(),
            (_, 1) => format!("<{}>.n", self.var("Box")),
            (_, 2 | 3) => format!("<{}>", self.var(ty)),
            (_, 4 | 5) => format!("grow(<&{}>, {})", self.var(ty), self.expr(ty, d)),
            (_, 6) => format!("twice(<&{}>)", self.var(ty)),
            (_, 7) => format!("renew(<&{}>, {})", self.var("Box"), self.expr(ty, d)),
            (_, 8) => {
                let of = self.random.of(&["i32", "Box"]);
                let [a, b] = self.two(of);
                format!("swap(<&{a}>, <&{b}>)")
            }
            (_, 9) => format!("sum({}, {})", self.expr(ty, d), self.expr(ty, d)),
            (_, 10) => {
                let (a, test, b) = (self.expr(ty, d), self.expr("bool", d), self.expr(ty, d));
                format!("({a} if {test} else {b})")
            }
            _ => {
                let op = self.random.of(&["+", "-", "*"]);
                format!("({} {op} {})", self.expr(ty, d), self.expr(ty, d))
            }
        }
    }

    fn line(&mut self, indent: usize, text: &str) {
        let text = write(text, self.form);
        let _ = writeln!(self.text, "{:1$}{text}", "", indent * 4);
    }

    fn block(&mut self, indent: usize) {
        let known = self.vars.len();
        for _ in 0..=self.random.below(4) {
            self.stmt(indent);
        }
        self.vars.truncate(known);
    }

    fn stmt(&mut self, indent: usize) {
        let ty = self.random.of(&["i32", "i32", "Box"]);
        match self.random.below(12) {
            0 if indent < 4 => {
                let test = self.expr("bool", 2);
                self.line(indent, &format!("if {test}:"));
                self.block(indent + 1);
                self.line(indent, "else:");
                self.block(indent + 1);
            }
            1 if indent < 4 => {
                let (name, count) = (self.name(), self.random.below(4));
                self.line(indent, &format!("for {name} in range({count}):"));
                self.block(indent + 1);
            }
            2 | 3 => {
                let (name, var) = (self.name(), self.var(ty));
                self.line(indent, &format!("{name} = borrow(<&{var}>)"));
                self.vars.push((name, ty));
            }
            4 => {
                let (name, [a, b]) = (self.name(), self.two(ty));
                let test = self.expr("bool", 1);
                let line = format!("{name} = borrow(either(<&{a}>, <&{b}>, {test}))");
                self.line(indent, &line);
                self.vars.push((name, ty));
            }
            5 => {
                let (name, value) = (self.name(), self.expr(ty, 2));
                match self.form {
                    Form::Plain => self.line(indent, &format!("{name}: {ty} = {value}")),
                    Form::Arrays => {
                        let line = format!("{name}: Array[{ty}, Literal[1]] = [{value}]");
                        self.line(indent, &line);
                    }
                }
                self.vars.push((name, ty));
            }
            6 => {
                let (a, b) = (self.var("i32"), self.var("i32"));
                self.line(indent, &format!("<{a}>, <{b}> = <{b}>, <{a}>"));
            }
            7 => {
                let (var, value) = (self.var("i32"), self.expr("i32", 2));
                let op = self.random.of(&["+", "-", "*"]);
                self.line(indent, &format!("<{var}> {op}= {value}"));
            }
            8 => {
                let value = self.expr("i32", 3);
                self.line(indent, &value);
            }
            _ => {
                let (var, value) = (self.var(ty), self.expr(ty, 3));
                self.line(indent, &format!("<{var}> = {value}"));
            }
        }
    }
}

fn program(seed: u64, form: Form) -> String {
    let mut writer = Writer {
        random: Random(seed),
        form,
        text: write(HEAD, form),
        vars: vec![
            ("a".into(), "i32"),
            ("b".into(), "Box"),
            ("c".into(), "i32"),
            ("d".into(), "Box"),
        ],
        names: 0,
    };
    let passed = match form {
        Form::Plain => "c: i32",
        Form::Arrays => "all_c: Array[i32, Literal[1]]",
    };
    let head = format!("def inner(a: mut<:i32>, b: mut<:Box>, {passed}, d: mut<:Box>) -> i32:");
    writer.line(0, &head);
    // The function's own copy of an array could only change as a whole.
    writer.line(
        1,
        match form {
            Form::Plain => "pass",
            Form::Arrays => "c = all_c",
        },
    );
    for _ in 0..6 {
        writer.stmt(1);
    }
    writer.vars.truncate(4);
    writer.line(
        1,
        "return <a> * 3 + <b>.n * 5 + <c> * 7 + <d>.n + i32(<d>.small)",
    );
    writer.line(0, "\n@export\ndef test(n: i32) -> i32:");
    let values = [
        ("a", "i32", "n"),
        ("b", "Box", "Box(n, 3)"),
        ("c", "i32", "n + 1"),
    ];
    for (name, ty, value) in values.into_iter().chain([("d", "Box", "Box(4, 250)")]) {
        writer.line(
            1,
            &match form {
                Form::Plain => format!("{name}: {ty} = {value}"),
                Form::Arrays => format!("{name}: Array[{ty}, Literal[1]] = [{value}]"),
            },
        );
    }
    writer.line(1, "r = inner(<&a>, <&b>, <&c>, <&d>)");
    writer.line(
        1,
        "return r * 31 + <a> * 11 + <b>.n * 13 + <c> * 17 + <d>.n",
    );
    writer.text
}

/// What the module gives for some arguments.
fn run(wasm: &[u8]) -> Vec<Option<i32>> {
    let results = [0, 3, -6].into_iter().map(|n| {
        let result = Host::new(wasm, Some(20_000_000)).call("test", &[Val::I32(n)]);
        result.ok().flatten().and_then(|value| value.i32())
    });
    results.collect()
}

#[test]
fn a_variable_changes_as_an_element_does() {
    let start = number("METOR_SEED", 0);
    let (mut correct, mut wrong, mut old_too) = (0, 0, 0);
    for seed in start..start + number("METOR_PROGRAMS", 1_000) {
        let sources = [Form::Plain, Form::Arrays].map(|form| program(seed, form));
        let mut compilers = [Compiler::default(), Compiler::default()];
        let mut found = Vec::new();
        for (compiler, source) in compilers.iter_mut().zip(&sources) {
            compiler.set_file(
                "test",
                without(source, "own").replace("borrow(", "borrow_mut("),
            );
            let errors = compiler.check();
            let errors = errors
                .iter()
                .map(|e| (e.line, e.message.replace("[0]", "")));
            found.push(errors.collect::<Vec<_>>());
        }
        assert_eq!(found[0], found[1], "seed {seed}\n{}", sources[0]);
        if !found[0].is_empty() {
            wrong += 1;
            continue;
        }
        correct += 1;
        let results = compilers.each_ref().map(|compiler| {
            let module = compiler.compile().expect("nothing is wrong");
            let result = run(&module.wasm);
            for (n, result) in [0_i32, 3, -6].into_iter().zip(&result) {
                match verify::call(compiler, "test", &[u64::from(n as u32)], 200_000) {
                    Ok(value) => {
                        assert_eq!(value.map(|value| value as i32), *result, "seed {seed}")
                    }
                    Err(Stop::Limit) => {}
                    Err(Stop::Trap) => panic!("nothing divides: seed {seed}\n{}", sources[0]),
                }
            }
            result
        });
        assert_eq!(results[0], results[1], "seed {seed}\n{}", sources[0]);
        let mut old = metor_lang::Compiler::default();
        old.set_file("test", &sources[1]);
        if let Ok(old) = old.compile("test") {
            old_too += 1;
            assert_eq!(run(old.wasm), results[1], "seed {seed}\n{}", sources[1]);
        }
    }
    println!("{correct} correct, {wrong} wrong, {old_too} in metor-lang too");
    // Or this would show little.
    assert!(
        correct > wrong / 20,
        "{correct} are correct, and {wrong} are not"
    );
}
