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

/// The directory for temporary files: the system's natively, `/tmp` in the
/// in-memory tree (std's `temp_dir` panics in the browser).
pub fn temp_dir() -> std::path::PathBuf {
    #[cfg(not(target_family = "wasm"))]
    return std::env::temp_dir();
    #[cfg(target_family = "wasm")]
    {
        // The tree starts empty; callers create entries under this.
        let _ = create_dir_all("/tmp");
        std::path::PathBuf::from("/tmp")
    }
}

/// This process's id, for naming temporary files and owning locks. The
/// browser has one process per page and std's `process::id` panics there,
/// so it is 0.
pub fn process_id() -> u32 {
    #[cfg(not(target_family = "wasm"))]
    return std::process::id();
    #[cfg(target_family = "wasm")]
    return 0;
}
