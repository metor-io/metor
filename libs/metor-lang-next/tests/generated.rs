//! Random programs, each of which has to do the same in WASM, in the
//! interpreter, and as metor-lang compiles it. Many have mistakes, which both
//! compilers have to describe in the same words.
//!
//! `METOR_PROGRAMS` sets how many there are, and `METOR_SEED` where they start.

mod common;

use std::fmt::Write;

use common::{Host, Random, canonical, from_bits, number, save, to_bits};
use metor_lang::manifest::Type;
use metor_lang_next::Compiler;
use metor_lang_next::manifest::{self, Location, Manifest};
use metor_lang_next::verify::{self, Stop};

const STEPS: u32 = 20_000;
/// Enough that WASM never stops before the interpreter does.
const FUEL: u64 = 20_000_000;

const TYPES: [&str; 11] = [
    "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "f32", "f64", "bool",
];
const EDGES: [u64; 14] = [
    0,
    1,
    2,
    7,
    0x7f,
    0x80,
    0xffff_ffff_ffff_ff80,
    0x7fff_ffff,
    0xffff_ffff_8000_0000,
    0x7fff_ffff_ffff_ffff,
    0x8000_0000_0000_0000,
    u64::MAX,
    0x3ff8_0000_0000_0000,
    0x7ff0_0000_0000_0000,
];

struct Function {
    name: String,
    params: Vec<(String, &'static str, bool)>,
    returns: &'static str,
}

struct Generator {
    random: Random,
    /// How many of 1,000 choices are mistakes.
    mistakes: usize,
    consts: Vec<(String, &'static str)>,
    functions: Vec<Function>,
    vars: Vec<(String, &'static str)>,
    params: usize,
    returns: &'static str,
    names: usize,
    loops: usize,
    text: String,
}

impl Generator {
    fn wrong(&mut self) -> bool {
        self.random.below(1000) < self.mistakes
    }

    fn ty(&mut self) -> &'static str {
        // The rarer a type is, the less there is to do with it.
        if self.random.chance(50) {
            self.random.of(&["i32", "f64", "bool"])
        } else {
            self.random.of(&TYPES)
        }
    }

    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }

    fn literal(&mut self, ty: &str) -> String {
        let n = self.random.below(12);
        match ty {
            "bool" => self.random.of(&["True", "False"]).into(),
            "f32" | "f64" => match n {
                0..3 => format!("{n}"),
                3 => "1e300".into(),
                4 => "0.1".into(),
                _ => format!("{n}.25"),
            },
            _ if n == 11 && self.random.chance(20) => self
                .random
                .of(&["127", "128", "255", "300", "70000", "5000000000", "2.5"])
                .into(),
            _ if ty.starts_with('i') && n > 8 => format!("-{n}"),
            _ => format!("{n}"),
        }
    }

    fn var(&mut self, ty: &str) -> Option<String> {
        let of_type = self
            .vars
            .iter()
            .chain(&self.consts)
            .filter(|var| var.1 == ty);
        let all: Vec<_> = of_type.map(|var| var.0.clone()).collect();
        (!all.is_empty()).then(|| all[self.random.below(all.len())].clone())
    }

    /// Something that is not known before it runs, if there can be.
    fn varying(&mut self, ty: &str) -> String {
        let float = ty.starts_with('f');
        let mut all = Vec::new();
        for (name, from) in &self.vars {
            if *from == ty {
                all.extend([name.clone(), name.clone(), name.clone()]);
            } else if ty != "bool" && !(float && *from == "bool") {
                all.push(format!("{ty}({name})"));
            }
        }
        if all.is_empty() || self.wrong() {
            return self.literal(ty);
        }
        all.swap_remove(self.random.below(all.len()))
    }

