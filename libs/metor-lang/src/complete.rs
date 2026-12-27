//! What could be written at a place in the code.
//!
//! Code being typed rarely parses. [`mark`] puts a name where the cursor is and finishes what
//! is unfinished around it, such as an open bracket or an `if` with no body. The compiler then
//! checks that as it does any code, and notes what it knows when it comes to the name.
//!
//! Everything that could stand there is offered. Which of it fits what was typed, and in what
//! order to show it, is for the caller.

use std::ops::Range;
use std::sync::LazyLock;

use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::Compiler;
use crate::compiler::deep;
use crate::db::{SourceFile, defs, resolve};
use crate::lower::{self, Look};
use crate::syntax::{self, ClassKind, Head};
use crate::types::{Ty, class};

/// Stands for what is being typed.
pub const MARKER: &str = "cursor_is_here";

/// What the names that need no import look like.
const STUBS: &str = include_str!("../docs/typeshed/stdlib/builtins.pyi");

/// Names in the stubs that only make them work.
const INTERNAL: [&str; 11] = [
    "object",
    "type",
    "function",
    "ellipsis",
    "BaseException",
    "Exception",
    "staticmethod",
    "classmethod",
    "property",
    "float",
    "int",
];

const STATEMENTS: [&str; 12] = [
    "if", "elif", "else", "for", "while", "match", "case", "return", "break", "continue", "pass",
    "def",
];
const VALUES: [&str; 8] = ["True", "False", "None", "not", "and", "or", "is", "in"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A parameter of the call around the cursor, to be given by name.
    Argument,
    Variable,
    Field,
    Method,
    Function,
    /// A function with `@system`, which only the runtime calls.
    System,
    Class,
    Constant,
    Keyword,
}

/// One thing that could be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub kind: Kind,
    /// Its type, or empty. A function has its `signature` instead.
    pub detail: String,
    /// How to call it, if it can be.
    pub signature: Option<Signature>,
}

impl Item {
    pub fn new(name: impl Into<String>, kind: Kind, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            detail: detail.into(),
            signature: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    pub params: Vec<Parameter>,
    /// Empty if it returns nothing.
    pub returns: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub name: String,
    /// As it is declared, such as `gain: f64 = 1.0`.
    pub text: String,
    /// Can't be given by name.
    pub positional_only: bool,
    /// Can only be given by name.
    pub keyword_only: bool,
}

impl std::fmt::Display for Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<&str> = self.params.iter().map(|param| &*param.text).collect();
        write!(f, "({})", params.join(", "))?;
        match self.returns.is_empty() {
            true => Ok(()),
            false => write!(f, " -> {}", self.returns),
        }
    }
}

/// A call around the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// Where the called name is, such as `x.append`.
    pub callee: Range<usize>,
    /// Where the argument at the cursor starts.
    pub start: usize,
    /// How many arguments come before the one at the cursor.
    pub index: usize,
    /// Its name, if it is given by name.
    pub keyword: Option<String>,
}

impl Call {
    /// Which of `signature`'s parameters is being given.
    pub fn parameter(&self, signature: &Signature) -> Option<usize> {
        let params = &signature.params;
        match &self.keyword {
            Some(name) => params.iter().position(|param| param.name == *name),
            None => {
                let param = params.get(self.index)?;
                (!param.keyword_only).then_some(self.index)
            }
        }
    }
}

/// Where a cursor is, as far as brackets and quotes go.
struct Scan {
    /// The open brackets.
    open: Vec<Open>,
    /// Whether it is in text or a comment.
    quoted: bool,
}

struct Open {
    at: usize,
    bracket: u8,
    commas: usize,
    /// Where the part that the cursor is in starts.
    part: usize,
}

