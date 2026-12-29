//! From what was typed to a compiled metor-lang module.
//!
//! `delta(adcs.rate) + mean(adcs.rate, 8)` becomes this:
//!
//! ```python
//! from library import Mean
//! from metor.nodes import delta
//!
//! class State:
//!     f0: Mean[Literal[8]]
//!
//!     def __init__(self, seed: u64) -> None:
//!         self.f0 = Mean[Literal[8]]()
//!
//! @export
//! @node
//! def expression(state: mut[State], now: Duration, in0: f64) -> f64:
//!     return (
//! delta(in0) + state.f0.step(in0)
//! )
//! ```
//!
//! Text that needs no change is copied as it is, and a [`Piece`] keeps track
//! of where each part came from, so that what the compiler says about the
//! module can be shown at what was typed.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use metor_lang::Compiler;
use metor_lang::manifest::{Manifest, Type};
use metor_proto::types::ComponentId;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr};
use ruff_python_parser::{Mode, ParseOptions};
use ruff_text_size::{Ranged, TextRange};

use super::functions::{CONSTANTS, Function, Origin, TYPES, find};
use super::{Diagnostic, Diagnostics, Span, Ty};
use crate::dynamic::resolver::DbResolver;

/// The functions and classes that a rewritten expression imports.
pub const LIBRARY: &str = include_str!("library.py");

/// The modules, and what the expression's own one exports.
const LIBRARY_MODULE: &str = "library";
const MODULE: &str = "expression";
pub(crate) const ENTRY: &str = "expression";

/// How deeply an expression can be nested. The browser's stack is small, and
/// both compilers recurse.
const MAX_DEPTH: u16 = 64;

/// How long the text can be. A sum of many terms is a tree as deep as there
/// are terms, which not even the parser's own limit prevents, and which takes
/// the stack to free.
const MAX_BYTES: usize = 4096;

/// The most samples a window can hold. The fuel for one sample is enough to move
/// this many, though not to transform them.
const MAX_WINDOW: usize = 1 << 16;

/// One component that an expression reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// The full path, whatever part of it was typed.
    pub path: String,
    /// As the component tree has it. It must not be made from the path again,
    /// because whoever made the component chose it.
    pub id: ComponentId,
    pub ty: Ty,
    /// Whether the time of its sample is passed after its value.
    pub timed: bool,
}

/// A compiled expression.
///
/// Its module exports [`ENTRY`], which takes the address of the result if that
/// is an array, the address of the state if there is one, the time, the inputs,
/// and then the address of the memory if there is one.
#[derive(Clone, Debug)]
pub struct Program {
    /// The rewritten source, which holds nothing but what decides what it
    /// computes. So it is also what identifies the expression.
    pub source: String,
    /// In the order they were typed. A sample of the first is what makes it
    /// compute.
    pub inputs: Vec<Input>,
    pub output: Ty,
    pub state: Option<State>,
    pub memory: Option<Memory>,
    /// Whether a result depends on the samples before it. Room that a function
    /// only works in is state too, but does not make this so.
    pub remembers: bool,
    pub wasm: Vec<u8>,
}

/// What the nodes in a program remember between samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Memory {
    /// The export that fills it in, given its address.
    pub constructor: String,
    pub bytes: u32,
}

/// What a program keeps between samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// The export that fills it in, given its address and a seed.
    pub constructor: String,
    pub bytes: u32,
}

/// Compiles one expression against the component tree.
///
/// # Errors
///
/// Says what is wrong with any text that is not an expression of a type that a
/// component can have. It never panics.
pub fn compile(text: &str, resolver: &DbResolver) -> Result<Program, Diagnostics> {
    if text.len() > MAX_BYTES {
        let whole = Span {
            start: 0,
            end: text.len() as u32,
        };
        return Err(Diagnostics::one(
            whole,
            "this is too long for an expression",
        ));
    }
    let options = ParseOptions::from(Mode::Expression).with_max_recursion_depth(MAX_DEPTH);
    let parsed = ruff_python_parser::parse(text, options)
        .map_err(|error| Diagnostics::one(error.location, error.error.to_string()))?;
    let ast::Mod::Expression(expression) = parsed.into_syntax() else {
        unreachable!("the parser was asked for an expression");
    };
    let mut module = Module::new(text, resolver);
    let body = module.rewrite(&expression.body)?;
    let whole = expression.body.range();
    if module.inputs.is_empty() {
        let message = "an expression needs a component to read, which says when to compute it";
        return Err(Diagnostics::one(whole, message));
    }
    let found = module.type_of(&body)?;
    let output = Ty::of_result(&found.ty).ok_or_else(|| {
        let message = format!(
            "this is a `{}`, but a channel holds a number, a `bool`, or an array of them",
            found.name
        );
        Diagnostics::one(whole, message)
    })?;
    module.finish(&body, &found.name, output)
}

