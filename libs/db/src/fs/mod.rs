//! The filesystem the db keeps its files in.
//!
//! Natively this is `std::fs`, with append logs memory-mapped. A browser has
//! no filesystem, so there it is an in-memory tree ([`mem`]) with the same
//! API: the db's directory layout, renames and seals work unchanged, and a
//! "mapped" file is the file's own heap buffer. Code in this crate uses
//! `crate::fs` rather than `std::fs` so both builds share it.

#[cfg(not(target_family = "wasm"))]
pub use std::fs::*;

#[cfg(target_family = "wasm")]
mod mem;
#[cfg(target_family = "wasm")]
pub use mem::*;

mod storage;
pub use storage::Storage;
