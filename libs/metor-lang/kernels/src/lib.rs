//! Kernels for matrices, mathematics, and text that `metor-lang` links into compiled WASM modules.
//!
//! Implementations live in `kernels.rs` and `text.rs`, declarations in `src/prelude.py`, and
//! linking constraints in `src/library.rs`.

#![no_std]

use core::arch::wasm32::unreachable;

use arena::Arena;

mod arena;
mod kernels;
mod text;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unreachable()
}

#[global_allocator]
static ARENA: Arena = Arena::new();
