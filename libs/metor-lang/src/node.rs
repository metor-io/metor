//! Nodes: functions that remember.
//!
//! What a node remembers is each `mut` parameter that has a default. A call
//! that leaves one out uses a place in the caller's own memory instead, which
//! the caller is given the address of, after its parameters. So memories nest
//! until an exported function, whose memory the host keeps.
//!
//! `docs/nodes.md` has the rules.

use salsa::{Database, SalsaValue};

use crate::db::{Def, Instance, SourceFile, export, resolve};
use crate::lower::lower;
use crate::syntax::{
    Decorator, Error, Expr, ExprKind, FunctionHead, Head, Param, Part, Span, Stmt, StmtKind,
};
use crate::types::{MAX_SIZE, Size, checked_as, signature};

/// The most calls of nodes that one can have in it, however deep. Each of a
/// chain that calls the one before twice would otherwise double the work.
pub(crate) const MAX_PARTS: u32 = 4_096;

/// Whether `decorator` is the builtin `@node`.
pub(crate) fn is_node_decorator(
    db: &dyn Database,
    file: SourceFile,
    decorator: &Decorator,
) -> bool {
    decorator.name == "node" && resolve(db, file, "node".into()).is_none()
}

/// Whether `@node` marks `def`, or a host's decorator that includes it.
#[salsa::tracked(returns(copy))]
pub fn is_node<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    is_marked(db, def) || export(db, def).as_ref().is_some_and(|export| export.node)
}

fn is_marked<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    let Head::Function(head) = def.head(db) else {
        return false;
    };
    let mut decorators = head.decorators.iter();
    decorators.any(|decorator| is_node_decorator(db, def.file(db), decorator))
}

/// Whether a node remembers what is in this parameter of it.
pub(crate) fn is_memory(param: &Param) -> bool {
    let is_mut = param.ty.as_ref().is_some_and(|ty| match &ty.kind {
        ExprKind::Index(base, _) => base.kind == ExprKind::Name("mut".into()),
        _ => false,
    });
    is_mut && param.default.is_some()
}

/// Whether `def` is a node that has a parameter for what it remembers.
pub(crate) fn declares_memory<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    is_node(db, def)
        && matches!(def.head(db), Head::Function(head) if head.params.iter().any(is_memory))
}

/// The nodes that a node without memory parameters names in calls, whether or not
/// they remember anything.
#[salsa::tracked(returns(deref))]
pub fn named_nodes<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Def<'db>> {
    if !is_node(db, def) || declares_memory(db, def) {
        return Vec::new();
    }
    let mut names = Vec::new();
    called_in_block(def.body(db), &mut names);
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .filter_map(|name| resolve(db, def.file(db), name.into()))
        .filter(|callee| is_node(db, *callee))
        .collect()
}

/// Whether a node has anything to remember. A host's decorator makes a node of
/// each function that it marks, and most of those do not.
#[salsa::tracked(returns(copy))]
pub fn remembers<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    let mut seen = vec![def];
    let mut next = 0;
    while let Some(node) = seen.get(next).copied() {
        if is_marked(db, node) || declares_memory(db, node) {
            return true;
        }
        for callee in named_nodes(db, node) {
            if !seen.contains(callee) {
                seen.push(*callee);
            }
        }
        next += 1;
    }
    false
}

/// The nodes whose memory a node has room for. This only looks at syntax, so
/// that it is known before anything is lowered.
#[salsa::tracked(returns(deref))]
pub fn node_calls<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Def<'db>> {
    let named = named_nodes(db, def).iter().copied();
    named.filter(|callee| remembers(db, *callee)).collect()
}

/// Whether `def` is given the address of a memory, after its parameters.
pub(crate) fn takes_memory<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    !node_calls(db, def).is_empty()
}

/// Whether a node calls itself, so that its memory would hold another of it.
#[salsa::tracked(returns(copy))]
pub fn is_endless<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    let mut seen = Vec::new();
    let mut waiting = node_calls(db, def).to_vec();
    while let Some(next) = waiting.pop() {
        if next == def {
            return true;
        }
        if !seen.contains(&next) {
            seen.push(next);
            waiting.extend(node_calls(db, next));
        }
    }
    false
}

/// A part of a node's memory, for one parameter or for all of a call.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Slot<'db> {
    pub callee: Instance<'db>,
    /// The parameter of `callee` that it is for, or `None` if it is what
    /// `callee` keeps its own parts in.
    pub param: Option<usize>,
    pub offset: u32,
    pub size: Size,
    /// The call.
    pub span: Span,
}

/// How much a node needs for its memory. It has no positions, so that an edit
/// to a node lowers what calls it again only if this changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Extent {
    pub size: Size,
    /// How many slots it has, however deep.
    pub parts: u32,
}

impl Extent {
    pub(crate) const EMPTY: Self = Extent {
        size: Size::ZERO,
        parts: 0,
    };

