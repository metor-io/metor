//! What `std` would provide.

use core::alloc::{GlobalAlloc, Layout};
use core::panic::PanicInfo;

unsafe extern "C" {
    fn aligned_alloc(align: usize, size: usize) -> *mut u8;
    fn free(at: *mut u8);
    safe fn abort() -> !;
}

/// The allocator of the C library. Only large matrices need it.
struct CAllocator;

// SAFETY: `aligned_alloc` gives memory of this size and alignment, or null. Its size has
// to be a multiple of the alignment.
unsafe impl GlobalAlloc for CAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(16);
        // SAFETY: this only needs a power of two, and such a size.
        unsafe { aligned_alloc(align, layout.size().next_multiple_of(align)) }
    }

    unsafe fn dealloc(&self, at: *mut u8, _: Layout) {
        // SAFETY: the caller says that it is from `alloc`.
        unsafe { free(at) }
    }
}

#[global_allocator]
static ALLOCATOR: CAllocator = CAllocator;

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    abort()
}

// The precompiled `core` and `alloc` name `rust_eh_personality`, to unwind. We abort
// instead. This is weak, so that one in a Rust library that has `std` goes before it.
#[cfg(target_vendor = "apple")]
core::arch::global_asm!(
    ".globl _rust_eh_personality",
    ".weak_definition _rust_eh_personality",
    "_rust_eh_personality:",
    "ret",
);
#[cfg(not(target_vendor = "apple"))]
core::arch::global_asm!(".weak rust_eh_personality", "rust_eh_personality:", "ret");
