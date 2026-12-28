//! Reads the part of LLVM's IR that the backend emits.
//!
//! Reading what LLVM prints, rather than asking it, shows everything that
//! could change what an instruction means. Any word this does not know is an
//! error, such as `nsw`, which makes overflow undefined.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Type {
    Void,
    Int(u32),
    Float,
    Double,
    Pointer,
    Bytes(u32),
}

impl Type {
    pub(super) fn bits(&self) -> Result<u32, String> {
        Ok(match self {
            Type::Int(bits) => *bits,
            Type::Float => 32,
            Type::Double | Type::Pointer => 64,
            other => return Err(format!("{other:?} is not in a register")),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Operand {
    Register(String),
    Constant {
        bits: u32,
        value: u64,
    },
    Global(String),
    /// What LLVM folds a division by zero to. Nothing may reach it.
    Poison,
}

/// A parameter or argument, and how it is extended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Passed<T> {
    pub ty: Type,
    /// `signext`, `zeroext`, or nothing.
    pub extension: String,
    pub value: T,
}

#[derive(Clone, Debug)]
pub(super) enum Instruction {
    /// Its type and alignment.
    Alloca(Type, u32),
    Load(Type, Operand, u32),
    Store(Type, Operand, Operand, u32),
    /// Adds bytes to an address.
    Offset(Operand, Operand),
    /// Any other operation, with the type it takes.
    Compute(String, Type, Vec<Operand>),
    /// An operation and the types from and to which it converts.
    Convert(String, Type, Type, Operand),
    Select([Operand; 3]),
    Phi(Vec<(Operand, String)>),
    Call {
        result: Type,
        extension: String,
        callee: Operand,
        args: Vec<Passed<Operand>>,
        attributes: Vec<String>,
    },
    Branch(String),
    Fork(Operand, String, String),
    Return(Operand),
    Unreachable,
}

#[derive(Clone, Debug)]
pub(super) struct Block {
    pub label: String,
    /// Each with the register it sets.
    pub instructions: Vec<(Option<String>, Instruction)>,
}

#[derive(Clone, Debug)]
pub(super) struct Function {
    pub name: String,
    pub internal: bool,
    pub params: Vec<Passed<String>>,
    pub attributes: Vec<String>,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Module {
    pub functions: Vec<Function>,
    /// Those without a body.
    pub declared: HashSet<String>,
    /// Private constants, which nothing else can name or change.
    pub constants: HashMap<String, Vec<u8>>,
}

pub(super) fn parse(text: &str) -> Result<Module, String> {
    let mut groups = HashMap::new();
    for line in text.lines().filter(|line| line.starts_with("attributes ")) {
        let mut line = Line::new(line)?;
        line.expect("attributes")?;
        let name = line.word()?;
        line.expect("=")?;
        line.expect("{")?;
        let mut attributes = Vec::new();
        while !line.eat("}") {
            attributes.push(line.word()?);
        }
        line.end()?;
        groups.insert(name, attributes);
    }
    let mut module = Module::default();
    let mut lines = text.lines();
    while let Some(text) = lines.next() {
        let word = text.split(' ').next().unwrap_or_default();
        match word {
            "" | ";" | "source_filename" | "target" | "attributes" => {}
            _ if text.starts_with('@') => {
                if let Some((name, bytes)) = constant(text)? {
                    module.constants.insert(name, bytes);
                }
            }
            "declare" => {
                let mut line = Line::new(text)?;
                while !line.peek().starts_with('@') {
                    line.word()?;
                }
                module.declared.insert(line.name('@')?);
            }
            "define" => {
                let mut function = header(&mut Line::new(text)?, &groups)?;
                let mut body = Vec::new();
                loop {
                    match lines.next() {
                        Some("}") => break,
                        Some(line) => body.push(line),
                        None => return Err("a function does not end".into()),
                    }
                }
                function.blocks = blocks(&body, &groups)
                    .map_err(|why| format!("in `{}`: {why}", function.name))?;
                module.functions.push(function);
            }
            _ => return Err(format!("`{text}` is not known")),
        }
    }
    Ok(module)
}

/// Reads `@name = private constant [N x i8] c"..", align 1`, or skips a global
/// that is not private.
fn constant(text: &str) -> Result<Option<(String, Vec<u8>)>, String> {
    let bad = || format!("the constant `{text}` is not known");
    let Some((name, rest)) = text.split_once(" = private constant [") else {
        return Ok(None);
    };
    let name = Line::new(name)?.name('@')?;
    let (len, rest) = rest.split_once(" x i8] ").ok_or_else(bad)?;
    let len: usize = len.parse().map_err(|_| bad())?;
    let value = rest.strip_suffix(", align 1").ok_or_else(bad)?;
    if value == "zeroinitializer" {
        return Ok(Some((name, vec![0; len])));
    }
    let value = value.strip_prefix("c\"").and_then(|s| s.strip_suffix('"'));
    let mut left = value.ok_or_else(bad)?.as_bytes();
    let mut bytes = Vec::with_capacity(len);
    while let [first, rest @ ..] = left {
        left = rest;
        if *first != b'\\' {
            bytes.push(*first);
            continue;
        }
        if let [b'\\', rest @ ..] = left {
            bytes.push(b'\\');
            left = rest;
            continue;
        }
        let (digits, rest) = left.split_at_checked(2).ok_or_else(bad)?;
        let digits = std::str::from_utf8(digits).map_err(|_| bad())?;
        bytes.push(u8::from_str_radix(digits, 16).map_err(|_| bad())?);
        left = rest;
    }
    if bytes.len() != len {
        return Err(bad());
    }
    Ok(Some((name, bytes)))
}

type Groups = HashMap<String, Vec<String>>;

fn header(line: &mut Line<'_>, groups: &Groups) -> Result<Function, String> {
    line.expect("define")?;
    let internal = line.eat("internal");
    line.eat("dso_local");
    line.expect("i32")?;
    let name = line.name('@')?;
    line.expect("(")?;
    let mut params = Vec::new();
    while !line.eat(")") {
        let ty = line.ty()?;
        let extension = line.extension();
        let value = line.name('%')?;
        params.push(Passed {
            ty,
            extension,
            value,
        });
        line.eat(",");
    }
    let attributes = line.attributes(groups)?;
    line.expect("{")?;
    line.end()?;
    Ok(Function {
        name,
        internal,
        params,
        attributes,
        blocks: Vec::new(),
    })
}

fn blocks(lines: &[&str], groups: &Groups) -> Result<Vec<Block>, String> {
    let mut blocks: Vec<Block> = Vec::new();
    for text in lines.iter().filter(|line| !line.trim().is_empty()) {
        if text.trim_start().starts_with(';') {
            continue;
        }
        if !text.starts_with(' ') {
            let Some((label, _)) = text.split_once(':') else {
                return Err(format!(
                    "expected block label ending with `:`, found `{text}`"
                ));
            };
            let label = unescape_llvm_name(label.trim_matches('"'))?;
            blocks.push(Block {
                label,
                instructions: Vec::new(),
            });
            continue;
        }
        let mut line = Line::new(text)?;
        let to = if line.peek().starts_with('%') {
            let name = line.name('%')?;
            line.expect("=")?;
            Some(name)
        } else {
            None
        };
        let read = instruction(&mut line, groups).and_then(|read| line.end().map(|()| read));
        let read = read.map_err(|why| format!("{why} in `{}`", text.trim()))?;
        let block = blocks.last_mut().ok_or("the first block has no name")?;
        block.instructions.push((to, read));
    }
    Ok(blocks)
}

fn instruction(line: &mut Line<'_>, groups: &Groups) -> Result<Instruction, String> {
    let word = line.word()?;
    Ok(match word.as_str() {
        "alloca" => {
            let ty = line.ty()?;
            Instruction::Alloca(ty, line.align()?)
        }
        "load" => {
            let ty = line.ty()?;
            line.expect(",")?;
            let at = line.typed(&Type::Pointer)?;
            Instruction::Load(ty, at, line.align()?)
        }
        "store" => {
            let ty = line.ty()?;
            let value = line.operand(&ty)?;
            line.expect(",")?;
            let at = line.typed(&Type::Pointer)?;
            Instruction::Store(ty, value, at, line.align()?)
        }
        "getelementptr" => {
            line.expect("i8")?;
            line.expect(",")?;
            let at = line.typed(&Type::Pointer)?;
            line.expect(",")?;
            Instruction::Offset(at, line.typed(&Type::Int(64))?)
        }
        "add" | "sub" | "mul" | "and" | "or" | "xor" | "sdiv" | "udiv" | "srem" | "urem"
        | "shl" | "lshr" | "ashr" | "fadd" | "fsub" | "fmul" | "fdiv" => {
            let ty = line.ty()?;
            let a = line.operand(&ty)?;
            line.expect(",")?;
            let b = line.operand(&ty)?;
            Instruction::Compute(word, ty, vec![a, b])
        }
        "fneg" => {
            let ty = line.ty()?;
            let value = line.operand(&ty)?;
            Instruction::Compute(word, ty, vec![value])
        }
        "icmp" | "fcmp" => {
            let how = format!("{word} {}", line.word()?);
            let ty = line.ty()?;
            let a = line.operand(&ty)?;
            line.expect(",")?;
            let b = line.operand(&ty)?;
            Instruction::Compute(how, ty, vec![a, b])
        }
        "trunc" | "zext" | "sext" | "ptrtoint" | "sitofp" | "uitofp" | "fptrunc" | "fpext" => {
            let from = line.ty()?;
            let value = line.operand(&from)?;
            line.expect("to")?;
            Instruction::Convert(word, from, line.ty()?, value)
        }
        "select" => {
            let test = line.typed(&Type::Int(1))?;
            line.expect(",")?;
            let ty = line.ty()?;
            let a = line.operand(&ty)?;
            line.expect(",")?;
            let b = line.typed(&ty)?;
            Instruction::Select([test, a, b])
        }
        "phi" => {
            let ty = line.ty()?;
            let mut arms = Vec::new();
            loop {
                line.expect("[")?;
                let value = line.operand(&ty)?;
                line.expect(",")?;
                arms.push((value, line.name('%')?));
                line.expect("]")?;
                if !line.eat(",") {
                    break;
                }
            }
            Instruction::Phi(arms)
        }
        "call" => {
            let extension = line.extension();
            let result = line.ty()?;
            let callee = line.operand(&Type::Pointer)?;
            line.expect("(")?;
            let mut args = Vec::new();
            while !line.eat(")") {
                let ty = line.ty()?;
                let mut extension = line.extension();
                if line.eat("align") {
                    extension = format!("align {}", line.word()?);
                }
                let value = line.operand(&ty)?;
                args.push(Passed {
                    ty,
                    extension,
                    value,
                });
                line.eat(",");
            }
            Instruction::Call {
                result,
                extension,
                callee,
                args,
                attributes: line.attributes(groups)?,
            }
        }
        "br" => {
            if line.eat("label") {
                return Ok(Instruction::Branch(line.name('%')?));
            }
            let test = line.typed(&Type::Int(1))?;
            line.expect(",")?;
            line.expect("label")?;
            let yes = line.name('%')?;
            line.expect(",")?;
            line.expect("label")?;
            Instruction::Fork(test, yes, line.name('%')?)
        }
        "ret" => Instruction::Return(line.typed(&Type::Int(32))?),
        "unreachable" => Instruction::Unreachable,
        _ => return Err(format!("`{word}` is not known")),
    })
}

/// The words of a line.
struct Line<'a> {
    words: Vec<&'a str>,
    at: usize,
}

impl<'a> Line<'a> {
    fn new(text: &'a str) -> Result<Self, String> {
        let mut words = Vec::new();
        let mut rest = text.trim_start();
        while !rest.is_empty() && !rest.starts_with(';') {
            let sigil = usize::from(rest.starts_with(['%', '@']));
            let len = if rest[sigil..].starts_with('"') {
                let end = rest[sigil + 1..].find('"');
                sigil + end.ok_or("a string does not end")? + 2
            } else {
                let is_word = |c: char| c.is_ascii_alphanumeric() || "._$-+#".contains(c);
                let end = rest[sigil..].find(|c| !is_word(c));
                let end = end.map_or(rest.len(), |end| sigil + end);
                end.max(sigil + 1)
            };
            let word = rest.get(..len).ok_or("a word is not ASCII")?;
            words.push(word);
            rest = rest[len..].trim_start();
        }
        Ok(Line { words, at: 0 })
    }

    fn peek(&self) -> &'a str {
        self.words.get(self.at).copied().unwrap_or_default()
    }

    fn word(&mut self) -> Result<String, String> {
        let word = self.words.get(self.at).ok_or("the line ends early")?;
        self.at += 1;
        Ok((*word).into())
    }

    fn eat(&mut self, word: &str) -> bool {
        let is = self.peek() == word;
        self.at += usize::from(is);
        is
    }

    fn expect(&mut self, word: &str) -> Result<(), String> {
        if self.eat(word) {
            return Ok(());
        }
        Err(format!("expected `{word}`, found `{}`", self.peek()))
    }

    fn end(&self) -> Result<(), String> {
        match self.peek() {
            "" => Ok(()),
            word => Err(format!("`{word}` is not known here")),
        }
    }

    /// A name after `sigil`, unquoted and with LLVM `\XX` hex escapes decoded.
    fn name(&mut self, sigil: char) -> Result<String, String> {
        let word = self.word()?;
        let name = word.strip_prefix(sigil);
        let name = name.ok_or_else(|| format!("`{word}` is not a name"))?;
        if let Some(quoted) = name.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            unescape_llvm_name(quoted)
        } else {
            Ok(name.into())
        }
    }

    fn ty(&mut self) -> Result<Type, String> {
        if self.eat("[") {
            let len = self.word()?.parse().map_err(|_| "an array has no length")?;
            self.expect("x")?;
            self.expect("i8")?;
            self.expect("]")?;
            return Ok(Type::Bytes(len));
        }
        let word = self.word()?;
        Ok(match word.as_str() {
            "void" => Type::Void,
            "i1" => Type::Int(1),
            "i8" => Type::Int(8),
            "i16" => Type::Int(16),
            "i32" => Type::Int(32),
            "i64" => Type::Int(64),
            "float" => Type::Float,
            "double" => Type::Double,
            "ptr" => Type::Pointer,
            _ => return Err(format!("the type `{word}` is not known")),
        })
    }

    fn extension(&mut self) -> String {
        for word in ["signext", "zeroext"] {
            if self.eat(word) {
                return word.into();
            }
        }
        String::new()
    }

    fn align(&mut self) -> Result<u32, String> {
        self.expect(",")?;
        self.expect("align")?;
        let align = self.word()?.parse();
        align.map_err(|_| "an alignment is not a number".into())
    }

    fn typed(&mut self, ty: &Type) -> Result<Operand, String> {
        let found = self.ty()?;
        if found != *ty {
            return Err(format!("expected {ty:?}, found {found:?}"));
        }
        self.operand(ty)
    }

    fn operand(&mut self, ty: &Type) -> Result<Operand, String> {
        let word = self.word()?;
        if word.starts_with(['%', '@']) {
            self.at -= 1;
            return Ok(match self.name(word.chars().next().unwrap_or_default()) {
                Ok(name) if word.starts_with('%') => Operand::Register(name),
                name => Operand::Global(name?),
            });
        }
        if word == "poison" {
            return Ok(Operand::Poison);
        }
        let bits = ty.bits()?;
        let bad = || format!("`{word}` is not a constant");
        let value = match (ty, word.as_str()) {
            (Type::Int(1), "true") => 1,
            (Type::Int(1), "false") | (Type::Pointer, "null") => 0,
            (Type::Int(_), number) => {
                let value: i128 = number.parse().map_err(|_| bad())?;
                value as u64 & (u64::MAX >> (64 - bits))
            }
            (Type::Float, number) => match number.strip_prefix("0x") {
                Some(hex) => {
                    let value = f64::from_bits(u64::from_str_radix(hex, 16).map_err(|_| bad())?);
                    let value = if value.is_nan() {
                        f32::NAN
                    } else {
                        value as f32
                    };
                    value.to_bits().into()
                }
                None => {
                    let value: f32 = number.parse().map_err(|_| bad())?;
                    let value = if value.is_nan() { f32::NAN } else { value };
                    value.to_bits().into()
                }
            },
            (Type::Double, number) => {
                let value = match number.strip_prefix("0x") {
                    Some(hex) => f64::from_bits(u64::from_str_radix(hex, 16).map_err(|_| bad())?),
                    None => number.parse().map_err(|_| bad())?,
                };
                let value = if value.is_nan() { f64::NAN } else { value };
                value.to_bits()
            }
            _ => return Err(bad()),
        };
        Ok(Operand::Constant { bits, value })
    }
}

/// Decodes `\XX` two-hex-digit byte escapes in quoted LLVM IR identifiers
/// (used by LLVM for non-ASCII UTF-8 bytes and special characters).
fn unescape_llvm_name(raw: &str) -> Result<String, String> {
    if !raw.contains('\\') {
        return Ok(raw.into());
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b'\\') {
                out.push(b'\\');
                i += 2;
                continue;
            }
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .ok_or_else(|| format!("invalid escape in LLVM name `{raw}`"))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("non-UTF-8 LLVM name `{raw}`"))
}

/// The attributes at the end of a header or a call.
impl Line<'_> {
    fn attributes(&mut self, groups: &Groups) -> Result<Vec<String>, String> {
        let mut attributes = Vec::new();
        while !matches!(self.peek(), "" | "{") {
            let word = self.word()?;
            if word.starts_with('#') {
                let group = groups.get(&word);
                let group = group.ok_or_else(|| format!("`{word}` is not defined"))?;
                attributes.extend(group.iter().cloned());
            } else {
                attributes.push(word);
            }
        }
        Ok(attributes)
    }
}