    fn call(&mut self, ty: Option<&str>, depth: usize) -> Option<String> {
        let fits = |f: &&Function| ty.is_none_or(|ty| f.returns == ty);
        let all: Vec<_> = self.functions.iter().filter(fits).collect();
        if all.is_empty() {
            return None;
        }
        let function = all[self.random.below(all.len())];
        let (name, params) = (function.name.clone(), function.params.clone());
        let mut positional = Vec::new();
        let mut named = Vec::new();
        for (param, ty, has_default) in params {
            if (has_default && self.random.chance(50)) || self.wrong() {
                continue;
            }
            let value = self.expr(ty, depth);
            if !named.is_empty() || positional.len() > 1 || self.random.chance(20) || has_default {
                named.push(format!("{param}={value}"));
            } else {
                positional.push(value);
            }
        }
        // What is named runs in the order that it is written.
        if named.len() > 1 && self.random.chance(50) {
            named.reverse();
        }
        positional.extend(named);
        Some(format!("{name}({})", positional.join(", ")))
    }

    fn expr(&mut self, mut ty: &'static str, depth: usize) -> String {
        if self.wrong() {
            ty = self.ty();
        }
        if self.wrong() {
            return self
                .random
                .of(&["missing", "f0", "i32", "-True", "~1.5", "(1 / 2)"])
                .into();
        }
        if depth == 0 || self.random.chance(20) || (self.vars.is_empty() && !self.wrong()) {
            let var = if self.random.chance(75) {
                self.var(ty)
            } else {
                None
            };
            return var.unwrap_or_else(|| self.literal(ty));
        }
        let d = depth - 1;
        if self.random.chance(12)
            && let Some(call) = self.call(Some(ty), d)
        {
            return call;
        }
        if self.random.chance(8) {
            let (a, test, b) = (self.expr(ty, d), self.expr("bool", d), self.expr(ty, d));
            return format!("({a} if {test} else {b})");
        }
        match ty {
            "bool" => match self.random.below(8) {
                0 => format!("(not {})", self.expr("bool", d)),
                1 => format!("({} and {})", self.expr("bool", d), self.expr("bool", d)),
                2 => format!("({} or {})", self.expr("bool", d), self.expr("bool", d)),
                3 => format!("({} ^ {})", self.expr("bool", d), self.expr("bool", d)),
                n => {
                    let of = self.ty();
                    let all: &[_] = match of {
                        "bool" => &["==", "!="],
                        _ => &["==", "!=", "<", "<=", ">", ">="],
                    };
                    let mut text = format!("({}", self.expr(of, d));
                    let _ = write!(text, " {} {}", self.random.of(all), self.expr(of, d));
                    // metor-lang is stricter with the rest of a chain.
                    for _ in 0..if n == 4 { 1 + self.random.below(2) } else { 0 } {
                        let _ = write!(text, " {} {}", self.random.of(all), self.expr(of, 0));
                    }
                    text + ")"
                }
            },
            "f32" | "f64" => match self.random.below(6) {
                0 => format!("(-{})", self.expr(ty, d)),
                1 => self.convert(ty),
                _ => {
                    let op = self.random.of(&["+", "-", "*", "/"]);
                    format!("({} {op} {})", self.expr(ty, d), self.expr(ty, d))
                }
            },
            _ => match self.random.below(12) {
                0 if ty.starts_with('i') => format!("(-{})", self.expr(ty, d)),
                0 | 1 => format!("(~{})", self.expr(ty, d)),
                2 | 3 => self.convert(ty),
                4 => {
                    let op = self.random.of(&["<<", ">>"]);
                    let by = match self.random.chance(50) {
                        true => self.random.of(&["1", "3", "7"]).into(),
                        false => {
                            let by = self.random.of(&TYPES[..8]);
                            self.varying(by)
                        }
                    };
                    // metor-lang does not tell more than a literal what it is.
                    format!("({} {op} {by})", self.varying(ty))
                }
                _ => {
                    let op = self.random.of(&["+", "-", "*", "//", "%", "&", "|", "^"]);
                    let (a, b) = match op {
                        "//" | "%" => (self.expr(ty, d), self.varying(ty)),
                        _ if self.random.chance(50) => (self.varying(ty), self.expr(ty, d)),
                        _ => (self.expr(ty, d), self.varying(ty)),
                    };
                    format!("({a} {op} {b})")
                }
            },
        }
    }

