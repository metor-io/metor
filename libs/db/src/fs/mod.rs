//! The filesystem the db keeps its files in.
//!
//! Natively this is `std::fs`, with append logs memory-mapped. A browser has
//! no filesystem, so there it is an in-memory tree ([`mem`]) with the same
//! API: the db's directory layout, renames and seals work unchanged, and a
//! "mapped" file is an aligned heap buffer. Code in this crate uses
//! `crate::fs` rather than `std::fs` (or `Path::exists`/`is_dir`) so both
//! builds share it.

use std::path::Path;

#[cfg(not(target_family = "wasm"))]
pub use std::fs::*;

// Also built for tests, which run natively.
#[cfg(any(target_family = "wasm", test))]
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
mod mem;
#[cfg(target_family = "wasm")]
pub use mem::*;

mod storage;
pub use storage::Storage;

/// Whether `path` exists in the active filesystem (unlike `Path::exists`,
/// which always calls `std::fs::metadata` and returns `false` in the browser).
pub fn path_exists(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok()
}

/// Whether `path` is a directory in the active filesystem (unlike
/// `Path::is_dir`, which always calls `std::fs::metadata`).
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The directory for temporary files: the system's natively, `/tmp` in the
/// in-memory tree (std's `temp_dir` panics in the browser).
pub fn temp_dir() -> std::path::PathBuf {
    #[cfg(not(target_family = "wasm"))]
    return std::env::temp_dir();
    #[cfg(target_family = "wasm")]
    {
        let _ = create_dir_all("/tmp");
        std::path::PathBuf::from("/tmp")
    }
}

/// This process's id, for naming temporary files. The browser has one process
/// per page and std's `process::id` panics there, so it is 0.
pub fn process_id() -> u32 {
    #[cfg(not(target_family = "wasm"))]
    return std::process::id();
    #[cfg(target_family = "wasm")]
    return 0;
}
