//! Counts what the functions allocate, since a step of flight software may not.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use metor_lang_std::add_to_linker;
use wasmi::{Engine, Linker, Memory, MemoryType, Store, Val};

struct Counting;

thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });

// SAFETY: this only counts, and leaves the rest to the system.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.set(COUNT.get() + 1);
        // SAFETY: the caller says so.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller says so.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How often a call of `name` through wasmi allocates, for `n x n` matrices of `f64`
/// that have an inverse.
fn count(name: &str, n: u32) -> usize {
    const FROM: usize = 1 << 16;
    let engine = Engine::default();
    let mut store = Store::new(&engine, ());
    let memory = Memory::new(&mut store, MemoryType::new(2, None)).expect("there is room");
    let mut linker = Linker::new(&engine);
    add_to_linker(&mut linker, &mut store, memory).expect("the names differ");
    let func = linker.get(&store, "env", name).and_then(|x| x.into_func());
    let func = func.expect("it is there");
    for i in 0..(n * n) as usize {
        let x: f64 = if i % (n as usize + 1) == 0 { 4.0 } else { 0.01 };
        let written = memory.write(&mut store, FROM + i * 8, &x.to_le_bytes());
        written.expect("it fits");
    }
    let from = Val::I32(FROM as i32);
    let size = Val::I32(n as i32);
    let args = match name {
        "nox_matmul_f64" => vec![
            Val::I32(0),
            from.clone(),
            from,
            size.clone(),
            size.clone(),
            size,
        ],
        _ => vec![Val::I32(0), from, size],
    };
    let mut run = || {
        let before = COUNT.get();
        func.call(&mut store, &args, &mut []).expect("no trap");
        COUNT.get() - before
    };
    // The first call can set something up.
    run();
    run()
}

#[test]
fn small_matrices_allocate_nothing() {
    // Beyond these, what faer works with is too large for the stack.
    for (name, largest) in [
        ("nox_inverse_f64", 21),
        ("nox_cholesky_f64", 24),
        ("nox_matmul_f64", 16),
    ] {
        for n in 1..=largest {
            assert_eq!(count(name, n), 0, "{name} for {n}x{n}");
        }
    }
    // It does count.
    assert!(count("nox_inverse_f64", 40) > 0);
}
