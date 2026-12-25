//! Matrix kernels that `metor-lang` links into the modules it compiles.
//!
//! `kernels.rs` holds them. `prelude.py` names them, and
//! `library.rs` says what the module can hold.

#![no_std]

use core::alloc::{GlobalAlloc, Layout};
use core::arch::wasm32::unreachable;
use core::cell::UnsafeCell;
use core::ptr::null_mut;

mod kernels;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unreachable()
}

const SIZE: usize = 1 << 20;

/// Working space for matrices too large for the stack. It is a fixed block, so
/// that a kernel never grows the module's memory, and is empty between calls.
#[repr(align(16))]
struct Arena {
    bytes: UnsafeCell<[u8; SIZE]>,
    /// Where the free part starts.
    top: UnsafeCell<usize>,
}

// SAFETY: a WASM module has one thread.
unsafe impl Sync for Arena {}

// SAFETY: each block is a part of `bytes` that no other live one overlaps.
unsafe impl GlobalAlloc for Arena {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: nothing else holds the state, as there is one thread.
        let top = unsafe { &mut *self.top.get() };
        let base = self.bytes.get().addr();
        let start = (base + *top).next_multiple_of(layout.align()) - base;
        if start + layout.size() > SIZE {
            return null_mut();
        }
        *top = start + layout.size();
        // SAFETY: the block is within `bytes`.
        unsafe { self.bytes.get().cast::<u8>().add(start) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: nothing else holds the state, as there is one thread.
        let top = unsafe { &mut *self.top.get() };
        // faer frees the newest first, but for one small block it keeps.
        let start = block.addr() - self.bytes.get().addr();
        if start + layout.size() == *top {
            *top = start;
        }
    }
}

#[global_allocator]
static ARENA: Arena = Arena {
    bytes: UnsafeCell::new([0; SIZE]),
    top: UnsafeCell::new(0),
};
