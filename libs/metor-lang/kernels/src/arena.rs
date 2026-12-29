//! The allocator behind the kernels in WASM.
//!
//! `metor-lang` tests this file natively, under Miri too.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::null_mut;

const SIZE: usize = 1 << 20;
const SLOTS: usize = 64;

#[derive(Clone, Copy)]
struct Slot {
    start: usize,
    prev_top: usize,
    freed: bool,
}

impl Slot {
    const EMPTY: Self = Slot {
        start: 0,
        prev_top: 0,
        freed: false,
    };
}

struct State {
    /// Byte offset of the next free byte in `bytes`.
    top: usize,
    /// Number of currently live allocations.
    live: usize,
    /// LIFO log of allocations so temporary allocations and their alignment
    /// padding are reclaimed even when `faer` retains an earlier block.
    slots: [Slot; SLOTS],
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
                slots: [Slot::EMPTY; SLOTS],
                depth: 0,
            }),
        }
    }
}

// SAFETY: Single-threaded WebAssembly (`wasm32` without `atomics`) has no
// concurrent threads accessing the arena.
#[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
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
        state.slots[state.depth] = Slot {
            start,
            prev_top,
            freed: false,
        };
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
            .rposition(|slot| !slot.freed && slot.start == start)
        {
            state.slots[pos].freed = true;
            while state.depth > 0 && state.slots[state.depth - 1].freed {
                state.depth -= 1;
                state.top = state.slots[state.depth].prev_top;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Single-threaded test wrapper for placing a 1 MiB `Arena` in static
    /// storage instead of overflowing the test thread stack.
    struct TestArena(Arena);

    // SAFETY: Each test owns its own private `static TestArena` and runs on
    // a single thread.
    unsafe impl Sync for TestArena {}

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).expect("a layout")
    }

    /// Blocks do not overlap, are aligned, and keep what is written to them,
    /// in whatever order they are freed.
    #[test]
    fn allocations_do_not_overlap() {
        // Too large for the stack.
        static ARENA: TestArena = TestArena(Arena::new());
        let arena = &ARENA.0;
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
    fn alloc_returns_null_when_slots_full() {
        static ARENA: TestArena = TestArena(Arena::new());
        let arena = &ARENA.0;
        let one = layout(16, 16);
        // SAFETY: the layout has a size, and each block is freed once.
        unsafe {
            let blocks: Vec<_> = (0..SLOTS).map(|_| arena.alloc(one)).collect();
            assert!(blocks.iter().all(|block| !block.is_null()));
            assert!(arena.alloc(one).is_null());
            arena.dealloc(blocks[SLOTS - 1], one);
            assert_eq!(arena.alloc(one), blocks[SLOTS - 1]);
            assert!(arena.alloc(one).is_null());
        }
    }

    #[test]
    fn full_arena_returns_null_until_freed() {
        // Too large for the stack.
        static ARENA: TestArena = TestArena(Arena::new());
        let arena = &ARENA.0;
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
