//! The allocator behind the kernels in WASM.
//!
//! `metor-lang` tests this file natively, under Miri too.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::null_mut;

const SIZE: usize = 1 << 20;
const SLOTS: usize = 64;

struct State {
    /// Byte offset of the next free byte in `bytes`.
    top: usize,
    /// Number of currently live allocations.
    live: usize,
    /// LIFO log of allocations `(start, prev_top, freed)` so temporary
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
pub(crate) struct Arena {
    bytes: UnsafeCell<[u8; SIZE]>,
    state: UnsafeCell<State>,
}

impl Arena {
    pub(crate) const fn new() -> Self {
        Arena {
            bytes: UnsafeCell::new([0; SIZE]),
            state: UnsafeCell::new(State {
                top: 0,
                live: 0,
                slots: [(0, 0, false); SLOTS],
                depth: 0,
            }),
        }
    }
}

// SAFETY: WebAssembly execution here is single-threaded, and a test keeps its
// arena to itself.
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
        // A block that is not in `slots` would be lost when one below it is
        // freed, and its bytes given out again.
        if end > SIZE || state.depth == SLOTS {
            return null_mut();
        }
        let prev_top = state.top;
        state.top = end;
        state.live += 1;
        state.slots[state.depth] = (start, prev_top, false);
        state.depth += 1;
        // SAFETY: `start <= end <= SIZE`, so `start` is within `self.bytes`.
        unsafe { self.bytes.get().cast::<u8>().add(start) }
    }

    unsafe fn dealloc(&self, block: *mut u8, _: Layout) {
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).expect("a layout")
    }

    /// Blocks do not overlap, are aligned, and keep what is written to them,
    /// in whatever order they are freed.
    #[test]
    fn blocks_are_apart() {
        // Too large for the stack.
        static ARENA: Arena = Arena::new();
        let arena = &ARENA;
        let mut seed = 1_u32;
        let mut random = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        for i in 0..400_u32 {
            if live.len() > 80 || !live.is_empty() && random(3) == 0 {
                let (block, layout, fill) = live.swap_remove(random(live.len() as u32) as usize);
                for at in 0..layout.size() {
                    // SAFETY: the block is live, and `at` is inside it.
                    assert_eq!(unsafe { block.add(at).read() }, fill);
                }
                // SAFETY: it came from this arena with this layout.
                unsafe { arena.dealloc(block, layout) };
                continue;
            }
            let layout = layout(1 + random(300) as usize, 1 << random(8));
            // SAFETY: the layout has a size.
            let block = unsafe { arena.alloc(layout) };
            if block.is_null() {
                // Space comes back from the top, so a few blocks can hold it all.
                for (block, layout, fill) in live.drain(..) {
                    // SAFETY: the block is live and this large, and it came
                    // from this arena with this layout.
                    unsafe {
                        let bytes = core::slice::from_raw_parts(block, layout.size());
                        assert!(bytes.iter().all(|byte| *byte == fill));
                        arena.dealloc(block, layout);
                    }
                }
                continue;
            }
            assert!(block.addr().is_multiple_of(layout.align()));
            // SAFETY: the block is this large.
            unsafe { block.write_bytes(i as u8, layout.size()) };
            live.push((block, layout, i as u8));
        }
    }

    /// Freeing the last block on record must not free one that is not.
    #[test]
    fn more_blocks_than_slots_are_refused() {
        static ARENA: Arena = Arena::new();
        let one = layout(16, 16);
        // SAFETY: the layout has a size, and each block is freed once.
        unsafe {
            let blocks: Vec<_> = (0..SLOTS).map(|_| ARENA.alloc(one)).collect();
            assert!(blocks.iter().all(|block| !block.is_null()));
            assert!(ARENA.alloc(one).is_null());
            ARENA.dealloc(blocks[SLOTS - 1], one);
            assert_eq!(ARENA.alloc(one), blocks[SLOTS - 1]);
            assert!(ARENA.alloc(one).is_null());
        }
    }

    #[test]
    fn a_full_arena_gives_null_until_it_is_freed() {
        // Too large for the stack.
        static ARENA: Arena = Arena::new();
        let arena = &ARENA;
        let (half, more) = (layout(SIZE / 2, 16), layout(SIZE / 2 + 1, 1));
        // SAFETY: the layouts have sizes, and each block is freed once.
        unsafe {
            for _ in 0..3 {
                let first = arena.alloc(half);
                assert!(!first.is_null());
                assert!(arena.alloc(more).is_null());
                // Freed out of order, both come back.
                let second = arena.alloc(half);
                assert!(!second.is_null());
                assert!(arena.alloc(layout(1, 1)).is_null());
                arena.dealloc(first, half);
                arena.dealloc(second, half);
            }
            assert!(arena.alloc(layout(usize::MAX / 4, 1)).is_null());
        }
    }
}
