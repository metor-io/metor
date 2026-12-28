//! All of a notebook over metor-db that needs no window.
//!
//! [`feed`] is the connection to the server whose message log keeps notebooks, and [`store`] and
//! [`kept`] are what goes there. [`sql`] runs queries, which [`query`] puts together, and
//! [`python`] runs the Python cells, with [`cells`] to take them apart and [`convert`] to hand
//! them columns.
//!
//! [`peer`] shares a notebook with whoever has it open: for a window, or for a `guest`, which
//! has none.

pub use metor_notebook_doc::{document, file, live, log, presence, results};

pub mod cells;
pub mod company;
pub mod convert;
#[cfg(not(target_family = "wasm"))]
pub mod extent;
pub mod feed;
#[cfg(not(target_family = "wasm"))]
pub mod guest;
pub mod kept;
pub mod peer;
pub mod program;
pub mod python;
pub mod query;
pub mod shelf;
pub mod sql;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
