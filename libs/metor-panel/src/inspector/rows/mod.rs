//! Row widgets rendered inside an [`Inspector`](crate::inspector::Inspector).
//!
//! The row contract and the generic rows live in
//! [`metor_gpui::inspector::rows`] and are re-exported here beside the
//! panel's own: expression rows, which complete against the database's
//! components, and scalar rows, which keep a telemetry field's type.

pub mod expression;
pub mod scalar;

pub use expression::{ComponentRowBuilder, ExpressionRow, OnExpression, TailRowBuilder};
pub use metor_gpui::inspector::rows::*;
pub use scalar::ScalarRow;