fn scan(before: &str) -> Scan {
    let text = before.as_bytes();
    let mut open: Vec<Open> = Vec::new();
    let mut at = 0;
    while at < text.len() {
        match text[at] {
            b'#' => match before[at..].find('\n') {
                Some(end) => at += end,
                None => return Scan { open, quoted: true },
            },
            quote @ (b'"' | b'\'') => {
                let long = text[at..].starts_with(&[quote; 3]);
                let end = if long { vec![quote; 3] } else { vec![quote] };
                at += end.len();
                loop {
                    match text.get(at) {
                        None => return Scan { open, quoted: true },
                        Some(b'\\') => at += 2,
                        // A line ends text that was not closed.
                        Some(b'\n') if !long => break,
                        Some(_) if text[at..].starts_with(&end) => {
                            at += end.len();
                            break;
                        }
                        Some(_) => at += 1,
                    }
                }
                continue;
            }
            bracket @ (b'(' | b'[' | b'{') => open.push(Open {
                at,
                bracket,
                commas: 0,
                part: at + 1,
            }),
            b')' | b']' | b'}' => drop(open.pop()),
            b',' => {
                if let Some(open) = open.last_mut() {
                    open.commas += 1;
                    open.part = at + 1;
                }
            }
            _ => {}
        }
        at += 1;
    }
    Scan {
        open,
        quoted: false,
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '·')
}

/// The word that ends at `cursor`.
pub fn word(text: &str, cursor: usize) -> Range<usize> {
    let before = &text[..cursor];
    before.trim_end_matches(is_word).len()..cursor
}

/// Whether `cursor` is in text or a comment, where nothing is offered.
pub fn is_quoted(text: &str, cursor: usize) -> bool {
    scan(&text[..cursor]).quoted
}

/// The innermost call whose arguments `cursor` is in.
pub fn call_at(text: &str, cursor: usize) -> Option<Call> {
    let open = scan(&text[..cursor]).open;
    // A list in an argument is still that argument.
    let open = open.iter().rev().find(|open| open.bracket == b'(')?;
    let head = text[..open.at].trim_end_matches(' ');
    let start = head.trim_end_matches(|c| is_word(c) || c == '.').len();
    let callee = start..head.len();
    let line = head[..start].rsplit('\n').next().unwrap_or_default();
    let defines = matches!(line.trim(), "def" | "class" | "async def");
    if callee.is_empty() || defines || head[start..].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let part = &text[open.part..cursor];
    let keyword = part.split_once('=').and_then(|(name, rest)| {
        let name = name.trim();
        let is_name = !name.is_empty() && name.chars().all(is_word);
        (is_name && !rest.starts_with('=')).then(|| name.to_string())
    });
    Some(Call {
        callee,
        start: open.part,
        index: open.commas,
        keyword,
    })
}

/// `text` with [`MARKER`] for the word at `cursor`, and with what is unfinished there finished
/// so that it parses. `None` if nothing can be offered, or if something else is broken.
pub fn mark(text: &str, cursor: usize) -> Option<String> {
    let start = word(text, cursor).start;
    let scan = scan(&text[..start]);
    if scan.quoted || text[start..cursor].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let before = &text[..start];
    // The point of a number, not of a name.
    if before.strip_suffix('.').is_some_and(|number| {
        let word = &number[word(number, number.len())];
        word.starts_with(|c: char| c.is_ascii_digit())
    }) {
        return None;
    }
    let after = text[cursor..].trim_start_matches(is_word);
    let (line, rest) = after.split_at(after.find('\n').unwrap_or(after.len()));
    let closers = scan.open.iter().rev().map(|open| match open.bracket {
        b'(' => ')',
        b'[' => ']',
        _ => '}',
    });
    let closers: String = closers.collect();
    let current = before.rsplit('\n').next().unwrap_or_default();
    let indent = &current[..current.len() - current.trim_start().len()];
    // What follows the statement that the cursor is in, if that is broken too.
    let next = rest.match_indices('\n').map(|(at, _)| &rest[at..]);
    let outside = next
        .clone()
        .find(|rest| rest[1..].starts_with(|c: char| c != ' ' && c != '\n' && c != '\t'));
    let ends = [
        String::new(),
        " else None".into(),
        ":".into(),
        format!(":\n{indent}    pass"),
        format!("\n{indent}def _(): pass"),
        format!("\n{indent}    pass"),
    ];
    let lines = [line, &closers];
    let finished = lines
        .iter()
        .flat_map(|line| ends.iter().map(move |end| format!("{line}{end}")));
    // After an argument given by name only others by name can follow.
    let named = lines.iter().map(|line| format!("=None{line}"));
    let finished: Vec<String> = finished.chain(named).collect();
    [rest, outside.unwrap_or_default(), ""]
        .iter()
        .find_map(|rest| {
            let marked = finished
                .iter()
                .map(|end| format!("{before}{MARKER}{end}{rest}"));
            marked
                .into_iter()
                .find(|marked| ruff_python_parser::parse_module(marked).is_ok())
        })
}

