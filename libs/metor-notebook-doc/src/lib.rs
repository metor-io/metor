//! What a notebook holds, and the Python file it is stored in.
//!
//! The app draws a [`document::Document`] and changes it, and metor-db keeps the messages it is made
//! of, so this crate knows neither of them.

pub mod document;
pub mod file;
pub mod live;
pub mod log;
pub mod presence;
pub mod results;
