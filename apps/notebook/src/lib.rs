//! Notebooks over metor-db: text, SQL, metor-lang and panel graphics in one document.
//!
//! [`view`] draws the notebook, and [`chart`] shows results in panel plots. The rest know nothing
//! of the UI: [`python`] runs the Python cells, with [`cells`] to take them apart and [`convert`] to
//! hand them columns, and [`complete`] finds what to offer while a cell is typed.

pub use metor_notebook_doc::{document, file, live, log, presence, results};

pub mod cells;
pub mod chart;
pub mod complete;
pub mod convert;
pub mod feed;
pub mod kept;
pub mod python;
pub mod query;
pub mod sql;
pub mod store;
pub mod view;
#[cfg(target_family = "wasm")]
mod web;
