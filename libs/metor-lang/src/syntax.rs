//! Our own syntax tree, with positions relative to the enclosing definition.
//!
//! Ruff's tree holds absolute positions, so a line added at the top of a file
//! changes every node below it. This tree does not change, so Salsa can keep
//! everything computed from it. Building it also refuses syntax the language
//! does not have, so later stages never see that syntax.

use ruff_python_ast as ast;
use ruff_text_size::{Ranged, TextRange};
use salsa::SalsaValue;

/// A byte range, relative to the start of a definition unless noted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) struct Span {
    pub start: u32,
    pub end: u32,
}

/// One reason a definition was refused. An empty span means the whole of it.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Error {
    pub span: Span,
    pub message: String,
}

/// A float constant, equal to another only if their bits are.
///
/// Salsa keeps what it compiled before if a value is equal to the last one, so
/// `0.0` and `-0.0` must differ here, and a NaN must equal itself.
#[derive(Clone, Copy, Debug, SalsaValue)]
pub(crate) struct Real(pub f64);

impl PartialEq for Real {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for Real {}

/// How deeply the parts of a definition can be nested. Each term of a sum,
/// `elif`, and `case` counts, because what follows it is nested in it.
///
/// Later stages recurse this deeply, which [`deep`](crate::compiler::deep)
/// makes room for.
pub(crate) const MAX_DEPTH: u32 = 4_000;

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Expr {
    pub span: Span,
    pub kind: ExprKind,
}

/// A part of an f-string.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Part {
    Text(String),
    /// A value, and what follows its `:`.
    Value(Expr, String),
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum ExprKind {
    Int(i128),
    Float(Real),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    /// `f".."`
    Format(Vec<Part>),
    None,
    Name(String),
    Attr(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `a:b` between brackets.
    Slice(Option<Box<Expr>>, Option<Box<Expr>>),
    /// `a, b`, or the arguments of a type.
    Tuple(Vec<Expr>),
    /// `[a, b]`, which makes an array or a `FixedList`.
    List(Vec<Expr>),
    Call(Box<Expr>, Vec<Arg>),
    Neg(Box<Expr>),
    /// `+x`, which is `x`.
    Plus(Box<Expr>),
    /// `~x`
    Invert(Box<Expr>),
    Not(Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Compare(CompareOp, Box<Expr>, Box<Expr>),
    /// `a < b < c`, which has at least two links.
    Chain(Box<Expr>, Vec<(CompareOp, Expr)>),
    /// `part in whole`, or `part not in whole` when `negated`.
    In {
        part: Box<Expr>,
        whole: Box<Expr>,
        negated: bool,
    },
    /// `x is None`, or `x is not None` when `negated`.
    IsNone {
        value: Box<Expr>,
        negated: bool,
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    If {
        test: Box<Expr>,
        then: Box<Expr>,
        orelse: Box<Expr>,
    },
    /// Already reported.
    Error,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Arg {
    pub name: Option<String>,
    pub value: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum BinaryOp {
    Add,
    Sub,
    Mul,
    MatMul,
    Div,
    FloorDiv,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Pow,
}

impl BinaryOp {
    pub(crate) fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::MatMul => "@",
            BinaryOp::Div => "/",
            BinaryOp::FloorDiv => "//",
            BinaryOp::Mod => "%",
            BinaryOp::BitAnd => "&",
            BinaryOp::BitOr => "|",
            BinaryOp::BitXor => "^",
            BinaryOp::Shl => "<<",
            BinaryOp::Shr => ">>",
            BinaryOp::Pow => "**",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Stmt {
    pub span: Span,
    pub kind: StmtKind,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum StmtKind {
    /// `target = value`, or `target: ty = value`.
    Assign {
        target: Expr,
        ty: Option<Expr>,
        value: Expr,
    },
    /// `target: ty`, which gives no value yet.
    Declare {
        target: Expr,
        ty: Expr,
    },
    /// `target op= value` (evaluates `target` once).
    AugAssign {
        target: Expr,
        op: BinaryOp,
        value: Expr,
    },
    Expr(Expr),
    Return(Option<Expr>),
    If {
        test: Expr,
        then: Vec<Stmt>,
        orelse: Vec<Stmt>,
    },
    While {
        test: Expr,
        body: Vec<Stmt>,
    },
    For {
        target: Expr,
        iter: Expr,
        body: Vec<Stmt>,
    },
    Match {
        subject: Expr,
        cases: Vec<Case>,
    },
    /// `with value as name:`
    With {
        value: Expr,
        name: Option<(String, Span)>,
        body: Vec<Stmt>,
    },
    Break,
    Continue,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Case {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Pattern {
    pub span: Span,
    pub kind: PatternKind,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum PatternKind {
    Wildcard,
    Capture(String),
    None,
    /// A literal, or an enum's member.
    Value(Expr),
    /// `Name(a, b=c)`.
    Class(String, Vec<(Option<String>, Pattern)>),
    Or(Vec<Pattern>),
    As(Box<Pattern>, String),
    /// Already reported.
    Error,
}

/// What other definitions can see of a definition.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Head {
    Function(FunctionHead),
    Class(ClassHead),
    Const {
        ty: Option<Expr>,
        value: Expr,
    },
    /// `type Name = ..`.
    Alias(Expr),
}

/// What a method does with `self`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Receiver {
    /// What its type says: `mut[Self]`, `own[Self]`, or a borrow without one.
    Typed,
    /// `__init__`, which is handed memory to fill.
    Init,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct FunctionHead {
    /// Those that only [`export`](crate::db::export) can make sense of.
    pub decorators: Vec<Decorator>,
    /// Set for a method, whose name is `Class.method` and whose first
    /// parameter is `self`.
    pub receiver: Option<Receiver>,
    /// A method's start with those of its class.
    pub generics: Vec<TypeParam>,
    /// How many of those are the class's, which reports what is wrong with them.
    pub inherited: usize,
    /// `library.function`, from `@extern`.
    pub external: Option<String>,
    pub params: Vec<Param>,
    pub returns: Option<Expr>,
}

/// `@export`, `@export("tag")`, or a name that a module gives to the latter.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Decorator {
    pub name: String,
    pub tag: Option<String>,
    pub span: Span,
}

/// What a generic function or class is generic over.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct TypeParam {
    pub name: String,
    pub bound: Bound,
    /// What a class's is if nothing says.
    pub default: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Bound {
    /// `T`: any type.
    Any,
    /// `T: (f32, f64)`.
    OneOf(Vec<Expr>),
    /// `T: Frame`: a class that extends this one.
    Extends(Box<Expr>),
    /// `N: int`: a size, such as `Literal[3]`.
    Size,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Param {
    pub name: String,
    pub span: Span,
    pub ty: Option<Expr>,
    pub default: Option<Expr>,
    pub positional_only: bool,
    pub keyword_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum ClassKind {
    /// It is made from its fields.
    Dataclass,
    /// Its own `__init__` makes it, or only a host does.
    Plain,
    Enum,
}

/// `@dataclass_transform(...)` metadata attached to a base class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct DataclassTransform {
    pub kw_only_default: bool,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct ClassHead {
    /// What its own decorators and base say. One of its bases may carry
    /// `dataclass_transform`, making subclasses dataclasses as well.
    pub kind: ClassKind,
    pub base: Option<Expr>,
    /// Present if decorated with `@dataclass_transform(..)`.
    pub dataclass_transform: Option<DataclassTransform>,
    pub generics: Vec<TypeParam>,
    /// The span of `@derive(Copy)`.
    pub copy: Option<Span>,
    /// Fields, or an enum's members.
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Field {
    pub name: String,
    pub span: Span,
    pub ty: Option<Expr>,
    pub default: Option<Expr>,
}

/// A top-level definition, before Salsa tracks it.
#[derive(Debug)]
pub(crate) struct Definition {
    pub name: String,
    /// Where the definition starts in its file.
    pub start: u32,
    pub name_span: Span,
    /// A function's docstring, or empty.
    pub doc: String,
    pub head: Head,
    pub body: Vec<Stmt>,
    pub errors: Vec<Error>,
}

/// A name bound by `from module import name as local`.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Import {
    pub local: String,
    pub module: String,
    pub name: String,
    /// Absolute.
    pub span: Span,
}

/// Everything at the top level of a file. Its own errors are absolute.
#[derive(Debug, Default)]
pub(crate) struct File {
    pub definitions: Vec<Definition>,
    pub imports: Vec<Import>,
    pub errors: Vec<Error>,
}

/// Parses `text`, refusing what the language does not have.
pub(crate) fn parse(text: &str) -> File {
    let parsed = ruff_python_parser::parse_unchecked_source(text, ast::PySourceType::Python);
    let mut file = File::default();
    for error in parsed.errors() {
        file.errors.push(Error {
            span: relative(error.location, 0),
            message: error.error.to_string(),
        });
    }
    // A broken tree would only repeat the parser's errors in other words.
    if !file.errors.is_empty() {
        return file;
    }
    for (i, stmt) in parsed.syntax().body.iter().enumerate() {
        file.top_level(stmt, i == 0);
    }
    file
}

fn relative(range: TextRange, base: u32) -> Span {
    Span {
        start: u32::from(range.start()).saturating_sub(base),
        end: u32::from(range.end()).saturating_sub(base),
    }
}

/// The docstring that starts `body`, without the indentation of its lines.
fn docstring(body: &[ast::Stmt]) -> String {
    let Some(ast::Stmt::Expr(e)) = body.first() else {
        return String::new();
    };
    let Some(text) = e.value.as_string_literal_expr() else {
        return String::new();
    };
    let lines = text.value.to_str().trim().lines().map(str::trim);
    lines.collect::<Vec<_>>().join("\n")
}

fn is_string(stmt: &ast::Stmt) -> bool {
    matches!(stmt, ast::Stmt::Expr(e) if e.value.is_string_literal_expr())
}

impl File {
    fn top_level(&mut self, stmt: &ast::Stmt, first: bool) {
        let start = u32::from(stmt.range().start());
        let mut builder = AstBuilder {
            base: start,
            depth: 0,
            too_deep: false,
            errors: Vec::new(),
        };
        let name_span = match stmt {
            ast::Stmt::FunctionDef(f) => builder.span(&f.name),
            ast::Stmt::ClassDef(c) => builder.span(&c.name),
            _ => builder.span(stmt),
        };
        let (name, head, body) = match stmt {
            ast::Stmt::FunctionDef(f) => {
                let head = Head::Function(builder.function_head(f, None));
                (f.name.to_string(), head, builder.body(&f.body))
            }
            ast::Stmt::ClassDef(c) => {
                let class_head = builder.class(c);
                if class_head.kind != ClassKind::Enum {
                    for method in c.body.iter().filter_map(ast::Stmt::as_function_def_stmt) {
                        self.method(&c.name, &class_head.generics, method);
                    }
                }
                (c.name.to_string(), Head::Class(class_head), Vec::new())
            }
            ast::Stmt::AnnAssign(a) if a.target.is_name_expr() => match &a.value {
                Some(value) => {
                    let ty = Some(builder.expr(&a.annotation));
                    let value = builder.expr(value);
                    (
                        ident_name(&a.target).unwrap_or_default().into(),
                        Head::Const { ty, value },
                        Vec::new(),
                    )
                }
                None => {
                    return self.errors.push(Error {
                        span: relative(stmt.range(), 0),
                        message: "a constant needs a value".into(),
                    });
                }
            },
            ast::Stmt::Assign(a) if matches!(&a.targets[..], [t] if t.is_name_expr()) => {
                let value = builder.expr(&a.value);
                (
                    ident_name(&a.targets[0]).unwrap_or_default().into(),
                    Head::Const { ty: None, value },
                    Vec::new(),
                )
            }
            ast::Stmt::TypeAlias(alias) => {
                if let Some(params) = &alias.type_params {
                    builder.error(&**params, "generic types are not supported yet");
                }
                let ty = builder.expr(&alias.value);
                (
                    ident_name(&alias.name).unwrap_or_default().into(),
                    Head::Alias(ty),
                    Vec::new(),
                )
            }
            ast::Stmt::ImportFrom(import) => return self.import(import),
            _ if first && is_string(stmt) => return,
            _ => {
                return self.errors.push(Error {
                    span: relative(stmt.range(), 0),
                    message:
                        "only imports, constants, types, classes, and functions can be at the \
                              top level"
                            .into(),
                });
            }
        };
        self.definitions.push(Definition {
            name,
            start,
            name_span,
            doc: match stmt {
                ast::Stmt::FunctionDef(f) => docstring(&f.body),
                _ => String::new(),
            },
            head,
            body,
            errors: builder.errors,
        });
    }

    fn method(&mut self, class: &str, generics: &[TypeParam], f: &ast::StmtFunctionDef) {
        let start = u32::from(f.range().start());
        let mut builder = AstBuilder {
            base: start,
            depth: 0,
            too_deep: false,
            errors: Vec::new(),
        };
        self.definitions.push(Definition {
            name: format!("{class}.{}", f.name),
            start,
            name_span: builder.span(&f.name),
            doc: docstring(&f.body),
            head: Head::Function(builder.function_head(f, Some(generics))),
            body: builder.body(&f.body),
            errors: builder.errors,
        });
    }

    fn import(&mut self, import: &ast::StmtImportFrom) {
        let module = match &import.module {
            Some(module) if import.level == 0 => module.to_string(),
            _ => {
                return self.errors.push(Error {
                    span: relative(import.range, 0),
                    message: "relative imports are not supported".into(),
                });
            }
        };
        for alias in &import.names {
            if alias.name.as_str() == "*" {
                self.errors.push(Error {
                    span: relative(alias.range, 0),
                    message: "wildcard imports (`*`) are not supported".into(),
                });
                continue;
            }
            self.imports.push(Import {
                local: alias.asname.as_ref().unwrap_or(&alias.name).to_string(),
                module: module.clone(),
                name: alias.name.to_string(),
                span: relative(alias.range, 0),
            });
        }
    }
}

fn ident_name(expr: &ast::Expr) -> Option<&str> {
    expr.as_name_expr().map(|n| n.id.as_str())
}

struct AstBuilder {
    base: u32,
    /// Current nesting depth, bounded by [`MAX_DEPTH`].
    depth: u32,
    /// Whether the nesting limit error has already been reported.
    too_deep: bool,
    errors: Vec<Error>,
}

impl AstBuilder {
    fn span(&self, node: &impl Ranged) -> Span {
        relative(node.range(), self.base)
    }

    /// Goes one level deeper, or reports that this is too deep. The caller
    /// restores `depth`, even then.
    fn deeper(&mut self, node: &impl Ranged) -> bool {
        self.depth += 1;
        if self.depth > MAX_DEPTH && !self.too_deep {
            self.too_deep = true;
            self.error(node, "this is nested too deeply; split it up");
        }
        self.depth <= MAX_DEPTH
    }

    fn error(&mut self, node: &impl Ranged, message: impl Into<String>) {
        let span = self.span(node);
        self.errors.push(Error {
            span,
            message: message.into(),
        });
    }

    /// Lowers a function or method header; `class_generics` holds the enclosing
    /// class's type parameters when lowering a method.
    fn function_head(
        &mut self,
        f: &ast::StmtFunctionDef,
        class_generics: Option<&[TypeParam]>,
    ) -> FunctionHead {
        let method = class_generics.is_some();
        let mut decorators = Vec::new();
        let mut external = None;
        let is_init = method && f.name.as_str() == "__init__";
        let mut receiver = if is_init {
            Some(Receiver::Init)
        } else {
            method.then_some(Receiver::Typed)
        };
        for decorator in &f.decorator_list {
            if is_init {
                self.error(decorator, "`__init__` always writes to `self`");
                continue;
            }
            if let ast::Expr::Call(call) = &decorator.expression
                && ident_name(&call.func) == Some("extern")
                && !method
            {
                if external.is_some() {
                    self.error(decorator, "duplicate `@extern` decorator");
                } else {
                    external = self.external(call, f);
                }
                continue;
            }
            if let ast::Expr::Call(call) = &decorator.expression
                && ident_name(&call.func) == Some("export")
                && !method
            {
                let tag = match &call.arguments.args[..] {
                    [ast::Expr::StringLiteral(tag)] if call.arguments.keywords.is_empty() => {
                        Some(tag.value.to_str().into())
                    }
                    _ => {
                        self.error(call, "say what this is, as in `@export(\"task\")`");
                        continue;
                    }
                };
                decorators.push(Decorator {
                    name: "export".into(),
                    tag,
                    span: self.span(decorator),
                });
                continue;
            }
            match (ident_name(&decorator.expression), method) {
                (Some("staticmethod"), true) => receiver = None,
                (Some(name @ ("mut" | "own" | "new")), _) => {
                    let message = format!("not a decorator; write `self: {name}[Self]`");
                    self.error(decorator, message);
                }
                (Some("export"), true) => self.error(decorator, "a method cannot be exported"),
                (Some("node"), true) => {
                    self.error(decorator, "a method cannot be a node; `self` can remember");
                }
                (Some(name), false) => decorators.push(Decorator {
                    name: name.into(),
                    tag: None,
                    span: self.span(decorator),
                }),
                _ => self.error(decorator, "unknown decorator"),
            }
        }
        if f.is_async {
            self.error(&f.name, "`async` is not supported");
        }
        let class_generics = class_generics.unwrap_or_default();
        let mut generics = if receiver.is_some() {
            class_generics.to_vec()
        } else {
            Vec::new()
        };
        let inherited = generics.len();
        match &f.type_params {
            Some(params) if receiver == Some(Receiver::Init) => {
                self.error(&**params, "an `__init__` cannot be generic");
            }
            Some(params) => {
                self.type_params(params, &mut generics);
                if generics[inherited..]
                    .iter()
                    .any(|param| param.default.is_some())
                {
                    let message = "only a class's type parameters can have defaults";
                    self.error(&**params, message);
                }
            }
            None => {}
        }
        let p = &f.parameters;
        let is_exit = method && f.name.as_str() == "__exit__";
        for extra in [&p.vararg, &p.kwarg].into_iter().flatten() {
            let note = extra.annotation.as_deref();
            let ignored = extra.name.as_str() == "_"
                && matches!(note, Some(ast::Expr::Name(name)) if name.id.as_str() == "object")
                && p.kwarg.is_none();
            if is_exit {
                // Python passes three arguments about an exception.
                if !ignored {
                    self.error(&**extra, "`__exit__` takes `self` and `*_: object`");
                }
            } else {
                self.error(&**extra, "`*args` and `**kwargs` are not supported");
            }
        }
        let posonly = p.posonlyargs.iter().map(|p| (p, true, false));
        let regular = p.args.iter().map(|p| (p, false, false));
        let kwonly = p.kwonlyargs.iter().map(|p| (p, false, true));
        let params: Vec<Param> = posonly
            .chain(regular)
            .chain(kwonly)
            .map(|(p, positional_only, keyword_only)| Param {
                name: p.parameter.name.to_string(),
                span: self.span(&p.parameter),
                ty: p.parameter.annotation.as_deref().map(|e| self.expr(e)),
                default: p.default.as_deref().map(|e| self.expr(e)),
                positional_only,
                keyword_only,
            })
            .collect();
        let mut head = FunctionHead {
            decorators,
            receiver,
            generics,
            inherited,
            external,
            params,
            returns: f.returns.as_deref().map(|e| self.expr(e)),
        };
        if method && receiver.is_none() {
            let own = &head.generics;
            let types = head.params.iter_mut().filter_map(|param| param.ty.as_mut());
            for ty in types.chain(&mut head.returns) {
                self.refuse_class_params(ty, class_generics, own);
            }
        }
        head
    }

    /// Reports where a static method's types name its class's type parameters
    /// (unless shadowed by the static method's own type parameters).
    fn refuse_class_params(
        &mut self,
        ty: &mut Expr,
        class_generics: &[TypeParam],
        own_generics: &[TypeParam],
    ) {
        match &mut ty.kind {
            ExprKind::Name(name)
                if class_generics.iter().any(|param| param.name == *name)
                    && !own_generics.iter().any(|param| param.name == *name) =>
            {
                let message = format!(
                    "a static method cannot use its class's `{name}`; give it its own, as in \
                     `def f[U](..)`"
                );
                self.errors.push(Error {
                    span: ty.span,
                    message,
                });
                ty.kind = ExprKind::Error;
            }
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                self.refuse_class_params(a, class_generics, own_generics);
                self.refuse_class_params(b, class_generics, own_generics);
            }
            ExprKind::Tuple(all) => {
                for ty in all {
                    self.refuse_class_params(ty, class_generics, own_generics);
                }
            }
            _ => {}
        }
    }

    /// Reads `@extern("library.function")`.
    fn external(&mut self, call: &ast::ExprCall, f: &ast::StmtFunctionDef) -> Option<String> {
        let is_empty = |stmt| is_string(stmt) || is_ellipsis(stmt);
        if !f.body.iter().all(is_empty) {
            self.error(&f.name, "an extern function's body is `...`");
        }
        let name = match &call.arguments.args[..] {
            [ast::Expr::StringLiteral(name)] if call.arguments.keywords.is_empty() => {
                Some(name.value.to_str())
            }
            _ => None,
        };
        let name = name.filter(|name| name.split_once('.').is_some());
        if name.is_none() {
            let message = "name a library and a function, as in `@extern(\"nox.inverse\")`";
            self.error(call, message);
        }
        name.map(Into::into)
    }

    /// Adds `params` to `all`, which are in scope already.
    fn type_params(&mut self, params: &ast::TypeParams, all: &mut Vec<TypeParam>) {
        for param in params.iter() {
            let Some(found) = self.type_param(param) else {
                continue;
            };
            if all.iter().any(|other| other.name == found.name) {
                self.error(param, format!("`{}` is declared twice", found.name));
                continue;
            }
            all.push(found);
        }
    }

    fn type_param(&mut self, param: &ast::TypeParam) -> Option<TypeParam> {
        let ast::TypeParam::TypeVar(var) = param else {
            self.error(param, "only types and sizes can be generic");
            return None;
        };
        let bound = match var.bound.as_deref() {
            None => Bound::Any,
            Some(ast::Expr::Tuple(all)) if all.elts.is_empty() => {
                self.error(param, "list at least one type in a type parameter bound");
                return None;
            }
            Some(ast::Expr::Tuple(all)) => {
                Bound::OneOf(all.elts.iter().map(|ty| self.expr(ty)).collect())
            }
            Some(bound) if ident_name(bound) == Some("int") => Bound::Size,
            Some(bound) => Bound::Extends(Box::new(self.expr(bound))),
        };
        Some(TypeParam {
            name: var.name.to_string(),
            bound,
            default: var.default.as_deref().map(|e| self.expr(e)),
        })
    }

    fn class(&mut self, c: &ast::StmtClassDef) -> ClassHead {
        let mut dataclass = false;
        let mut dataclass_transform = None;
        let mut copy = None;
        for decorator in &c.decorator_list {
            match &decorator.expression {
                ast::Expr::Name(n) if n.id == "dataclass" => dataclass = true,
                ast::Expr::Call(call)
                    if ident_name(&call.func) == Some("derive")
                        && call.arguments.keywords.is_empty()
                        && matches!(&call.arguments.args[..], [a] if ident_name(a) == Some("Copy")) =>
                {
                    copy = Some(self.span(decorator));
                }
                ast::Expr::Call(call) if ident_name(&call.func) == Some("dataclass_transform") => {
                    let kw_only_default =
                        match (&call.arguments.args[..], &call.arguments.keywords[..]) {
                            ([], []) => Some(false),
                            ([], [k]) if k.arg.as_deref() == Some("kw_only_default") => {
                                k.value.as_boolean_literal_expr().map(|value| value.value)
                            }
                            _ => None,
                        };
                    if let Some(kw_only_default) = kw_only_default {
                        dataclass_transform = Some(DataclassTransform { kw_only_default });
                    } else {
                        self.error(call, "this only takes `kw_only_default=True` or `False`");
                    }
                }
                ast::Expr::Name(n) if n.id == "export" => {
                    self.error(decorator, "only a function can be exported");
                }
                _ => self.error(decorator, "unknown decorator"),
            }
        }
        let mut generics = Vec::new();
        if let Some(params) = &c.type_params {
            self.type_params(params, &mut generics);
        }
        if let Some(args) = c.arguments.as_deref() {
            for kw in &args.keywords {
                self.error(kw, "class keyword arguments are not supported");
            }
        }
        let bases = c.arguments.as_deref().map_or(&[][..], |a| &a.args);
        if let [_, second, ..] = bases {
            self.error(second, "a class has at most one base");
        }
        let is_enum = bases
            .first()
            .is_some_and(|base| ident_name(base) == Some("Enum"));
        let kind = if is_enum {
            ClassKind::Enum
        } else if dataclass {
            ClassKind::Dataclass
        } else {
            ClassKind::Plain
        };
        let base = bases
            .first()
            .filter(|_| !is_enum)
            .map(|base| self.expr(base));
        let mut fields = Vec::new();
        let mut init = None;
        for stmt in &c.body {
            match stmt {
                ast::Stmt::AnnAssign(a) if a.target.is_name_expr() && kind != ClassKind::Enum => {
                    fields.push(Field {
                        name: ident_name(&a.target).unwrap_or_default().into(),
                        span: self.span(stmt),
                        ty: Some(self.expr(&a.annotation)),
                        default: a.value.as_deref().map(|e| self.expr(e)),
                    });
                }
                ast::Stmt::Assign(a)
                    if kind == ClassKind::Enum
                        && matches!(&a.targets[..], [t] if t.is_name_expr()) =>
                {
                    fields.push(Field {
                        name: ident_name(&a.targets[0]).unwrap_or_default().into(),
                        span: self.span(stmt),
                        ty: None,
                        default: Some(self.expr(&a.value)),
                    });
                }
                ast::Stmt::Pass(_) => {}
                ast::Stmt::FunctionDef(f) => {
                    if f.name.as_str() == "__init__" {
                        init = Some(&f.name);
                    }
                    if kind == ClassKind::Enum {
                        self.error(&f.name, "an enum's methods are not supported yet");
                    }
                }
                _ if is_string(stmt) || is_ellipsis(stmt) => {}
                _ => self.error(stmt, "a class body holds only fields"),
            }
        }
        if let (ClassKind::Dataclass, Some(init)) = (kind, init) {
            self.error(init, "this class already has an `__init__`");
        }
        if let (ClassKind::Enum, Some(params)) = (kind, &c.type_params) {
            self.error(&**params, "an enum cannot be generic");
        }
        ClassHead {
            kind,
            base,
            dataclass_transform,
            generics,
            copy,
            fields,
        }
    }

    fn body(&mut self, body: &[ast::Stmt]) -> Vec<Stmt> {
        body.iter().filter_map(|s| self.stmt(s)).collect()
    }

    fn stmt(&mut self, stmt: &ast::Stmt) -> Option<Stmt> {
        let depth = self.depth;
        let result = self.deeper(stmt).then(|| self.shallow_stmt(stmt));
        self.depth = depth;
        result.flatten()
    }

    fn shallow_stmt(&mut self, stmt: &ast::Stmt) -> Option<Stmt> {
        let kind = match stmt {
            ast::Stmt::Pass(_) => return None,
            _ if is_string(stmt) || is_ellipsis(stmt) => return None,
            ast::Stmt::Assign(a) => match &a.targets[..] {
                [target] => StmtKind::Assign {
                    target: self.expr(target),
                    ty: None,
                    value: self.expr(&a.value),
                },
                _ => return self.refuse(stmt, "assign to one target at a time"),
            },
            ast::Stmt::AnnAssign(a) => match &a.value {
                Some(value) => StmtKind::Assign {
                    target: self.expr(&a.target),
                    ty: Some(self.expr(&a.annotation)),
                    value: self.expr(value),
                },
                None => StmtKind::Declare {
                    target: self.expr(&a.target),
                    ty: self.expr(&a.annotation),
                },
            },
            ast::Stmt::AugAssign(a) => {
                let target = self.expr(&a.target);
                let op = Self::operator(a.op);
                let value = self.expr(&a.value);
                StmtKind::AugAssign { target, op, value }
            }
            ast::Stmt::Expr(e) => StmtKind::Expr(self.expr(&e.value)),
            ast::Stmt::Return(r) => StmtKind::Return(r.value.as_deref().map(|e| self.expr(e))),
            ast::Stmt::If(i) => {
                let test = self.expr(&i.test);
                let then = self.body(&i.body);
                let orelse = self.elifs(&i.elif_else_clauses);
                StmtKind::If { test, then, orelse }
            }
            ast::Stmt::While(w) if w.orelse.is_empty() => StmtKind::While {
                test: self.expr(&w.test),
                body: self.body(&w.body),
            },
            ast::Stmt::Break(_) => StmtKind::Break,
            ast::Stmt::Continue(_) => StmtKind::Continue,
            ast::Stmt::For(f) if f.orelse.is_empty() && !f.is_async => StmtKind::For {
                target: self.expr(&f.target),
                iter: self.expr(&f.iter),
                body: self.body(&f.body),
            },
            ast::Stmt::Match(m) => StmtKind::Match {
                subject: self.expr(&m.subject),
                // Each case is the `else` of the one before. `stmt` restores
                // the depth.
                cases: m
                    .cases
                    .iter()
                    .map_while(|case| self.deeper(case).then(|| self.case(case)))
                    .collect(),
            },
            ast::Stmt::With(w) if !w.is_async => {
                let mut all = self.with(&w.items, &w.body, stmt);
                return all.pop();
            }
            ast::Stmt::Raise(_) | ast::Stmt::Try(_) => {
                return self.refuse(stmt, "there are no exceptions; return a union instead");
            }
            _ => return self.refuse(stmt, "this statement is not part of the language"),
        };
        Some(Stmt {
            span: self.span(stmt),
            kind,
        })
    }

    fn refuse(&mut self, stmt: &ast::Stmt, message: &str) -> Option<Stmt> {
        self.error(stmt, message);
        None
    }

    /// Reads `with a as x, b as y:` as one inside the other.
    fn with(&mut self, items: &[ast::WithItem], body: &[ast::Stmt], stmt: &ast::Stmt) -> Vec<Stmt> {
        let [item, rest @ ..] = items else {
            return self.body(body);
        };
        // `stmt` restores the depth.
        if !self.deeper(item) {
            return Vec::new();
        }
        let value = self.expr(&item.context_expr);
        let name = match item.optional_vars.as_deref() {
            Some(ast::Expr::Name(name)) => Some((name.id.to_string(), self.span(name))),
            Some(other) => {
                self.error(other, "a `with` gives its value one name");
                None
            }
            None => None,
        };
        let body = self.with(rest, body, stmt);
        vec![Stmt {
            span: self.span(stmt),
            kind: StmtKind::With { value, name, body },
        }]
    }

    fn elifs(&mut self, clauses: &[ast::ElifElseClause]) -> Vec<Stmt> {
        let [clause, rest @ ..] = clauses else {
            return Vec::new();
        };
        // `stmt` restores the depth.
        if !self.deeper(clause) {
            return Vec::new();
        }
        match &clause.test {
            None => self.body(&clause.body),
            Some(test) => {
                let test = self.expr(test);
                let then = self.body(&clause.body);
                let orelse = self.elifs(rest);
                vec![Stmt {
                    span: self.span(clause),
                    kind: StmtKind::If { test, then, orelse },
                }]
            }
        }
    }

    fn case(&mut self, case: &ast::MatchCase) -> Case {
        Case {
            pattern: self.pattern(&case.pattern),
            guard: case.guard.as_deref().map(|e| self.expr(e)),
            body: self.body(&case.body),
        }
    }

    fn pattern(&mut self, pattern: &ast::Pattern) -> Pattern {
        let span = self.span(pattern);
        if !self.deeper(pattern) {
            self.depth -= 1;
            return Pattern {
                span,
                kind: PatternKind::Error,
            };
        }
        let kind = match pattern {
            ast::Pattern::MatchAs(m) => match (&m.pattern, &m.name) {
                (None, None) => PatternKind::Wildcard,
                (None, Some(name)) => PatternKind::Capture(name.to_string()),
                (Some(inner), Some(name)) => {
                    PatternKind::As(Box::new(self.pattern(inner)), name.to_string())
                }
                (Some(inner), None) => {
                    let result = self.pattern(inner);
                    self.depth -= 1;
                    return result;
                }
            },
            ast::Pattern::MatchSingleton(m) => match m.value {
                ast::Singleton::None => PatternKind::None,
                ast::Singleton::True | ast::Singleton::False => PatternKind::Value(Expr {
                    span,
                    kind: ExprKind::Bool(m.value == ast::Singleton::True),
                }),
            },
            ast::Pattern::MatchValue(m) => PatternKind::Value(self.expr(&m.value)),
            ast::Pattern::MatchOr(m) => {
                PatternKind::Or(m.patterns.iter().map(|p| self.pattern(p)).collect())
            }
            ast::Pattern::MatchClass(m) if m.cls.is_name_expr() => {
                let positional = m.arguments.patterns.iter().map(|p| (None, p));
                let named = m
                    .arguments
                    .keywords
                    .iter()
                    .map(|k| (Some(k.attr.to_string()), &k.pattern));
                let args = positional
                    .chain(named)
                    .map(|(name, p)| (name, self.pattern(p)))
                    .collect();
                PatternKind::Class(ident_name(&m.cls).unwrap_or_default().into(), args)
            }
            _ => {
                self.error(pattern, "this pattern is not supported yet");
                PatternKind::Error
            }
        };
        self.depth -= 1;
        Pattern { span, kind }
    }

    fn operator(op: ast::Operator) -> BinaryOp {
        match op {
            ast::Operator::Add => BinaryOp::Add,
            ast::Operator::Sub => BinaryOp::Sub,
            ast::Operator::Mult => BinaryOp::Mul,
            ast::Operator::MatMult => BinaryOp::MatMul,
            ast::Operator::Div => BinaryOp::Div,
            ast::Operator::FloorDiv => BinaryOp::FloorDiv,
            ast::Operator::Mod => BinaryOp::Mod,
            ast::Operator::BitAnd => BinaryOp::BitAnd,
            ast::Operator::BitOr => BinaryOp::BitOr,
            ast::Operator::BitXor => BinaryOp::BitXor,
            ast::Operator::LShift => BinaryOp::Shl,
            ast::Operator::RShift => BinaryOp::Shr,
            ast::Operator::Pow => BinaryOp::Pow,
        }
    }

    fn boxed(&mut self, expr: &ast::Expr) -> Box<Expr> {
        Box::new(self.expr(expr))
    }

    fn expr(&mut self, expr: &ast::Expr) -> Expr {
        let span = self.span(expr);
        let depth = self.depth;
        let kind = self.deeper(expr).then(|| self.expr_kind(expr)).flatten();
        self.depth = depth;
        Expr {
            span,
            kind: kind.unwrap_or(ExprKind::Error),
        }
    }

    fn expr_kind(&mut self, expr: &ast::Expr) -> Option<ExprKind> {
        Some(match expr {
            ast::Expr::NumberLiteral(n) => match &n.value {
                ast::Number::Int(int) => match int.to_string().parse() {
                    Ok(value) => ExprKind::Int(value),
                    Err(_) => return self.refuse_expr(expr, "this integer fits no type"),
                },
                ast::Number::Float(value) => ExprKind::Float(Real(*value)),
                ast::Number::Complex { .. } => {
                    return self.refuse_expr(expr, "complex numbers are not supported");
                }
            },
            ast::Expr::BooleanLiteral(b) => ExprKind::Bool(b.value),
            ast::Expr::StringLiteral(s) => ExprKind::Str(s.value.to_str().into()),
            ast::Expr::BytesLiteral(b) => ExprKind::Bytes(b.value.bytes().collect()),
            ast::Expr::FString(f) => return self.format(f),
            ast::Expr::NoneLiteral(_) => ExprKind::None,
            ast::Expr::Name(n) => ExprKind::Name(n.id.to_string()),
            ast::Expr::Attribute(a) => ExprKind::Attr(self.boxed(&a.value), a.attr.to_string()),
            ast::Expr::Subscript(s) => ExprKind::Index(self.boxed(&s.value), self.boxed(&s.slice)),
            ast::Expr::Slice(s) if s.step.is_none() => {
                let lower = s.lower.as_deref().map(|e| self.boxed(e));
                ExprKind::Slice(lower, s.upper.as_deref().map(|e| self.boxed(e)))
            }
            ast::Expr::Tuple(t) => ExprKind::Tuple(t.elts.iter().map(|e| self.expr(e)).collect()),
            ast::Expr::List(l) => ExprKind::List(l.elts.iter().map(|e| self.expr(e)).collect()),
            ast::Expr::Call(call) => self.call(call),
            ast::Expr::UnaryOp(u) => match u.op {
                ast::UnaryOp::USub => ExprKind::Neg(self.boxed(&u.operand)),
                ast::UnaryOp::Not => ExprKind::Not(self.boxed(&u.operand)),
                ast::UnaryOp::UAdd => ExprKind::Plus(self.boxed(&u.operand)),
                ast::UnaryOp::Invert => ExprKind::Invert(self.boxed(&u.operand)),
            },
            ast::Expr::BinOp(b) => {
                let op = Self::operator(b.op);
                ExprKind::Binary(op, self.boxed(&b.left), self.boxed(&b.right))
            }
            ast::Expr::BoolOp(b) => {
                let join = match b.op {
                    ast::BoolOp::And => ExprKind::And,
                    ast::BoolOp::Or => ExprKind::Or,
                };
                let mut values = b.values.iter();
                let mut all = self.expr(values.next()?);
                for value in values {
                    // `expr` restores the depth.
                    if !self.deeper(value) {
                        return None;
                    }
                    let right = self.expr(value);
                    all = Expr {
                        span: Span {
                            start: all.span.start,
                            end: right.span.end,
                        },
                        kind: join(Box::new(all), Box::new(right)),
                    };
                }
                all.kind
            }
            ast::Expr::Compare(c) => return self.compare(c),
            ast::Expr::If(i) => ExprKind::If {
                test: self.boxed(&i.test),
                then: self.boxed(&i.body),
                orelse: self.boxed(&i.orelse),
            },
            _ => return self.refuse_expr(expr, "this expression is not supported yet"),
        })
    }

    fn format(&mut self, f: &ast::ExprFString) -> Option<ExprKind> {
        let mut parts = Vec::new();
        let push = |parts: &mut Vec<Part>, text: &str| {
            if let Some(Part::Text(last)) = parts.last_mut() {
                last.push_str(text);
            } else if !text.is_empty() {
                parts.push(Part::Text(text.into()));
            }
        };
        for part in &f.value {
            let elements = match part {
                ast::FStringPart::Literal(text) => {
                    push(&mut parts, text.as_str());
                    continue;
                }
                ast::FStringPart::FString(f) => &f.elements,
            };
            for element in elements {
                match element {
                    ast::InterpolatedStringElement::Literal(text) => push(&mut parts, &text.value),
                    ast::InterpolatedStringElement::Interpolation(value) => {
                        let (value, spec) = self.braced(value)?;
                        parts.push(Part::Value(value, spec));
                    }
                }
            }
        }
        Some(match &mut parts[..] {
            [] => ExprKind::Str(String::new()),
            [Part::Text(text)] => ExprKind::Str(std::mem::take(text)),
            _ => ExprKind::Format(parts),
        })
    }

    /// Reads `{value:spec}`.
    fn braced(&mut self, braced: &ast::InterpolatedElement) -> Option<(Expr, String)> {
        if braced.debug_text.is_some() {
            self.error(braced, "`{x=}` is not supported; write `x={x}`");
            return None;
        }
        if braced.conversion != ast::ConversionFlag::None {
            self.error(braced, "`!r`, `!s`, and `!a` are not supported");
            return None;
        }
        let mut spec = String::new();
        for element in braced.format_spec.iter().flat_map(|spec| &spec.elements) {
            match element {
                ast::InterpolatedStringElement::Literal(text) => spec.push_str(&text.value),
                ast::InterpolatedStringElement::Interpolation(value) => {
                    self.error(value, "a format cannot depend on a value");
                    return None;
                }
            }
        }
        Some((self.expr(&braced.expression), spec))
    }

    fn refuse_expr(&mut self, expr: &ast::Expr, message: &str) -> Option<ExprKind> {
        self.error(expr, message);
        None
    }

    fn call(&mut self, call: &ast::ExprCall) -> ExprKind {
        let func = self.boxed(&call.func);
        let mut args = Vec::new();
        for arg in &call.arguments.args {
            args.push(Arg {
                name: None,
                value: self.expr(arg),
            });
        }
        for keyword in &call.arguments.keywords {
            if keyword.arg.is_none() {
                self.error(keyword, "`**` arguments are not supported");
                continue;
            }
            args.push(Arg {
                name: keyword.arg.as_ref().map(|a| a.to_string()),
                value: self.expr(&keyword.value),
            });
        }
        ExprKind::Call(func, args)
    }

    fn compare(&mut self, c: &ast::ExprCompare) -> Option<ExprKind> {
        let ([op], [right]) = (&c.ops[..], &c.comparators[..]) else {
            let mut links = Vec::new();
            for (op, right) in c.ops.iter().zip(&c.comparators) {
                let Some(op) = compare_op(*op) else {
                    self.error(c, "`in` and `is` do not chain; join two tests with `and`");
                    return None;
                };
                links.push((op, self.expr(right)));
            }
            return Some(ExprKind::Chain(self.boxed(&c.left), links));
        };
        if let ast::CmpOp::Is | ast::CmpOp::IsNot = op {
            if !right.is_none_literal_expr() {
                self.error(c, "`is` only compares with `None`; use `==`");
                return None;
            }
            return Some(ExprKind::IsNone {
                value: self.boxed(&c.left),
                negated: *op == ast::CmpOp::IsNot,
            });
        }
        if let ast::CmpOp::In | ast::CmpOp::NotIn = op {
            return Some(ExprKind::In {
                part: self.boxed(&c.left),
                whole: self.boxed(right),
                negated: *op == ast::CmpOp::NotIn,
            });
        }
        Some(ExprKind::Compare(
            compare_op(*op)?,
            self.boxed(&c.left),
            self.boxed(right),
        ))
    }
}

/// `None` for `in` and `is`.
fn compare_op(op: ast::CmpOp) -> Option<CompareOp> {
    Some(match op {
        ast::CmpOp::Eq => CompareOp::Eq,
        ast::CmpOp::NotEq => CompareOp::Ne,
        ast::CmpOp::Lt => CompareOp::Lt,
        ast::CmpOp::LtE => CompareOp::Le,
        ast::CmpOp::Gt => CompareOp::Gt,
        ast::CmpOp::GtE => CompareOp::Ge,
        _ => return None,
    })
}

fn is_ellipsis(stmt: &ast::Stmt) -> bool {
    matches!(stmt, ast::Stmt::Expr(e) if e.value.is_ellipsis_literal_expr())
}
