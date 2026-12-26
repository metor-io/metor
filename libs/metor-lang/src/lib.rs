//! Compiles a statically typed Python dialect to WebAssembly, and with the
//! `native` feature to machine code.
//!
//! See `docs/design.md` for the language. So far it compiles cyclic systems, and
//! programs with structs, unions, slices, methods, and checked borrows.
//!
//! A host that only runs modules needs [`manifest`] and not the `compiler`
//! feature.
//!
//! ```
//! # #[cfg(feature = "compiler")] {
//! let mut compiler = metor_lang::Compiler::default();
//! compiler.set_file("twice", "def twice(x: f64) -> f64:\n    return x * 2.0\n");
//! let module = compiler.compile("twice").expect("no errors");
//! assert_eq!(&module.wasm[..4], b"\0asm");
//! # }
//! ```

#[cfg(feature = "compiler")]
mod borrow;
#[cfg(feature = "compiler")]
mod compiler;
#[cfg(feature = "compiler")]
mod db;
#[cfg(feature = "compiler")]
mod entry;
#[cfg(feature = "run")]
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
mod syntax;
#[cfg(all(test, feature = "compiler"))]
mod tests;
#[cfg(feature = "compiler")]
mod types;
#[cfg(feature = "verify")]
pub mod verify;
#[cfg(feature = "compiler")]
mod wasm;

#[cfg(feature = "native")]
pub use compiler::NativeError;
#[cfg(feature = "compiler")]
pub use compiler::{Compiler, Diagnostic, Module};
#[cfg(feature = "native")]
pub use llvm::{Jit, Machine, Object};