    fn convert(&mut self, ty: &str) -> String {
        let float = ty.starts_with('f');
        let from = self.random.of(if float { &TYPES[..10] } else { &TYPES });
        // A literal would have to fit.
        let value = match from != "bool" && self.random.chance(50) {
            true => format!("({} + {})", self.varying(from), self.varying(from)),
            false => self.varying(from),
        };
        format!("{ty}({value})")
    }

    fn line(&mut self, indent: usize, text: &str) {
        let _ = writeln!(self.text, "{:1$}{text}", "", indent * 4);
    }

    fn block(&mut self, indent: usize, size: usize) {
        // Python sees what a block sets after it, though it may not be set.
        let known = self.vars.len();
        for _ in 0..=self.random.below(size) {
            self.stmt(indent, size);
        }
        if !self.wrong() {
            self.vars.truncate(known);
        }
    }

    fn stmt(&mut self, indent: usize, size: usize) {
        let nested = indent < 4 && size > 1;
        match self.random.below(20) {
            0..4 if nested => {
                let test = self.expr("bool", 2);
                self.line(indent, &format!("if {test}:"));
                self.block(indent + 1, size - 1);
                if self.random.chance(50) {
                    self.line(indent, "else:");
                    self.block(indent + 1, size - 1);
                }
            }
            4..6 if nested => {
                let count = self.name();
                self.line(indent, &format!("{count}: i32 = 0"));
                let test = match self.random.chance(20) {
                    true => "True".into(),
                    false => format!(
                        "{count} < {} and {}",
                        self.random.below(9),
                        self.expr("bool", 1)
                    ),
                };
                self.line(indent, &format!("while {test}:"));
                self.line(indent + 1, &format!("{count} += 1"));
                if test == "True" {
                    self.line(indent + 1, &format!("if {count} > 5:"));
                    let end = self.random.of(&["break", "break", "return"]);
                    match end {
                        "return" => self.give(indent + 2),
                        _ => self.line(indent + 2, end),
                    }
                }
                self.loops += 1;
                self.block(indent + 1, size - 1);
                self.loops -= 1;
            }
            6 if self.loops > 0 || self.wrong() => {
                let end = self.random.of(&["break", "continue"]);
                self.line(indent, end);
            }
            7 if self.random.chance(40) => self.give(indent),
            8 => {
                if let Some(call) = self.call(None, 1) {
                    self.line(indent, &call);
                } else {
                    let ty = self.ty();
                    let value = self.expr(ty, 1);
                    self.line(indent, &value);
                }
            }
            9..14 if self.vars.len() > self.params => {
                let from = if self.wrong() { 0 } else { self.params };
                let at = from + self.random.below(self.vars.len() - from);
                let (name, ty) = self.vars[at].clone();
                let ops: &[_] = match ty {
                    "bool" => &["", "^"],
                    "f32" | "f64" => &["", "+", "-", "*", "/"],
                    _ => &["", "+", "-", "*", "//", "%", "&", "|", "^", "<<", ">>"],
                };
                let (op, value) = (self.random.of(ops), self.expr(ty, 3));
                self.line(indent, &format!("{name} {op}= {value}"));
            }
            _ => {
                let (name, ty) = (self.name(), self.ty());
                let value = self.expr(ty, 3);
                // Without its type, a literal has the default one.
                self.line(indent, &format!("{name}: {ty} = {value}"));
                if self.random.chance(50) {
                    let other = self.name();
                    self.line(indent, &format!("{other} = {name}"));
                    self.vars.push((other, ty));
                }
                self.vars.push((name, ty));
            }
        }
    }

    fn give(&mut self, indent: usize) {
        if self.returns == "None" {
            return self.line(indent, "return");
        }
        let value = self.expr(self.returns, 2);
        self.line(indent, &format!("return {value}"));
    }

