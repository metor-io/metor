//! Matrix kernels that `metor-lang` links into compiled WASM modules.
//!
//! Implementations live in `kernels.rs`, declarations in `src/prelude.py`, and
//! linking constraints in `src/library.rs`.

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
const SLOTS: usize = 64;

struct State {
    /// Byte offset of the next free byte in `bytes`.
    top: usize,
    /// Number of currently live allocations.
    live: usize,
    /// LIFO log of recent allocations `(start, prev_top, freed)` so temporary
    /// allocations and their alignment padding are reclaimed even when `faer`
    /// retains an earlier block.
    slots: [(usize, usize, bool); SLOTS],
    depth: usize,
}

/// Fixed-size bump arena for matrices too large for the WASM stack.
///
/// Reclaims temporary allocations (including alignment padding and out-of-order
/// frees above a retained block) without growing WASM linear memory.
#[repr(align(16))]
struct Arena {
    bytes: UnsafeCell<[u8; SIZE]>,
    state: UnsafeCell<State>,
}

// SAFETY: WebAssembly execution here is single-threaded.
unsafe impl Sync for Arena {}

// SAFETY: Every returned non-null pointer lies within `self.bytes`, satisfies
// `layout.align()`, and does not overlap any other live allocation.
unsafe impl GlobalAlloc for Arena {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Single-threaded WASM module; no concurrent mutable access.
        let state = unsafe { &mut *self.state.get() };
        let base = self.bytes.get().addr();
        let Some(aligned) = base
            .checked_add(state.top)
            .and_then(|addr| addr.checked_next_multiple_of(layout.align()))
        else {
            return null_mut();
        };
        let start = aligned - base;
        let Some(end) = start.checked_add(layout.size()) else {
            return null_mut();
        };
        if end > SIZE {
            return null_mut();
        }
        let prev_top = state.top;
        state.top = end;
        state.live += 1;
        if state.depth < SLOTS {
            state.slots[state.depth] = (start, prev_top, false);
            state.depth += 1;
        }
        // SAFETY: `start <= end <= SIZE`, so `start` is within `self.bytes`.
        unsafe { self.bytes.get().cast::<u8>().add(start) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: Single-threaded WASM module; no concurrent mutable access.
        let state = unsafe { &mut *self.state.get() };
        state.live = state.live.saturating_sub(1);
        if state.live == 0 {
            state.top = 0;
            state.depth = 0;
            return;
        }
        let start = block.addr() - self.bytes.get().addr();
        if let Some(pos) = state.slots[..state.depth]
            .iter()
            .rposition(|&(slot_start, _, freed)| !freed && slot_start == start)
        {
            state.slots[pos].2 = true;
            while state.depth > 0 && state.slots[state.depth - 1].2 {
                state.depth -= 1;
                state.top = state.slots[state.depth].1;
            }
        } else if start.checked_add(layout.size()) == Some(state.top) {
            state.top = start;
        }
    }
}

#[global_allocator]
static ARENA: Arena = Arena {
    bytes: UnsafeCell::new([0; SIZE]),
    state: UnsafeCell::new(State {
        top: 0,
        live: 0,
        slots: [(0, 0, false); SLOTS],
        depth: 0,
    }),
};
