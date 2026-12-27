//! What to offer while a cell is being typed.
//!
//! [`python`] asks metor-lang, and [`sql`] works from what the server says it has.

pub mod python;
pub mod sql;

use metor_gpui::completion::{CallHint, CompletionItem};

/// The candidates for the word that starts at `start`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    pub start: usize,
    pub items: Vec<CompletionItem>,
}

/// The call around a cursor, which a [`CallHint`] stays right for until it changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    /// What is called, as written.
    pub callee: String,
    pub shown: CallHint,
}