    /// Adds `other` at the end, returning where that is, or `None` if there is
    /// too much.
    pub(crate) fn push(&mut self, other: Extent) -> Option<u32> {
        let at = self.size.size.checked_next_multiple_of(other.size.align)?;
        let end = at.checked_add(other.size.size)?;
        let parts = self.parts.checked_add(other.parts)?;
        if end > MAX_SIZE || parts > MAX_PARTS {
            return None;
        }
        self.size.size = end;
        self.size.align = self.size.align.max(other.size.align);
        self.parts = parts;
        Some(at)
    }
}

/// What the memory of a node takes. The node must not be endless.
#[salsa::tracked(returns(copy))]
pub fn extent<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Extent {
    let mut extent = lower(db, instance).extent;
    let Size { size, align } = extent.size;
    extent.size.size = size.next_multiple_of(align);
    extent
}

/// What is wrong with how a node is declared.
pub(crate) fn errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let Head::Function(head) = def.head(db) else {
        return Vec::new();
    };
    if !is_node(db, def) {
        return Vec::new();
    }
    let mut errors = Vec::new();
    let mut error = |span, message: String| errors.push(Error { span, message });
    let (name, name_span) = (def.name(db), def.name_span(db));
    if head.external.is_some() {
        error(name_span, "an extern function cannot be a node".into());
        return errors;
    }
    let calls = node_calls(db, def);
    if is_marked(db, def) && !declares_memory(db, def) && calls.is_empty() {
        let message = format!("`{name}` remembers nothing, so it is not a `@node`");
        error(name_span, message);
    }
    if is_endless(db, def) {
        let message = format!("`{name}` calls itself, so its memory would have no end");
        error(name_span, message);
    }
    memory_errors(db, def, head, &mut error);
    errors
}

fn memory_errors<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    head: &FunctionHead,
    error: &mut impl FnMut(Span, String),
) {
    let Some(instance) = checked_as(db, def).first() else {
        return;
    };
    let params = &signature(db, *instance).params;
    for (param, read) in head.params.iter().zip(params) {
        if is_memory(param) && read.ty.borrows(db) {
            let message = format!(
                "`{}` borrows, so a node cannot remember it",
                read.ty.display(db)
            );
            error(param.span, message);
        }
    }
}

/// The plain names that `block` calls.
fn called_in_block<'a>(block: &'a [Stmt], names: &mut Vec<&'a str>) {
    for stmt in block {
        match &stmt.kind {
            StmtKind::Assign { target, value, .. } | StmtKind::AugAssign { target, value, .. } => {
                called(target, names);
                called(value, names);
            }
            StmtKind::Declare { .. } | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Expr(value) => called(value, names),
            StmtKind::Return(value) => value.iter().for_each(|value| called(value, names)),
            StmtKind::If { test, then, orelse } => {
                called(test, names);
                called_in_block(then, names);
                called_in_block(orelse, names);
            }
            StmtKind::While { test, body } => {
                called(test, names);
                called_in_block(body, names);
            }
            StmtKind::For { target, iter, body } => {
                called(target, names);
                called(iter, names);
                called_in_block(body, names);
            }
            StmtKind::Match { subject, cases } => {
                called(subject, names);
                for case in cases {
                    case.guard.iter().for_each(|guard| called(guard, names));
                    called_in_block(&case.body, names);
                }
            }
            StmtKind::With { value, body, .. } => {
                called(value, names);
                called_in_block(body, names);
            }
        }
    }
}

fn called<'a>(expr: &'a Expr, names: &mut Vec<&'a str>) {
    let mut all = |exprs: &[&'a Expr]| exprs.iter().for_each(|expr| called(expr, names));
    match &expr.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::None
        | ExprKind::Name(_)
        | ExprKind::Error => {}
        ExprKind::Format(parts) => {
            for part in parts {
                if let Part::Value(value, _) = part {
                    called(value, names);
                }
            }
        }
        ExprKind::Attr(a, _)
        | ExprKind::Neg(a)
        | ExprKind::Plus(a)
        | ExprKind::Invert(a)
        | ExprKind::Not(a)
        | ExprKind::IsNone { value: a, .. } => called(a, names),
        ExprKind::Index(a, b)
        | ExprKind::Binary(_, a, b)
        | ExprKind::Compare(_, a, b)
        | ExprKind::And(a, b)
        | ExprKind::Or(a, b)
        | ExprKind::In {
            part: a, whole: b, ..
        } => all(&[a, b]),
        ExprKind::Slice(a, b) => {
            for bound in [a, b].into_iter().flatten() {
                called(bound, names);
            }
        }
        ExprKind::Tuple(items) | ExprKind::List(items) => {
            items.iter().for_each(|item| called(item, names));
        }
        ExprKind::Call(func, args) => {
            match &func.kind {
                ExprKind::Name(name) => names.push(name),
                _ => called(func, names),
            }
            args.iter().for_each(|arg| called(&arg.value, names));
        }
        ExprKind::Chain(first, links) => {
            called(first, names);
            links.iter().for_each(|(_, link)| called(link, names));
        }
        ExprKind::If { test, then, orelse } => all(&[test, then, orelse]),
    }
}