/// What kind of thing belongs where the marker is.
#[derive(Debug, PartialEq)]
enum Spot {
    /// A new name, or something that isn't known here.
    Nothing,
    /// Any name.
    Value {
        /// Whether it starts a statement.
        first: bool,
    },
    Type,
    Decorator,
    /// The name of an argument.
    Argument,
    /// Something of what this is.
    Of(String),
}

struct Finder<'a> {
    text: &'a str,
    spot: Spot,
    in_type: bool,
}

fn bytes(range: TextRange) -> Range<usize> {
    range.start().to_usize()..range.end().to_usize()
}

fn is_marker(expr: &Expr) -> bool {
    matches!(expr, Expr::Name(name) if name.id == MARKER)
}

impl<'a> Visitor<'a> for Finder<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::Expr(e) = stmt
            && is_marker(&e.value)
        {
            self.spot = Spot::Value { first: true };
            return;
        }
        if let Stmt::TypeAlias(alias) = stmt {
            return self.visit_annotation(&alias.value);
        }
        if let Stmt::ClassDef(class) = stmt {
            let bases = class.arguments.iter().flat_map(|args| &args.args);
            if bases.into_iter().any(is_marker) {
                self.spot = Spot::Type;
                return;
            }
        }
        visitor::walk_stmt(self, stmt);
    }

    fn visit_decorator(&mut self, decorator: &'a ast::Decorator) {
        match is_marker(&decorator.expression) {
            true => self.spot = Spot::Decorator,
            false => visitor::walk_decorator(self, decorator),
        }
    }

    fn visit_keyword(&mut self, keyword: &'a ast::Keyword) {
        if keyword.arg.as_ref().is_some_and(|arg| arg == MARKER) {
            self.spot = Spot::Argument;
        }
        visitor::walk_keyword(self, keyword);
    }

    fn visit_annotation(&mut self, expr: &'a Expr) {
        let outer = std::mem::replace(&mut self.in_type, true);
        self.visit_expr(expr);
        self.in_type = outer;
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) if name.id == MARKER => {
                self.spot = match name.ctx {
                    ast::ExprContext::Store => Spot::Nothing,
                    _ if self.in_type => Spot::Type,
                    _ => Spot::Value { first: false },
                };
            }
            Expr::Attribute(attr) if attr.attr.as_str() == MARKER => {
                self.spot = Spot::Of(self.text[bytes(attr.value.range())].to_string());
            }
            _ => visitor::walk_expr(self, expr),
        }
    }
}

fn is_system(f: &ast::StmtFunctionDef) -> bool {
    let mut decorators = f.decorator_list.iter();
    decorators.any(|d| matches!(&d.expression, Expr::Name(name) if name.id == "system"))
}

/// How to call a function, as it is written. A method's `self` and a system's `ctx` are not
/// for its caller.
fn signature(f: &ast::StmtFunctionDef, text: &str) -> Signature {
    let system = is_system(f);
    let mut params = Vec::new();
    let all = &f.parameters;
    let positional = all.posonlyargs.iter().map(|param| (param, true, false));
    let either = all.args.iter().map(|param| (param, false, false));
    let keyword = all.kwonlyargs.iter().map(|param| (param, false, true));
    let given = positional.chain(either).chain(keyword);
    for (ix, (param, positional_only, keyword_only)) in given.enumerate() {
        let name = param.parameter.name.to_string();
        if ix == 0 && (name == "self" || system) {
            continue;
        }
        params.push(Parameter {
            name,
            text: text[bytes(param.range())].to_string(),
            positional_only,
            keyword_only,
        });
    }
    for (rest, keyword_only) in [(&all.vararg, false), (&all.kwarg, true)] {
        if let Some(rest) = rest {
            params.push(Parameter {
                name: String::new(),
                text: text[bytes(rest.range())].to_string(),
                positional_only: true,
                keyword_only,
            });
        }
    }
    let returns = f.returns.as_ref();
    let returns = returns.map(|returns| text[bytes(returns.range())].to_string());
    Signature {
        params,
        returns: returns.filter(|ty| ty != "None").unwrap_or_default(),
    }
}

