//! Notebooks over metor-db: text, SQL, metor-lang and panel graphics in one document.
//!
//! [`view`] draws the notebook, [`chart`] shows results in panel plots, and [`complete`] finds what
//! to offer while a cell is typed. All else is in [`metor_notebook_core`].

pub use metor_notebook_core::*;

pub mod chart;
pub mod complete;
pub mod view;
#[cfg(target_family = "wasm")]
mod web;
