//! The `=` expression language: metor-lang, plus the component tree.
//!
//! What an operator types is one metor-lang expression, except for two things
//! that the compiler does not know. A name such as `adcs.omega_b` is a
//! component, and a call such as `window(x, 64)` takes a number that is part of
//! a type. [`rewrite`] turns the text into a module that needs neither:
//! components become parameters, and each such call gets a field of a state
//! class. What `delta(x)` remembers needs no rewriting, because that is a node.
//! So metor-lang alone decides what every type and operator means, and
//! `library.py` is written in it too.
//!
//! [`complete`] offers what could stand at the cursor, from the same table of
//! [`functions`] that the rewriting uses.

pub mod complete;
mod functions;
mod rewrite;
#[cfg(test)]
mod tests;
mod types;

pub(crate) use rewrite::ENTRY;
pub use rewrite::{Input, LIBRARY, Memory, Program, State, compile};
pub use types::Ty;

/// A byte range in what was typed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl From<ruff_text_size::TextRange> for Span {
    fn from(range: ruff_text_size::TextRange) -> Self {
        Span {
            start: range.start().to_u32(),
            end: range.end().to_u32(),
        }
    }
}

/// One reason an expression was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub span: Span,
    pub message: String,
}

/// Why an expression does not compile. There is always at least one reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostics(Vec<Diagnostic>);

impl Diagnostics {
    pub fn one(span: impl Into<Span>, message: impl Into<String>) -> Self {
        Diagnostics(vec![Diagnostic {
            span: span.into(),
            message: message.into(),
        }])
    }

    pub fn first(&self) -> &Diagnostic {
        &self.0[0]
    }

    pub fn iter(&self) -> impl Iterator<Item = &Diagnostic> {
        self.0.iter()
    }
}

impl std::fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, Diagnostic { span, message }) in self.0.iter().enumerate() {
            let line = if i > 0 { "\n" } else { "" };
            write!(f, "{line}{}..{}: {message}", span.start, span.end)?;
        }
        Ok(())
    }
}