/// How to make a value of a class.
fn constructor(class: &ast::StmtClassDef, text: &str) -> Signature {
    let init = class.body.iter().find_map(|stmt| match stmt {
        Stmt::FunctionDef(f) if f.name.as_str() == "__init__" => Some(signature(f, text)),
        _ => None,
    });
    let returns = class.name.to_string();
    if let Some(init) = init {
        return Signature { returns, ..init };
    }
    let fields = class.body.iter().filter_map(|stmt| match stmt {
        Stmt::AnnAssign(field) => {
            let name = field.target.as_name_expr()?.id.to_string();
            Some(Parameter {
                name,
                text: text[bytes(field.range())].to_string(),
                positional_only: false,
                keyword_only: false,
            })
        }
        _ => None,
    });
    Signature {
        params: fields.collect(),
        returns,
    }
}

/// What the class called `base` in its declaration is for.
fn base(class: &ast::StmtClassDef) -> &str {
    let bases = class.arguments.iter().flat_map(|args| &args.args);
    let mut names = bases.filter_map(|base| base.as_name_expr());
    names.next().map_or("class", |name| name.id.as_str())
}

/// What the module `text` defines, as others see it. Empty if it doesn't parse.
pub fn definitions(text: &str) -> Vec<Item> {
    match ruff_python_parser::parse_module(text) {
        Ok(parsed) => outline(parsed.suite(), text),
        Err(_) => Vec::new(),
    }
}

/// The definitions in `body`, as others see them.
fn outline(body: &[Stmt], text: &str) -> Vec<Item> {
    let items = body.iter().filter_map(|stmt| {
        Some(match stmt {
            Stmt::FunctionDef(f) => Item {
                signature: Some(signature(f, text)),
                ..Item::new(
                    f.name.as_str(),
                    if is_system(f) {
                        Kind::System
                    } else {
                        Kind::Function
                    },
                    "",
                )
            },
            Stmt::ClassDef(class) => {
                let of = base(class);
                let made = (of != "Enum" && of != "IntEnum").then(|| constructor(class, text));
                Item {
                    signature: made,
                    ..Item::new(class.name.as_str(), Kind::Class, of)
                }
            }
            Stmt::TypeAlias(alias) => {
                let of = &text[bytes(alias.value.range())];
                Item::new(alias.name.as_name_expr()?.id.as_str(), Kind::Class, of)
            }
            Stmt::Assign(a) => {
                let name = a.targets.first()?.as_name_expr()?;
                Item::new(name.id.as_str(), Kind::Constant, "")
            }
            Stmt::AnnAssign(a) => {
                let ty = &text[bytes(a.annotation.range())];
                Item::new(a.target.as_name_expr()?.id.as_str(), Kind::Constant, ty)
            }
            _ => return None,
        })
    });
    items.filter(|item| item.name != MARKER).collect()
}

struct Stubs {
    body: Vec<Stmt>,
    items: Vec<Item>,
}

static BUILTINS: LazyLock<Stubs> = LazyLock::new(|| {
    let parsed = ruff_python_parser::parse_unchecked_source(STUBS, ast::PySourceType::Stub);
    let body = parsed.into_suite().into_iter().collect::<Vec<_>>();
    let mut items: Vec<Item> = Vec::new();
    for mut item in outline(&body, STUBS) {
        let internal = item.name.starts_with('_') || INTERNAL.contains(&&*item.name);
        // Overloads say the same in other words.
        if internal || items.iter().any(|other| other.name == item.name) {
            continue;
        }
        if item.kind == Kind::Class {
            // How a number or list is made isn't in its fields.
            item.signature = None;
            if item.detail.starts_with('_') || item.detail == "class" {
                item.detail.clear();
            }
        }
        items.push(item);
    }
    Stubs { body, items }
});

/// Whether a built-in is written before a definition, and not in one.
fn is_decorator(name: &str) -> bool {
    matches!(
        name,
        "system" | "derive" | "extern" | "message" | "mut" | "own" | "dataclass"
    )
}

