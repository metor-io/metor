//! Notebooks over metor-db: text, SQL, metor-lang and panel graphics in one document.
//!
//! [`document`], [`file`], [`query`], [`sql`] and [`python`] know nothing of the UI. [`chart`]
//! shows a query's result in a panel plot, and [`view`] draws the notebook.

pub mod chart;
pub mod document;
pub mod file;
pub mod python;
pub mod query;
pub mod sql;
pub mod view;