/// Rewritten text, and where each part of it came from.
#[derive(Clone, Debug, Default)]
struct Piece {
    text: String,
    /// By where they start in `text`.
    parts: Vec<Part>,
}

#[derive(Clone, Copy, Debug)]
struct Part {
    at: usize,
    from: Span,
    /// Whether it is the same text, rather than something in its place.
    copied: bool,
}

impl Piece {
    fn push(&mut self, text: &str, from: Span, copied: bool) {
        let at = self.text.len();
        self.parts.push(Part { at, from, copied });
        self.text.push_str(text);
    }

    fn append(&mut self, other: Piece) {
        let base = self.text.len();
        self.text.push_str(&other.text);
        let moved = other.parts.into_iter();
        self.parts.extend(moved.map(|part| Part {
            at: part.at + base,
            ..part
        }));
    }

    /// Where the byte at `at` came from: the start and end of that.
    fn origin(&self, at: usize) -> Span {
        let after = self.parts.partition_point(|part| part.at <= at);
        let Some(part) = after.checked_sub(1).map(|i| self.parts[i]) else {
            return Span::default();
        };
        if !part.copied {
            return part.from;
        }
        let at = (part.from.start + (at - part.at) as u32).min(part.from.end);
        Span { start: at, end: at }
    }
}

/// Something in an expression that is not metor-lang's.
enum Found<'a> {
    /// Names with dots between them, which a component could be. The last one
    /// of a method that is called cannot be part of it.
    Path {
        names: Vec<&'a ast::name::Name>,
        ends: Vec<TextRange>,
        called: bool,
    },
    /// A call that is more than a call.
    Call(&'a ast::ExprCall, &'static Function),
    /// A form that has names of its own.
    Refused(TextRange, &'static str),
}

/// Finds what to rewrite, but not what is inside that.
struct Finder<'a> {
    found: Vec<(TextRange, Found<'a>)>,
    /// Plain names that are called.
    called: Vec<&'a str>,
    depth: u16,
}

impl<'a> Visitor<'a> for Finder<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.depth == MAX_DEPTH {
            let deep = Found::Refused(expr.range(), "this is nested too deeply");
            return self.found.push((expr.range(), deep));
        }
        self.depth += 1;
        self.look(expr);
        self.depth -= 1;
    }
}

impl<'a> Finder<'a> {
    fn look(&mut self, expr: &'a Expr) {
        let refused = match expr {
            Expr::Call(call) => return self.look_at_call(call),
            Expr::Name(_) | Expr::Attribute(_) => return self.look_at_path(expr, false),
            Expr::Lambda(_) => "`lambda`",
            Expr::ListComp(_) | Expr::SetComp(_) | Expr::DictComp(_) | Expr::Generator(_) => {
                "a comprehension"
            }
            Expr::Named(_) => "`:=`",
            _ => return walk_expr(self, expr),
        };
        let range = expr.range();
        self.found.push((range, Found::Refused(range, refused)));
    }

    fn look_at_call(&mut self, call: &'a ast::ExprCall) {
        if let Expr::Name(name) = &*call.func {
            match find(&name.id) {
                Some(function) if matches!(function.origin, Origin::Special | Origin::Clock) => {
                    return self.found.push((call.range(), Found::Call(call, function)));
                }
                _ => self.called.push(&name.id),
            }
        } else {
            self.look_at_path(&call.func, true);
        }
        self.visit_arguments(&call.arguments);
    }

    fn look_at_path(&mut self, expr: &'a Expr, called: bool) {
        let (mut names, mut ends) = (Vec::new(), Vec::new());
        let mut at = expr;
        while let Expr::Attribute(attribute) = at {
            names.push(&attribute.attr.id);
            ends.push(attribute.range());
            at = &attribute.value;
        }
        let Expr::Name(name) = at else {
            // It is a field or method of something else.
            return self.visit_expr(at);
        };
        names.push(&name.id);
        ends.push(name.range());
        names.reverse();
        ends.reverse();
        let path = Found::Path {
            names,
            ends,
            called,
        };
        self.found.push((expr.range(), path));
    }
}

