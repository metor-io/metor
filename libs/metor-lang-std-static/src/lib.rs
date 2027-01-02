//! `metor-lang-std` as a static library, for programs that no Rust crate links.
//!
//! It does without `std`, most of which would be there to print a backtrace, and that
//! needs `panic = "abort"`. The `build.rs` of `metor-lang-next` sets this. Without it, as
//! when all of the workspace is built, this has `std` and is of no use.

#![cfg_attr(panic = "abort", no_std)]

pub use metor_lang_std::*;

#[cfg(panic = "abort")]
mod without_std;