/// What a value of the built-in class `name` has.
fn stub_members(name: &str) -> Vec<Item> {
    let mut left = vec![name];
    let mut members: Vec<Item> = Vec::new();
    while let Some(name) = left.pop() {
        let classes = BUILTINS
            .body
            .iter()
            .filter_map(|stmt| stmt.as_class_def_stmt());
        for class in classes.filter(|class| class.name.as_str() == name) {
            for mut item in outline(&class.body, STUBS) {
                let known = members.iter().any(|member| member.name == item.name);
                if known || item.name.starts_with('_') {
                    continue;
                }
                item.kind = match item.kind {
                    Kind::Function => Kind::Method,
                    _ => Kind::Field,
                };
                members.push(item);
            }
            for base in class.arguments.iter().flat_map(|args| &args.args) {
                match base {
                    Expr::Name(base) => left.push(&base.id),
                    Expr::Subscript(base) => {
                        left.extend(base.value.as_name_expr().map(|name| name.id.as_str()));
                    }
                    _ => {}
                }
            }
        }
    }
    members
}

impl Compiler {
    /// Everything that could be written at [`MARKER`] in the module `name`, which is best made
    /// with [`mark`].
    pub fn complete(&self, name: &str) -> Vec<Item> {
        let Some(file) = self.find_file(name) else {
            return Vec::new();
        };
        deep(|| self.complete_in(file))
    }

    /// How to call what the call around [`MARKER`] in the module `name` calls.
    pub fn signature_at(&self, name: &str) -> Option<Signature> {
        let file = self.find_file(name)?;
        let text = file.text(&self.db);
        let at = text.find(MARKER)?;
        let call = call_at(text, at)?;
        deep(|| self.signature_in(file, &text[call.callee], at))
    }

    fn complete_in(&self, file: SourceFile) -> Vec<Item> {
        let text = file.text(&self.db);
        let Some(at) = text.find(MARKER) else {
            return Vec::new();
        };
        let Ok(parsed) = ruff_python_parser::parse_module(text) else {
            return Vec::new();
        };
        let body = parsed.suite();
        let mut finder = Finder {
            text,
            spot: Spot::Nothing,
            in_type: false,
        };
        finder.visit_body(body);
        let first = match finder.spot {
            Spot::Nothing => return Vec::new(),
            Spot::Of(base) => return self.members(file, at, &base),
            Spot::Type => {
                let mut items = outline(body, text);
                items.extend(BUILTINS.items.iter().cloned());
                items.retain(|item| item.kind == Kind::Class);
                // Naming one doesn't make one.
                items.iter_mut().for_each(|item| item.signature = None);
                items.push(Item::new("Literal", Kind::Class, ""));
                items.push(Item::new("None", Kind::Keyword, ""));
                return items;
            }
            Spot::Decorator => {
                let mut items = BUILTINS.items.clone();
                items.retain(|item| is_decorator(&item.name));
                items.iter_mut().for_each(|item| item.signature = None);
                return items;
            }
            Spot::Argument => None,
            Spot::Value { first } => Some(first),
        };

        let mut items = Vec::new();
        if let Some(call) = call_at(text, at)
            && call.keyword.is_none()
            && let Some(signature) = self.signature_in(file, &text[call.callee.clone()], at)
        {
            items.extend(arguments(&signature, &call, &text[..at]));
        }
        let Some(first) = first else {
            return items;
        };
        let look = self.look(file, at, None);
        for (name, ty) in look.scope {
            items.push(Item::new(name, Kind::Variable, ty));
        }
        if let Some(ctx) = look.ctx {
            items.push(Item::new(ctx, Kind::Variable, "Ctx"));
        }
        let mut names = outline(body, text);
        names.extend(BUILTINS.items.iter().cloned());
        for item in names {
            // A local hides what has its name.
            let hidden = |other: &Item| other.kind != Kind::Argument && other.name == item.name;
            if !items.iter().any(hidden) && !is_decorator(&item.name) {
                items.push(item);
            }
        }
        let statements = STATEMENTS.iter().filter(|_| first);
        let keywords = statements.chain(&VALUES);
        items.extend(keywords.map(|word| Item::new(*word, Kind::Keyword, "")));
        items
    }

    /// How to call `callee`, as written at `at`.
    fn signature_in(&self, file: SourceFile, callee: &str, at: usize) -> Option<Signature> {
        let items = match callee.rsplit_once('.') {
            // The marker is in the arguments, so ask what it would see before them.
            Some((base, _)) => self.members(file, at, base),
            None => {
                let text = file.text(&self.db);
                let parsed = ruff_python_parser::parse_module(text).ok()?;
                let mut items = outline(parsed.suite(), text);
                items.extend(BUILTINS.items.iter().cloned());
                items
            }
        };
        let name = callee.rsplit('.').next()?;
        items.into_iter().find(|item| item.name == name)?.signature
    }

