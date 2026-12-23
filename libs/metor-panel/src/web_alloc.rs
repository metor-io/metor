//! The browser build's global allocator: std's dlmalloc, growing wasm memory
//! in large steps.
//!
//! std's wasm allocator grows memory by exactly what each allocation needs,
//! a 64 KiB page at a time. Every `memory.grow` detaches the JS view of
//! memory, and a session that fills hundreds of MB this way spends much of
//! its load growing. Growing by at least [`STEP_PAGES`] (or a fraction of
//! what's there, for big heaps) makes that a few dozen calls.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::UnsafeCell;
use std::ptr;

const PAGE: usize = 64 * 1024;
/// The least the heap grows by at once (16 MiB).
const STEP_PAGES: usize = (16 * 1024 * 1024) / PAGE;

struct ChunkedGrow;

unsafe impl dlmalloc::Allocator for ChunkedGrow {
    fn alloc(&self, size: usize) -> (*mut u8, usize, u32) {
        let min_pages = size.div_ceil(PAGE).max(1);
        let cur_pages = core::arch::wasm32::memory_size(0);
        let want_pages = min_pages.max(STEP_PAGES).max(cur_pages / 8);
        // Try the geometric step, then a fixed 16 MiB step, and only fall back
        // to the bare request when almost at the 4 GiB limit.
        for pages in [want_pages, STEP_PAGES.max(min_pages), min_pages] {
            let prev = core::arch::wasm32::memory_grow(0, pages);
            if prev != usize::MAX {
                let base = prev.wrapping_mul(PAGE);
                let len = pages.wrapping_mul(PAGE);
                // A region ending at 2^32 wraps `base + len` to 0; keep its
                // last bytes out of dlmalloc's hands.
                let len = if len == 0 || base.wrapping_add(len) == 0 {
                    len.wrapping_sub(16)
                } else {
                    len
                };
                return (base as *mut u8, len, 0);
            }
        }
        (ptr::null_mut(), 0, 0)
    }

    fn remap(&self, _: *mut u8, _: usize, _: usize, _: bool) -> *mut u8 {
        ptr::null_mut()
    }

    fn free_part(&self, _: *mut u8, _: usize, _: usize) -> bool {
        false
    }

    fn free(&self, _: *mut u8, _: usize) -> bool {
        false
    }

    fn can_release_part(&self, _: u32) -> bool {
        false
    }

    fn allocates_zeros(&self) -> bool {
        true
    }

    fn page_size(&self) -> usize {
        PAGE
    }
}

struct Global(UnsafeCell<dlmalloc::Dlmalloc<ChunkedGrow>>);

// SAFETY: the browser build has no threads (no `atomics` target feature),
// so the allocator is never entered from two places at once.
#[cfg(not(target_feature = "atomics"))]
unsafe impl Sync for Global {}

#[global_allocator]
static ALLOC: Global = Global(UnsafeCell::new(dlmalloc::Dlmalloc::new_with_allocator(
    ChunkedGrow,
)));

unsafe impl GlobalAlloc for Global {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { (*self.0.get()).malloc(layout.size(), layout.align()) };
        profile::allocated(ptr, layout.size());
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { (*self.0.get()).calloc(layout.size(), layout.align()) };
        profile::allocated(ptr, layout.size());
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        profile::freed(ptr, layout.size());
        unsafe { (*self.0.get()).free(ptr, layout.size(), layout.align()) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new = unsafe { (*self.0.get()).realloc(ptr, layout.size(), layout.align(), new_size) };
        if !new.is_null() {
            profile::freed(ptr, layout.size());
            profile::allocated(new, new_size);
        }
        new
    }
}

/// Heap accounting for the `heap-profile` feature, and nothing without it.
#[cfg(not(feature = "heap-profile"))]
mod profile {
    #[inline(always)]
    pub(super) fn allocated(_: *mut u8, _: usize) {}
    #[inline(always)]
    pub(super) fn freed(_: *mut u8, _: usize) {}
}

/// A sampling heap profiler. One allocation in every [`profile::INTERVAL`]
/// bytes is reported to the page's `metorHeapSample(ptr, size, weight)`, which
/// can take a stack, and its release to `metorHeapFree(ptr)`. The page must
/// define both before it loads the module.
#[cfg(feature = "heap-profile")]
mod profile {
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
    use wasm_bindgen::prelude::wasm_bindgen;

    #[wasm_bindgen]
    extern "C" {
        // Numbers only: anything else would allocate, and re-enter.
        #[wasm_bindgen(js_name = metorHeapSample)]
        fn heap_sample(ptr: u32, size: u32, weight: u32);
        #[wasm_bindgen(js_name = metorHeapFree)]
        fn heap_free(ptr: u32);
    }

    /// Bytes allocated between samples.
    const INTERVAL: usize = 256 * 1024;
    static SINCE: AtomicUsize = AtomicUsize::new(0);
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);
    /// One bit per 16 bytes of address space: whether a sampled block starts there.
    static SAMPLED: [AtomicU32; 1 << 23] = [const { AtomicU32::new(0) }; 1 << 23];

    fn bit(ptr: *mut u8) -> (&'static AtomicU32, u32) {
        let at = ptr as usize / 16;
        (&SAMPLED[at / 32], 1 << (at % 32))
    }

    pub(super) fn allocated(ptr: *mut u8, size: usize) {
        if ptr.is_null() {
            return;
        }
        let live = LIVE.load(Relaxed) + size;
        LIVE.store(live, Relaxed);
        PEAK.fetch_max(live, Relaxed);
        let since = SINCE.load(Relaxed) + size;
        if since < INTERVAL {
            SINCE.store(since, Relaxed);
            return;
        }
        SINCE.store(since % INTERVAL, Relaxed);
        let (word, mask) = bit(ptr);
        word.store(word.load(Relaxed) | mask, Relaxed);
        heap_sample(ptr as u32, size as u32, (since - since % INTERVAL) as u32);
    }

    pub(super) fn freed(ptr: *mut u8, size: usize) {
        LIVE.store(LIVE.load(Relaxed) - size, Relaxed);
        let (word, mask) = bit(ptr);
        let bits = word.load(Relaxed);
        if bits & mask != 0 {
            word.store(bits & !mask, Relaxed);
            heap_free(ptr as u32);
        }
    }

    /// Bytes allocated and not freed.
    #[wasm_bindgen]
    pub fn heap_live() -> f64 {
        LIVE.load(Relaxed) as f64
    }

    /// The most [`heap_live`] has been.
    #[wasm_bindgen]
    pub fn heap_peak() -> f64 {
        PEAK.load(Relaxed) as f64
    }
}
