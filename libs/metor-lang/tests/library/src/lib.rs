//! A plain `std` library, with what the linker has to move: constants,
//! variables, function pointers, panics, and SIMD.

use std::cell::Cell;

static DIVISORS: [f64; 3] = [1.0, 3.0, 9.0];

#[unsafe(no_mangle)]
pub extern "C" fn third(x: f64) -> f64 {
    x / std::hint::black_box(&DIVISORS)[1]
}

#[unsafe(no_mangle)]
pub extern "C" fn ninth(x: f64) -> f64 {
    third(third(x))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn first_f64(out: *mut f64, xs: *const f64, _: usize) -> bool {
    unsafe {
        *out = *xs;
        *xs > 0.0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn count(_: *const u8, len: usize, more: i64) -> i64 {
    len as i64 + more
}

thread_local!(static TICKS: Cell<i32> = const { Cell::new(0) });
static STEP: [i32; 2] = [0, 1];

#[unsafe(no_mangle)]
pub extern "C" fn tick() -> i32 {
    TICKS.set(TICKS.get() + std::hint::black_box(&STEP)[1]);
    TICKS.get()
}

trait Shape {
    fn area(&self, x: f64) -> f64;
}

struct Square;
struct Circle(f64);

impl Shape for Square {
    fn area(&self, x: f64) -> f64 {
        x * x
    }
}

impl Shape for Circle {
    fn area(&self, x: f64) -> f64 {
        self.0 * x * x
    }
}

static SHAPES: [&(dyn Shape + Sync); 2] = [&Square, &Circle(3.0)];

/// Calls through a table of pointers in a constant, and panics past its end.
#[unsafe(no_mangle)]
pub extern "C" fn area(shape: usize, x: f64) -> f64 {
    std::hint::black_box(&SHAPES)[shape].area(x)
}

fn double(x: f64) -> f64 {
    x * 2.0
}

fn halve(x: f64) -> f64 {
    x / 2.0
}

/// Calls through a pointer in code.
#[unsafe(no_mangle)]
pub extern "C" fn scale(up: bool, x: f64) -> f64 {
    let f: fn(f64) -> f64 = if up { double } else { halve };
    std::hint::black_box(f)(x)
}

/// Sorts, which checks its bounds, compares through a closure, and panics with
/// a formatted message.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn median(xs: *const f64, len: usize) -> f64 {
    let xs = unsafe { std::slice::from_raw_parts(xs, len) };
    assert!(len <= 32, "{len} is more than 32");
    let mut all = [0.0; 32];
    let all = &mut all[..len];
    all.copy_from_slice(xs);
    all.sort_unstable_by(f64::total_cmp);
    all[len / 2]
}

#[target_feature(enable = "simd128")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sum(xs: *const f64, len: usize) -> f64 {
    use std::arch::wasm32::{f64x2_add, f64x2_extract_lane, f64x2_splat, v128, v128_load};
    let mut sum = f64x2_splat(0.0);
    for i in (0..len).step_by(2) {
        sum = f64x2_add(sum, unsafe { v128_load(xs.add(i).cast::<v128>()) });
    }
    f64x2_extract_lane::<0>(sum) + f64x2_extract_lane::<1>(sum)
}

#[unsafe(no_mangle)]
pub extern "C" fn heap(n: usize) -> usize {
    std::hint::black_box(vec![1_u8; n]).len()
}