    fn function(&mut self, i: usize) {
        let returns = if self.random.chance(10) {
            "None"
        } else {
            self.ty()
        };
        let name = format!("f{i}");
        self.vars.clear();
        // A host has to give every value, so only others have defaults.
        let exported = self.random.chance(60);
        let mut params = Vec::new();
        let mut head = Vec::new();
        for _ in 0..self.random.below(4) {
            let (param, ty) = (self.name(), self.ty());
            let default = !exported
                && (self.random.chance(30) || params.last().is_some_and(|p: &(_, _, bool)| p.2));
            head.push(match default {
                true => {
                    let value = self.expr(ty, 1);
                    format!("{param}: {ty} = {value}")
                }
                false => format!("{param}: {ty}"),
            });
            params.push((param, ty, default));
        }
        self.vars
            .extend(params.iter().map(|(name, ty, _)| (name.clone(), *ty)));
        self.params = params.len();
        self.returns = returns;
        if exported {
            self.line(0, "@export");
        }
        self.line(0, &format!("def {name}({}) -> {returns}:", head.join(", ")));
        for _ in 0..3 {
            self.stmt(1, 4);
        }
        if !self.wrong() {
            self.give(1);
        }
        self.functions.push(Function {
            name,
            params,
            returns,
        });
        self.vars.clear();
    }
}

fn program(seed: u64) -> String {
    let mut generator = Generator {
        random: Random(seed),
        mistakes: if seed.is_multiple_of(3) { 8 } else { 0 },
        consts: Vec::new(),
        functions: Vec::new(),
        vars: Vec::new(),
        params: 0,
        returns: "None",
        names: 0,
        loops: 0,
        text: String::new(),
    };
    for i in 0..generator.random.below(4) {
        let ty = generator.ty();
        let value = generator.expr(ty, 2);
        generator.line(0, &format!("C{i}: {ty} = {value}"));
        generator.consts.push((format!("C{i}"), ty));
    }
    for i in 0..4 {
        generator.function(i);
    }
    generator.text
}

#[test]
fn everything_agrees() {
    let start = number("METOR_SEED", 0);
    let (mut missing, mut correct, mut looser, mut wrong) = (0, 0, 0, 0);
    let (mut calls, mut traps, mut limits) = (0, 0, 0);
    for seed in start..start + number("METOR_PROGRAMS", 2_000) {
        let source = program(seed);
        let mut compiler = Compiler::default();
        compiler.set_file("test", &*source);
        let mut old = metor_lang::Compiler::default();
        old.set_file("test", &*source);

        let (found, expected) = (compiler.check(), old.check());
        let found: Vec<_> = found
            .iter()
            .map(|e| (e.line, format!("{}: {}", e.line, e.message)))
            .collect();
        // Here a function can assign to its parameters, though not something of
        // another type. It is a value as well.
        let expected: Vec<_> = expected
            .iter()
            .filter(|e| {
                let is_fine = e.message.ends_with("is a parameter; assign to a new name")
                    || e.message == "a function can only be called";
                !is_fine || found.iter().any(|(line, _)| *line == e.line)
            })
            .map(|e| (e.line, format!("{}: {}", e.line, e.message)))
            .collect();
        if found
            .iter()
            .any(|(_, error)| error.contains("not in metor-lang-next yet"))
        {
            missing += 1;
            continue;
        }
        // It refuses some programs that read a variable where nothing gets to.
        if expected
            .iter()
            .any(|(_, error)| error.contains("the compiler has a bug"))
        {
            assert!(found.is_empty(), "seed {seed}\n{found:#?}\n{source}");
            missing += 1;
            continue;
        }
        // What uses a constant says nothing if that is wrong already.
        let count = source.lines().filter(|line| line.starts_with('C')).count();
        let in_constant = |errors: &[(u32, String)]| errors.iter().any(|e| e.0 as usize <= count);
        if in_constant(&found) && in_constant(&expected) {
            wrong += 1;
            continue;
        }
        let lines = (mistakes(&found, &expected), mistakes(&expected, &found));
        // Here a variable without an annotation can get its type from how it is
        // used later. So such a program can have fewer mistakes, or another one.
        // So can the literals in `(8 if c else 6) < x`.
        let has_open_literal = |line: u32| {
            let line = source.lines().nth(line as usize - 1);
            line.is_some_and(|line| line.contains(" if ") && line.contains(" else "))
        };
        let is_same = lines.0 == lines.1
            || expected.iter().any(|(line, error)| {
                // Those in `(1 / 0) / 7.25` and `1 / (1 if c else 2) > 0.5` are
                // floats here.
                let divides = error.contains("`/` is for floats")
                    && (divides_literals(&source, *line) || has_open_literal(*line));
                divides
                    || is_about_types(error)
                        && (has_open_variable(&source) || has_open_literal(*line))
            });
        assert!(
            is_same,
            "seed {seed}\n{found:#?}\nand metor-lang\n{expected:#?}\n{source}"
        );
        if !found.is_empty() {
            wrong += 1;
            continue;
        }
        save(&source);
        let module = compiler.compile().expect("nothing is wrong");
        #[cfg(feature = "native")]
        let natives = common::native::Native::both(&compiler);
        let old = old.compile("test").ok();
        if let Some(old) = &old {
            correct += 1;
            assert!(
                is_same_manifest(&module.manifest, old.manifest),
                "seed {seed}\n{:#?}\n{:#?}\n{source}",
                module.manifest,
                old.manifest
            );
        } else {
            looser += 1;
        }

        let mut random = Random(!seed);
        let ty = |id| &*module.manifest.ty(id).name;
        for function in &module.manifest.functions {
            let returns = function.returns.map_or("", ty);
            for _ in 0..4 {
                let types: Vec<_> = function.params.iter().map(|param| ty(param.ty)).collect();
                let args: Vec<_> = types.iter().map(|ty| argument(&mut random, ty)).collect();
                let values: Vec<_> = types
                    .iter()
                    .zip(&args)
                    .map(|(ty, bits)| from_bits(ty, *bits))
                    .collect();
                let returned = |result: Option<u64>| result.map(|bits| canonical(returns, bits));
                let run = |wasm: &[u8]| {
                    let result = Host::new(wasm, Some(FUEL)).call(&function.name, &values);
                    result.map(|value| value.map(|value| to_bits(returns, &value)))
                };
                let context = || format!("seed {seed}, {}{args:x?}\n{source}", function.name);
                calls += 1;
                let result = verify::call(&compiler, &function.name, &args, STEPS);
                #[cfg(feature = "native")]
                for native in natives.iter().filter(|_| result != Err(Stop::Limit)) {
                    let found = native.scalar(&function.name, &args).map(returned).ok();
                    assert_eq!(found, result.ok().map(returned), "{}", context());
                }
                match result {
                    Ok(result) => {
                        assert_eq!(run(&module.wasm), Ok(returned(result)), "{}", context());
                        if let Some(old) = &old {
                            let old = run(old.wasm);
                            assert_eq!(old, Ok(returned(result)), "metor-lang: {}", context());
                        }
                    }
                    Err(Stop::Trap) => {
                        traps += 1;
                        let trap = Err(Some(wasmi::TrapCode::IntegerDivisionByZero));
                        assert_eq!(run(&module.wasm), trap, "{}", context());
                        if let Some(old) = &old {
                            assert_eq!(run(old.wasm), trap, "metor-lang: {}", context());
                        }
                    }
                    Err(Stop::Limit) => limits += 1,
                }
            }
        }
    }
    println!(
        "{correct} correct, {looser} that only this one takes, {wrong} wrong, {missing} that one lacks, {calls} calls, {traps} traps, {limits} too long"
    );
    // Or this would show little.
    assert!(correct + looser > wrong + missing && calls > 4 * traps && calls > 4 * limits);
}

/// Whether a variable gets its type from its value, as in `v1 = 3`.
fn has_open_variable(source: &str) -> bool {
    source.lines().any(|line| {
        let name = line.trim_start().split_once(" = ").map(|(name, _)| name);
        name.is_some_and(|name| name.starts_with('v') && !name.contains(':'))
    })
}

/// Whether a line has something like `1 / 0` or `(-1) / 0`.
fn divides_literals(source: &str, line: u32) -> bool {
    let line = source.lines().nth(line as usize - 1).unwrap_or_default();
    let mut sides = line.split(" / ").zip(line.split(" / ").skip(1));
    let is_digit = |c: char| c.is_ascii_digit();
    sides.any(|(left, right)| {
        let negative = left.strip_suffix(')').unwrap_or_default();
        let negative = negative.trim_end_matches(is_digit).ends_with("(-");
        (negative || left.ends_with(is_digit))
            && right.trim_start_matches("(-").starts_with(is_digit)
    })
}

fn is_about_types(error: &str) -> bool {
    [
        "expected `",
        "does not work on",
        "is already a",
        "does not fit",
    ]
    .iter()
    .any(|part| error.contains(part))
}

/// Whether metor-lang says the same about functions that only take and return
/// scalars.
fn is_same_manifest(found: &Manifest, old: &metor_lang::manifest::Manifest) -> bool {
    let is_ty = |id, old: &Type| match old {
        Type::Bool => found.ty(id).name == "bool",
        Type::Scalar(name) => found.ty(id).name == *name,
        _ => false,
    };
    let is_at = |at: &Location, old: &metor_lang::manifest::Location| {
        (&at.file, at.line, at.column) == (&old.file, old.line, old.column)
    };
    let same = |(f, old): (&manifest::Function, &metor_lang::manifest::Function)| {
        let params = f.params.iter().zip(&old.params);
        f.name == old.name
            && f.tag == old.tag
            && f.doc == old.doc
            && is_at(&f.at, &old.at)
            && f.params.len() == old.params.len()
            && match f.returns {
                Some(id) => is_ty(id, &old.returns),
                None => old.returns == Type::None,
            }
            && params.into_iter().all(|(param, old)| {
                param.name == old.name && is_at(&param.at, &old.at) && is_ty(param.ty, &old.ty)
            })
    };
    found.functions.len() == old.functions.len()
        && found.functions.iter().zip(&old.functions).all(same)
}

/// The lines with a mistake that `others`, from the other compiler, has to
/// find too. What it says can differ if there is more than one on a line.
///
/// The two also differ in constants: metor-lang does not work out `-C` for a
/// constant `C`, and goes on after some errors as if there were a 0.
fn mistakes(errors: &[(u32, String)], others: &[(u32, String)]) -> Vec<u32> {
    let is = |error: &str, kinds: &[&str]| kinds.iter().any(|kind| error.contains(kind));
    let constant = ["divides by zero", "does not fit", "shifts by"];
    // Nothing looks for these in a function that has other mistakes.
    let flow = ["not every path", "may not have a value"];
    let all = || errors.iter().chain(others);
    let only_flow = all().all(|(_, error)| is(error, &flow));
    let skip = |error: &str| is(error, &constant) || !only_flow && is(error, &flow);
    let skipped: Vec<_> = all()
        .filter(|(_, e)| skip(e))
        .map(|(line, _)| line)
        .collect();
    let wanted = |(line, _): &&(u32, String)| !skipped.contains(&line);
    let mut lines: Vec<_> = errors
        .iter()
        .filter(wanted)
        .map(|(line, _)| *line)
        .collect();
    lines.dedup();
    lines
}

/// The bits of an argument, extended as [`to_bits`] does.
fn argument(random: &mut Random, ty: &str) -> u64 {
    let bits = if random.chance(60) {
        random.of(&EDGES)
    } else {
        random.next()
    };
    match ty {
        "bool" => bits & 1,
        "f64" if random.chance(70) => (random.below(2000) as f64 / 8.0 - 100.0).to_bits(),
        "f32" if random.chance(70) => (random.below(2000) as f32 / 8.0 - 100.0).to_bits().into(),
        "i8" => i64::from(bits as i8) as u64,
        "i16" => i64::from(bits as i16) as u64,
        "i32" => i64::from(bits as i32) as u64,
        "u8" => bits & 0xff,
        "u16" => bits & 0xffff,
        "u32" | "f32" => bits & 0xffff_ffff,
        _ => bits,
    }
}