/// The module that an expression becomes.
struct Module<'a> {
    text: &'a str,
    resolver: &'a DbResolver,
    inputs: Vec<Input>,
    /// The class of each field of the state.
    fields: Vec<String>,
    /// Which field makes random numbers. Every call shares it.
    random: Option<usize>,
    remembers: bool,
    math: BTreeSet<&'static str>,
    library: BTreeSet<&'static str>,
    /// Those that are in `metor.nodes`.
    nodes: BTreeSet<&'static str>,
    /// Whether it calls any node.
    is_node: bool,
}

impl<'a> Module<'a> {
    fn new(text: &'a str, resolver: &'a DbResolver) -> Self {
        Module {
            text,
            resolver,
            inputs: Vec::new(),
            fields: Vec::new(),
            random: None,
            remembers: false,
            math: BTreeSet::new(),
            library: BTreeSet::new(),
            nodes: BTreeSet::new(),
            is_node: false,
        }
    }

    fn rewrite(&mut self, expr: &Expr) -> Result<Piece, Diagnostics> {
        let mut finder = Finder {
            found: Vec::new(),
            called: Vec::new(),
            depth: 0,
        };
        finder.visit_expr(expr);
        for name in finder.called {
            match find(name) {
                Some(function) if function.origin == Origin::Math => {
                    self.math.insert(function.name);
                }
                Some(function) if function.origin == Origin::Library => {
                    self.library.insert(function.name);
                }
                // The compiler says so if there is none.
                _ => {}
            }
        }
        // `a if b else c` is visited from `b`. The first input to be typed is
        // the one that decides when to compute.
        finder.found.sort_by_key(|(range, _)| range.start());
        let mut piece = Piece::default();
        let mut at = expr.start();
        for (range, found) in finder.found {
            self.copy(&mut piece, TextRange::new(at, range.start()));
            match found {
                Found::Path {
                    names,
                    ends,
                    called,
                } => {
                    let parts = names.len() - usize::from(called);
                    let names: Vec<_> = names.iter().map(|name| name.as_str()).collect();
                    let used = self.path(&names[..parts], &ends, &mut piece)?;
                    let end = used.map_or(range.start(), |used| ends[used - 1].end());
                    self.copy(&mut piece, TextRange::new(end, range.end()));
                }
                Found::Call(call, function) => piece.append(self.call(call, function)?),
                Found::Refused(range, what) => {
                    let message = match what.starts_with("this") {
                        true => what.to_string(),
                        false => format!("an expression cannot use {what}"),
                    };
                    return Err(Diagnostics::one(range, message));
                }
            }
            at = range.end();
        }
        self.copy(&mut piece, TextRange::new(at, expr.end()));
        Ok(piece)
    }

    fn copy(&self, piece: &mut Piece, range: TextRange) {
        if !range.is_empty() {
            piece.push(&self.text[range], range.into(), true);
        }
    }

    /// Puts the parameter for the component that `names` begin with in
    /// `piece`. Returns how many of them that took, or `None` if they are
    /// metor-lang's own.
    fn path(
        &mut self,
        names: &[&str],
        ends: &[TextRange],
        piece: &mut Piece,
    ) -> Result<Option<usize>, Diagnostics> {
        let Some(head) = names.first() else {
            return Ok(None);
        };
        // What is left after a component's name is a field or method of its
        // value, so the longest name that is a component is the one meant.
        let lengths = (1..=names.len()).rev();
        let mut found = lengths.clone().find_map(|len| {
            let path = names[..len].join(".");
            self.resolver.component(&path).map(|_| (len, path))
        });
        if found.is_none() {
            // Only a full path can hide a name of the language, because which
            // paths end in `e` changes as components come.
            if TYPES.contains(head) {
                return Ok(None);
            }
            if let Some(constant) = CONSTANTS.iter().find(|name| *name == head) {
                self.math.insert(constant);
                return Ok(None);
            }
            for len in lengths {
                let name = names[..len].join(".");
                match &self.resolver.suffix(&name)[..] {
                    [] => {}
                    [path] => {
                        found = Some((len, path.clone()));
                        break;
                    }
                    paths => {
                        let paths = paths.join("`, `");
                        let message = format!("`{name}` is ambiguous: it could be `{paths}`");
                        return Err(Diagnostics::one(ends[len - 1], message));
                    }
                }
            }
        }
        let Some((len, path)) = found else {
            let end = ends[names.len() - 1];
            let message = format!("no component `{}`", names.join("."));
            return Err(Diagnostics::one(end, message));
        };
        let input = self.input(path);
        piece.push(&format!("in{input}"), ends[len - 1].into(), false);
        Ok(Some(len))
    }

