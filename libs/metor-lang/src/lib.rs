//! Compiler and runtime ABI for a statically typed Python dialect targeting
//! WebAssembly and (with the `native` feature) native machine code via LLVM.
//!
//! See `docs/design.md` for the language specification. The compiler supports
//! exported functions, structs, unions, enums, fixed-size sequences, slices,
//! matrices, methods, generics, and borrow checking.
//!
//! A host that only loads and executes compiled packs only needs [`manifest`]
//! (and [`native`] for native shared libraries) without enabling the `compiler`
//! feature.
//!
//! ```
//! # #[cfg(feature = "compiler")] {
//! let mut compiler = metor_lang::Compiler::default();
//! compiler.set_file("twice", "@export\ndef twice(x: f64) -> f64:\n    return x * 2.0\n");
//! let module = compiler.compile("twice").expect("no errors");
//! assert_eq!(&module.wasm[..4], b"\0asm");
//! # }
//! ```

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    clippy::undocumented_unsafe_blocks,
    rustdoc::broken_intra_doc_links
)]

#[cfg(test)]
#[path = "../kernels/src/arena.rs"]
mod arena;
#[cfg(feature = "compiler")]
mod borrow;
#[cfg(feature = "compiler")]
mod check;
#[cfg(feature = "compiler")]
mod compiler;
#[cfg(feature = "compiler")]
mod db;
#[cfg(feature = "compiler")]
mod describe;
#[cfg(feature = "compiler")]
mod entry;
#[cfg(feature = "run")]
#[allow(unreachable_pub)]
#[path = "../kernels/src/kernels.rs"]
mod kernels;
#[cfg(feature = "compiler")]
mod library;
#[cfg(feature = "compiler")]
mod link;
#[cfg(feature = "native")]
mod llvm;
#[cfg(feature = "compiler")]
mod lower;
pub mod manifest;
#[cfg(feature = "compiler")]
mod mir;
pub mod native;
#[cfg(feature = "compiler")]
mod node;
#[cfg(feature = "repl")]
pub mod repl;
#[cfg(feature = "compiler")]
mod syntax;
#[cfg(all(test, feature = "compiler"))]
mod tests;
#[cfg(feature = "run")]
#[allow(unreachable_pub)]
#[path = "../kernels/src/text.rs"]
mod text;
#[cfg(feature = "compiler")]
mod types;
#[cfg(feature = "verify")]
pub mod verify;
#[cfg(feature = "compiler")]
mod wasm;

#[cfg(feature = "native")]
pub use compiler::NativeError;
#[cfg(feature = "compiler")]
pub use compiler::{Compiler, Diagnostic, LibraryError, Module, Returned};

/// The name and source of `metor.nodes`, a small library of nodes. A host that
/// offers it passes these to [`Compiler::set_file`], as for any module.
#[cfg(feature = "compiler")]
pub const NODES: (&str, &str) = ("metor.nodes", include_str!("nodes.py"));
#[cfg(feature = "native")]
pub use llvm::{Jit, Machine, Object};
