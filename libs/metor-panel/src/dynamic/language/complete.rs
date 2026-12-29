//! What could stand at the cursor.
//!
//! The parser always gives a token stream, so half-typed text needs no repair:
//! the tokens before the cursor say what is being typed. What is offered is
//! everything that fits there, in no order. Ranking it against what was typed
//! is `inspector::completion`'s job.
//!
//! A component's dotted path is one flat name here, as it is in the rewriting.
//! `adcs.omega_b` is a single candidate, a `.` never narrows the offer, and
//! accepting one replaces the whole of what was typed of it.

use ruff_python_ast::PySourceType;
use ruff_python_ast::token::{Token, TokenKind};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::Span;
use super::functions::{CONSTANTS, FUNCTIONS};
use crate::dynamic::resolver::DbResolver;

/// What sort of thing a candidate is, for its icon and rank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Component,
    Function,
    Constant,
}

/// One thing that could stand at the cursor.
#[derive(Clone, Debug)]
pub struct CompletionItem {
    pub label: String,
    /// A type or signature to dim beside the label.
    pub detail: String,
    pub kind: CompletionKind,
    /// What accepting it writes over [`Completions::replace`]. A function's
    /// has its parentheses too.
    pub insert: String,
    /// Where the caret lands in `insert`, if not at its end: between the
    /// parentheses of a call that needs arguments.
    pub caret: Option<u32>,
}

/// Everything that fits at one cursor position.
#[derive(Debug, Default)]
pub struct Completions {
    /// What an accepted item replaces.
    pub replace: Span,
    /// The text of that, to rank by.
    pub prefix: String,
    pub items: Vec<CompletionItem>,
}

/// Everything that could stand at `cursor`, unranked.
pub fn complete(text: &str, cursor: usize, resolver: &DbResolver) -> Completions {
    let cursor = text.floor_char_boundary(cursor);
    let Some(start) = name_start(text, TextSize::new(cursor as u32)) else {
        return Completions::default();
    };
    let replace = TextRange::new(start, TextSize::new(cursor as u32));
    let components = resolver.components().map(|(path, ty)| CompletionItem {
        label: path.into(),
        detail: ty.to_string(),
        kind: CompletionKind::Component,
        insert: path.into(),
        caret: None,
    });
    // The parentheses may be there already.
    let called = text[cursor..].trim_start().starts_with('(');
    let functions = FUNCTIONS.iter().map(|function| {
        let name = function.name;
        let insert = match called {
            true => name.to_string(),
            false => format!("{name}()"),
        };
        let inside = !called && !function.params.is_empty();
        CompletionItem {
            label: name.into(),
            detail: format!("({}) -> {}", function.params.join(", "), function.returns),
            kind: CompletionKind::Function,
            caret: inside.then_some(insert.len() as u32 - 1),
            insert,
        }
    });
    let constant = |name: &str, ty: &str| CompletionItem {
        label: name.into(),
        detail: ty.into(),
        kind: CompletionKind::Constant,
        insert: name.into(),
        caret: None,
    };
    let numbers = CONSTANTS.iter().map(|name| constant(name, "f64"));
    let flags = ["True", "False"].map(|name| constant(name, "bool"));
    Completions {
        replace: replace.into(),
        prefix: text[replace].into(),
        items: components
            .chain(functions)
            .chain(numbers)
            .chain(flags)
            .collect(),
    }
}

/// Where the dotted name that ends at `cursor` starts, which is `cursor` in
/// open space. `None` where no name can be.
fn name_start(text: &str, cursor: TextSize) -> Option<TextSize> {
    let parsed = ruff_python_parser::parse_unchecked_source(text, PySourceType::Python);
    let tokens: &[Token] = &parsed.tokens()[..];
    let before = &tokens[..tokens.partition_point(|token| token.start() < cursor)];
    let Some((last, rest)) = before.split_last() else {
        return Some(cursor);
    };
    if last.end() < cursor {
        return Some(cursor);
    }
    let is_name = |token: &Token| token.kind() == TokenKind::Name || token.kind().is_keyword();
    match last.kind() {
        // Text, or a number with more digits to come: `1.` is not an access.
        TokenKind::Comment
        | TokenKind::String
        | TokenKind::FStringStart
        | TokenKind::FStringMiddle
        | TokenKind::Int
        | TokenKind::Float
        | TokenKind::Complex
        | TokenKind::Ellipsis => return None,
        TokenKind::Dot => {}
        _ if is_name(last) => {}
        _ => return Some(cursor),
    }
    // Back over names and dots in turn, with nothing between them.
    let mut start = last;
    for token in rest.iter().rev() {
        let follows = token.end() == start.start();
        let turn = (token.kind() == TokenKind::Dot) != (start.kind() == TokenKind::Dot);
        if !follows || !turn || !(is_name(token) || token.kind() == TokenKind::Dot) {
            break;
        }
        start = token;
    }
    // A dot after `)` accesses something that has no name.
    (start.kind() != TokenKind::Dot).then(|| start.start())
}