    fn input(&mut self, path: String) -> usize {
        if let Some(at) = self.inputs.iter().position(|input| input.path == path) {
            return at;
        }
        let (id, ty) = self
            .resolver
            .component(&path)
            .expect("the resolver found this path");
        self.inputs.push(Input {
            id,
            ty: ty.clone(),
            path,
            timed: false,
        });
        self.inputs.len() - 1
    }

    fn call(
        &mut self,
        call: &ast::ExprCall,
        function: &'static Function,
    ) -> Result<Piece, Diagnostics> {
        let name = function.name;
        let refuse = |range: TextRange, message: String| Err(Diagnostics::one(range, message));
        if let Some(keyword) = call.arguments.keywords.first() {
            return refuse(keyword.range(), format!("`{name}` takes no names"));
        }
        let args = &call.arguments.args;
        let versions = || {
            super::functions::FUNCTIONS
                .iter()
                .filter(|f| f.name == name)
        };
        if !versions().any(|version| version.params.len() == args.len()) {
            let shown: Vec<_> = versions()
                .map(|version| format!("`{name}({})`", version.params.join(", ")))
                .collect();
            return refuse(
                call.range(),
                format!("this is called as {}", shown.join(" or ")),
            );
        }
        let from = call.range().into();
        let mut piece = Piece::default();
        if function.origin == Origin::Clock {
            self.library.insert(name);
            piece.push(&format!("{name}(now, "), from, false);
            piece.append(self.rewrite(&args[0])?);
            piece.push(", ", from, false);
            piece.append(self.rewrite(&args[1])?);
            piece.push(")", from, false);
            return Ok(piece);
        }
        match (name, &args[..]) {
            ("now", _) => piece.push("now", from, false),
            ("random", _) => {
                let field = match self.random {
                    Some(field) => field,
                    None => self.field("Random", ""),
                };
                self.random = Some(field);
                self.remembers = true;
                piece.push(&format!("state.f{field}.step()"), from, false);
            }
            ("delta", [x]) => {
                let x = self.rewrite(x)?;
                self.remembers = true;
                self.is_node = true;
                self.nodes.insert("delta");
                piece = surround("delta(", x, from);
            }
            ("deltat", [x]) => {
                let written = self.rewrite(x)?;
                let is = |i: &usize| written.text == format!("in{i}");
                let Some(input) = (0..self.inputs.len()).find(is) else {
                    return refuse(x.range(), "`deltat` takes a component by itself".into());
                };
                self.inputs[input].timed = true;
                self.remembers = true;
                self.is_node = true;
                let mut at = Piece::default();
                at.push(&format!("in{input}_at"), x.range().into(), false);
                piece = self.wrap("deltat", at, from);
            }
            ("window", [x, n]) => piece = self.window(x, n, from)?,
            ("mean", [x, n]) => {
                let len = window_length(n)?;
                let x = self.rewrite(x)?;
                self.remembers = true;
                piece = self.step("Mean", &format!("[Literal[{len}]]"), x, from);
            }
            ("sum" | "mean", [v]) => {
                let written = self.rewrite(v)?;
                let shape = self.shape(&written, v, name)?;
                let function = match (name, shape.len()) {
                    ("sum", 1) => "sum_1",
                    ("sum", 2) => "sum_2",
                    ("mean", 1) => "mean_1",
                    ("mean", 2) => "mean_2",
                    _ => return refuse(v.range(), dimensions(name, "1 or 2", shape.len())),
                };
                piece = self.wrap(function, written, from);
            }
            ("fft", [v]) => {
                let written = self.rewrite(v)?;
                let shape = self.shape(&written, v, name)?;
                let len = shape.last().copied().unwrap_or(0);
                if len < 2 || !len.is_power_of_two() {
                    let message = format!("`fft` takes a power of 2 of numbers, not {len}");
                    return refuse(v.range(), message);
                }
                let bins = len / 2 + 1;
                piece = match shape[..] {
                    [n] => {
                        let args = format!("[Literal[{n}], Literal[{bins}]]");
                        self.step("Spectrum_1", &args, written, from)
                    }
                    [rows, n] => {
                        self.library.insert("Spectrum_1");
                        let args = format!("[Literal[{rows}], Literal[{n}], Literal[{bins}]]");
                        self.step("Spectrum_2", &args, written, from)
                    }
                    _ => return refuse(v.range(), dimensions(name, "1 or 2", shape.len())),
                };
            }
            _ => unreachable!("every special function is above"),
        }
        Ok(piece)
    }

