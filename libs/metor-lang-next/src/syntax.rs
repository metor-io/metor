//! Parses source with ruff's parser, whose tree every step up to
//! [`check`](crate::check) reads.

use ruff_python_ast as ast;
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, TraversalSignal};
use ruff_text_size::{Ranged, TextRange};
use salsa::SalsaValue;

/// Where something is in its file, in bytes.
pub(crate) type Span = TextRange;

/// Something that is wrong.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Error {
    pub span: Span,
    pub message: String,
    /// Other places that it is about, and what each has to do with it.
    pub labels: Vec<(Span, String)>,
}

impl Error {
    pub(crate) fn new(span: Span, message: impl Into<String>) -> Self {
        Error {
            span,
            message: message.into(),
            labels: Vec::new(),
        }
    }

    /// Whether both have one cause, as when one move makes many uses wrong.
    pub(crate) fn has_cause_of(&self, other: &Error) -> bool {
        !self.labels.is_empty() && self.message == other.message && self.labels == other.labels
    }
}

/// How deep a statement can nest. All that comes after a term of a sum, or
/// after an `elif`, is nested in it.
///
/// Later steps recurse this deep, which [`deep`](crate::compiler::deep) makes
/// room for.
const MAX_DEPTH: usize = 4_000;

/// Parses a file, or says what is wrong with its syntax.
pub(crate) fn parse(text: &str) -> Result<ast::Suite, Vec<Error>> {
    let parsed = ruff_python_parser::parse_unchecked_source(text, ast::PySourceType::Python);
    let errors = parsed.errors().iter();
    let mut errors: Vec<_> = errors
        .map(|error| Error::new(error.location, error.error.to_string()))
        .collect();
    let body = parsed.into_syntax().body;
    errors.extend(
        body.iter()
            .filter(|stmt| is_too_deep(stmt))
            .map(|stmt| Error::new(stmt.range(), "this is nested too deeply; split it up")),
    );
    if errors.is_empty() {
        Ok(body)
    } else {
        Err(errors)
    }
}

fn is_too_deep(stmt: &ast::Stmt) -> bool {
    let mut depth = Depth { now: 0, most: 0 };
    depth.visit_stmt(stmt);
    depth.most >= MAX_DEPTH
}

/// Finds how deep a tree is, as later steps see it.
struct Depth {
    now: usize,
    most: usize,
}

/// How many levels a node adds. What ruff has as a list can be nested later.
fn levels(node: AnyNodeRef<'_>) -> usize {
    1 + match node {
        AnyNodeRef::ExprBoolOp(e) => e.values.len(),
        AnyNodeRef::ExprCompare(e) => e.ops.len(),
        AnyNodeRef::StmtIf(s) => s.elif_else_clauses.len(),
        AnyNodeRef::StmtMatch(s) => s.cases.len(),
        _ => 0,
    }
}

impl<'a> SourceOrderVisitor<'a> for Depth {
    fn enter_node(&mut self, node: AnyNodeRef<'a>) -> TraversalSignal {
        self.now += levels(node);
        self.most = self.most.max(self.now);
        match self.now < MAX_DEPTH {
            true => TraversalSignal::Traverse,
            false => TraversalSignal::Skip,
        }
    }

    fn leave_node(&mut self, node: AnyNodeRef<'a>) {
        self.now -= levels(node);
    }
}

pub(crate) fn name_of(expr: &ast::Expr) -> Option<&str> {
    expr.as_name_expr().map(|name| name.id.as_str())
}

/// The text in `name("text")`.
pub(crate) fn marked(expr: &ast::Expr, name: &str) -> Option<String> {
    let call = expr.as_call_expr()?;
    match (&call.arguments.args[..], &call.arguments.keywords[..]) {
        ([ast::Expr::StringLiteral(text)], []) if name_of(&call.func) == Some(name) => {
            Some(text.value.to_str().into())
        }
        _ => None,
    }
}

/// `value is None`, or `value is not None` if it is `negated`.
pub(crate) struct IsNone<'a> {
    pub value: &'a ast::Expr,
    pub negated: bool,
}

/// Reads a test of whether something is `None`.
pub(crate) fn is_none_test(compare: &ast::ExprCompare) -> Option<IsNone<'_>> {
    let ([op @ (ast::CmpOp::Is | ast::CmpOp::IsNot)], [ast::Expr::NoneLiteral(_)]) =
        (&compare.ops[..], &compare.comparators[..])
    else {
        return None;
    };
    Some(IsNone {
        value: &compare.left,
        negated: *op == ast::CmpOp::IsNot,
    })
}

/// Whether a statement does nothing, as `pass`, `...`, and a docstring do.
pub(crate) fn is_empty(stmt: &ast::Stmt) -> bool {
    match stmt {
        ast::Stmt::Pass(_) => true,
        ast::Stmt::Expr(e) => {
            e.value.is_string_literal_expr() || e.value.is_ellipsis_literal_expr()
        }
        _ => false,
    }
}

/// The docstring that starts `body`, without the indentation of its lines.
pub(crate) fn docstring(body: &[ast::Stmt]) -> String {
    let first = body.first().and_then(ast::Stmt::as_expr_stmt);
    let Some(text) = first.and_then(|e| e.value.as_string_literal_expr()) else {
        return String::new();
    };
    let lines = text.value.to_str().trim().lines().map(str::trim);
    lines.collect::<Vec<_>>().join("\n")
}

/// The integer that `e` is, which can have a `-` before it.
pub(crate) fn signed_int(e: &ast::Expr) -> Option<i128> {
    match e {
        ast::Expr::UnaryOp(e) if e.op == ast::UnaryOp::USub => Some(-literal_int(&e.operand)?),
        e => literal_int(e),
    }
}

/// The integer that `e` is.
pub(crate) fn literal_int(e: &ast::Expr) -> Option<i128> {
    match &e.as_number_literal_expr()?.value {
        ast::Number::Int(value) => value.as_u64().map(i128::from),
        _ => None,
    }
}