    /// What is known at `at`, and the type of `base` there.
    fn look(&self, file: SourceFile, at: usize, base: Option<&str>) -> Look<'_> {
        let db = &self.db;
        let defs = defs(db, file).iter();
        let around = defs.filter(|def| def.start(db) as usize <= at);
        // A method starts after its class.
        let around = around.max_by_key(|def| def.start(db));
        let Some(def) = around else {
            return Look::default();
        };
        let base = base.and_then(|base| {
            let file = syntax::parse(&format!("base = ({base})"));
            match file.definitions.into_iter().next()?.head {
                Head::Const { value, .. } => Some(value),
                _ => None,
            }
        });
        lower::look(db, *def, at as u32 - def.start(db), base)
    }

    /// What `base` has, when it is looked at from `at`.
    fn members(&self, file: SourceFile, at: usize, base: &str) -> Vec<Item> {
        let db = &self.db;
        let look = self.look(file, at, Some(base));
        if look.ctx.as_deref() == Some(base) {
            let mut items = vec![Item::new("now", Kind::Field, "Timestamp")];
            if let Some(state) = &look.state {
                items.push(Item::new("state", Kind::Field, state.clone()));
            }
            return items;
        }
        let ty = match look.of {
            Some(Ty::Option(inner)) => Some(*inner),
            ty => ty,
        };
        match ty {
            Some(Ty::Struct(def)) => {
                let fields = class(db, def).fields.iter();
                let mut items: Vec<Item> = fields
                    .map(|field| Item::new(&field.name, Kind::Field, field.ty.display(db)))
                    .collect();
                let text = def.file(db).text(db);
                let parsed = ruff_python_parser::parse_module(text);
                let body = parsed.iter().flat_map(|parsed| parsed.suite());
                let mut classes = body.filter_map(|stmt| stmt.as_class_def_stmt());
                let class = classes.find(|class| class.name.as_str() == def.name(db));
                let members = class.map(|class| outline(&class.body, text));
                let members = members.into_iter().flatten();
                items.extend(members.filter_map(|item| {
                    let method = item.kind == Kind::Function && !item.name.starts_with("__");
                    method.then_some(Item {
                        kind: Kind::Method,
                        ..item
                    })
                }));
                return items;
            }
            Some(Ty::FixedList(..)) => return stub_members("FixedList"),
            Some(Ty::Matrix(..)) => return stub_members("Matrix"),
            Some(Ty::Error) | None => {}
            Some(_) => return Vec::new(),
        }
        if look.scope.iter().any(|(name, _)| name == base) {
            return Vec::new();
        }
        if let Some(def) = resolve(db, file, base.to_string()) {
            return match def.head(db) {
                Head::Class(head) if head.kind == ClassKind::Enum => {
                    let members = class(db, def).members.iter();
                    members
                        .map(|(name, value)| Item::new(name, Kind::Field, format!("= {value}")))
                        .collect()
                }
                _ => Vec::new(),
            };
        }
        match base {
            "log" => stub_members("_Log"),
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                stub_members(base)
            }
            _ => Vec::new(),
        }
    }
}

/// The parameters of `signature` that `call` can still give by name, where `before` is the code
/// up to the cursor.
pub fn arguments(signature: &Signature, call: &Call, before: &str) -> Vec<Item> {
    let given = &before[call.callee.end.min(before.len())..];
    let is_given = |name: &str| {
        let mut found = given.match_indices(name);
        found.any(|(at, _)| {
            let rest = given[at + name.len()..].trim_start();
            !given[..at].ends_with(is_word) && rest.starts_with('=') && !rest.starts_with("==")
        })
    };
    // Those before the cursor were given by place, unless some were given by name.
    let by_place = if given.contains('=') { 0 } else { call.index };
    let params = signature.params.iter().skip(by_place);
    let named = params
        .filter(|param| !param.positional_only && !param.name.is_empty())
        .filter(|param| !is_given(&param.name));
    let items = named.map(|param| {
        let ty = param.text[param.name.len()..].trim_start_matches([':', ' ']);
        Item::new(&param.name, Kind::Argument, ty)
    });
    items.collect()
}