    fn window(&mut self, x: &Expr, n: &Expr, from: Span) -> Result<Piece, Diagnostics> {
        let len = window_length(n)?;
        let written = self.rewrite(x)?;
        let found = self.type_of(&written)?;
        let shape = Ty::of_result(&found.ty).map(|ty| ty.shape);
        self.remembers = true;
        match shape.as_deref() {
            // The compiler says what is wrong with anything else.
            Some([]) | None => {
                let args = format!("[Literal[{len}]]");
                Ok(self.step("Window_1", &args, written, from))
            }
            Some([columns]) => {
                let args = format!("[Literal[{len}], Literal[{columns}]]");
                Ok(self.step("Window_2", &args, written, from))
            }
            Some(shape) => {
                let message = dimensions("window", "0 or 1", shape.len());
                Err(Diagnostics::one(x.range(), message))
            }
        }
    }

    /// The shape of an argument that has to be an array.
    fn shape(&self, x: &Piece, at: &Expr, name: &str) -> Result<Vec<usize>, Diagnostics> {
        let found = self.type_of(x)?;
        match Ty::of_result(&found.ty) {
            Some(ty) if !ty.is_scalar() => Ok(ty.shape),
            _ => {
                let message = format!("`{name}` takes an array, not `{}`", found.name);
                Err(Diagnostics::one(at.range(), message))
            }
        }
    }

    /// A new field of the state. Its class is in the library.
    fn field(&mut self, class: &'static str, args: &str) -> usize {
        self.library.insert(class);
        self.fields.push(format!("{class}{args}"));
        self.fields.len() - 1
    }

    /// `state.fN.step(x)`, for a new field.
    fn step(&mut self, class: &'static str, args: &str, x: Piece, from: Span) -> Piece {
        let field = self.field(class, args);
        surround(&format!("state.f{field}.step("), x, from)
    }

    fn wrap(&mut self, function: &'static str, x: Piece, from: Span) -> Piece {
        self.library.insert(function);
        surround(&format!("{function}("), x, from)
    }

    /// The source of the module, and where `body` is in it.
    fn source(&self, body: &Piece, returns: &str) -> (String, usize) {
        let mut out = String::new();
        let mut import = |module: &str, names: &BTreeSet<&str>| {
            if !names.is_empty() {
                let names: Vec<_> = names.iter().copied().collect();
                let _ = writeln!(out, "from {module} import {}", names.join(", "));
            }
        };
        import("typing", &BTreeSet::from(["Literal"]));
        import("math", &self.math);
        import(LIBRARY_MODULE, &self.library);
        import(metor_lang::NODES.0, &self.nodes);
        let mut params = vec!["now: Duration".to_string()];
        if !self.fields.is_empty() {
            params.insert(0, "state: mut[State]".into());
            out.push_str("\nclass State:\n");
            for (i, class) in self.fields.iter().enumerate() {
                let _ = writeln!(out, "    f{i}: {class}");
            }
            out.push_str("\n    def __init__(self, seed: u64) -> None:\n");
            for (i, class) in self.fields.iter().enumerate() {
                let seed = if self.random == Some(i) { "seed" } else { "" };
                let _ = writeln!(out, "        self.f{i} = {class}({seed})");
            }
        }
        for (i, input) in self.inputs.iter().enumerate() {
            params.push(format!("in{i}: {}", input.ty.source()));
            if input.timed {
                params.push(format!("in{i}_at: Duration"));
            }
        }
        let params = params.join(", ");
        let node = if self.is_node { "@node\n" } else { "" };
        let _ = write!(
            out,
            "\n@export\n{node}def {ENTRY}({params}) -> {returns}:\n    return (\n"
        );
        let at = out.len();
        // On a line of its own, the text can end in a comment.
        out.push_str(&body.text);
        out.push_str("\n)\n");
        (out, at)
    }

    /// The type of a part of the expression.
    fn type_of(&self, piece: &Piece) -> Result<metor_lang::Returned, Diagnostics> {
        let (source, at) = self.source(piece, "None");
        with_compiler(|compiler| {
            compiler.set_file(MODULE, source);
            if let Some(found) = compiler.returned(MODULE, ENTRY) {
                return Ok(found);
            }
            let (source, _) = self.source(piece, "f64");
            compiler.set_file(MODULE, source);
            Err(self.explain(&compiler.check(), piece, at))
        })
    }

