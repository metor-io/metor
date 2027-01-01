//! The rewrite of `metor-lang`. `libs/metor-lang/docs/rewrite.md` has the
//! design, and says what is built.
//!
//! ```
//! let mut compiler = metor_lang_next::Compiler::default();
//! compiler.set_file("twice", "@export\ndef twice(x: f64) -> f64:\n    return x * 2.0\n");
//! let module = compiler.compile().expect("no errors");
//! assert_eq!(&module.wasm[..4], b"\0asm");
//! ```
//!
//! Each step reads only what the one before it made:
//!
//! 1. `syntax` parses, and `db` finds what each name means.
//! 2. `check` finds types, and makes a `tree`.
//! 3. `lower` turns that into `mir`.
//! 4. `flow` checks what depends on the order that things run in.
//! 5. `inline` puts small functions where they are called.
//! 6. `wasm` and `link` make a module, `llvm` makes machine code, or `verify` runs the
//!    MIR. `host` says what is in it, and `describe` tells the host.

#![warn(missing_debug_implementations, unreachable_pub)]

#[cfg(feature = "native")]
mod build;
mod check;
mod compiler;
mod db;
mod describe;
mod flow;
mod host;
mod inline;
mod instances;
mod link;
#[cfg(feature = "native")]
mod llvm;
mod lower;
pub mod manifest;
mod mir;
#[cfg(feature = "native")]
mod rust;
mod syntax;
#[cfg(test)]
mod tests;
mod tree;
mod types;
mod unroll;
#[cfg(feature = "verify")]
pub mod verify;
mod wasm;

#[cfg(feature = "native")]
pub use build::Build;
pub use compiler::{Compiler, Diagnostic, Label, Module};
#[cfg(feature = "native")]
pub use llvm::{Jit, Machine, NativeError, Object};
#[cfg(feature = "native")]
pub use metor_lang_std::{Context, Trap};