    fn finish(self, body: &Piece, returns: &str, output: Ty) -> Result<Program, Diagnostics> {
        let (source, at) = self.source(body, returns);
        with_compiler(|compiler| {
            compiler.set_file(MODULE, &*source);
            let module = compiler
                .compile(MODULE)
                .map_err(|errors| self.explain(&errors, body, at))?;
            let state = self.state(module.manifest);
            let mut functions = module.manifest.functions.iter();
            let memory = functions
                .find(|function| function.name == ENTRY)
                .and_then(|function| function.memory.as_ref());
            Ok(Program {
                state,
                memory: memory.map(|memory| Memory {
                    constructor: memory.constructor.clone(),
                    bytes: memory.size,
                }),
                remembers: self.remembers,
                output,
                wasm: module.wasm.to_vec(),
                inputs: self.inputs.clone(),
                source: source.clone(),
            })
        })
    }

    fn state(&self, manifest: &Manifest) -> Option<State> {
        if self.fields.is_empty() {
            return None;
        }
        let entry = manifest.functions.iter().find(|f| f.name == ENTRY)?;
        let param = entry.params.first()?;
        let Type::Class(class) = &param.ty else {
            return None;
        };
        Some(State {
            constructor: class.constructor(),
            bytes: param.size,
        })
    }

    /// Puts what the compiler says about the module in terms of what was
    /// typed. The body of the module is at `base`.
    fn explain(&self, errors: &[metor_lang::Diagnostic], body: &Piece, base: usize) -> Diagnostics {
        let whole = Span {
            start: 0,
            end: self.text.len() as u32,
        };
        let explain = |error: &metor_lang::Diagnostic| {
            let inside = error.file == MODULE
                && error.start as usize >= base
                && error.start as usize <= base + body.text.len();
            let span = if inside {
                let start = body.origin(error.start as usize - base);
                // The end is after the last byte, which is the one to find.
                let last = (error.end.max(error.start + 1) - 1) as usize - base;
                let end = body.origin(last.min(body.text.len()));
                let copied = u32::from(end.start == end.end);
                Span {
                    start: start.start,
                    end: (end.end + copied).max(start.start).min(whole.end),
                }
            } else {
                whole
            };
            let mut message = error.message.clone();
            for (i, input) in self.inputs.iter().enumerate() {
                message = message.replace(&format!("`in{i}`"), &format!("`{}`", input.path));
            }
            Diagnostic { span, message }
        };
        if errors.is_empty() {
            return Diagnostics::one(whole, "this does not compile");
        }
        Diagnostics(errors.iter().map(explain).collect())
    }
}

fn window_length(n: &Expr) -> Result<usize, Diagnostics> {
    let len = match n {
        Expr::NumberLiteral(ast::ExprNumberLiteral {
            value: ast::Number::Int(int),
            ..
        }) => int.as_usize(),
        _ => None,
    };
    len.filter(|len| (1..=MAX_WINDOW).contains(len))
        .ok_or_else(|| {
            let message = format!("a window's length is written as a number up to {MAX_WINDOW}");
            Diagnostics::one(n.range(), message)
        })
}

fn surround(before: &str, x: Piece, from: Span) -> Piece {
    let mut piece = Piece::default();
    piece.push(before, from, false);
    piece.append(x);
    piece.push(")", from, false);
    piece
}

fn dimensions(name: &str, wanted: &str, found: usize) -> String {
    format!("`{name}` takes something with {wanted} dimensions, not {found}")
}

/// After how many modules to start again, because the compiler never forgets
/// all of what it interned.
const RENEW_AFTER: u32 = 2_000;

/// Runs `f` with this thread's compiler, which has checked the library
/// already. That is most of the work of compiling an expression, and it
/// happens on every key.
fn with_compiler<R>(f: impl FnOnce(&mut Compiler) -> R) -> R {
    thread_local! {
        static COMPILER: RefCell<Option<(Compiler, u32)>> = const { RefCell::new(None) };
    }
    COMPILER.with_borrow_mut(|slot| {
        // It is only put back if `f` returns.
        let (mut compiler, used) = slot.take().unwrap_or_else(|| {
            let mut compiler = Compiler::default();
            compiler.set_file(LIBRARY_MODULE, LIBRARY);
            compiler.set_file(metor_lang::NODES.0, metor_lang::NODES.1);
            (compiler, 0)
        });
        let result = f(&mut compiler);
        if used < RENEW_AFTER {
            *slot = Some((compiler, used + 1));
        }
        result
    })
}
