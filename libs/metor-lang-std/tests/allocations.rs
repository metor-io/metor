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

const FROM: usize = 1 << 16;

/// How often a call of `name` through wasmi allocates, with an `n x n` matrix of `f64`
/// that has an inverse at [`FROM`].
fn count(name: &str, n: u32, args: &[Val], results: &mut [Val]) -> usize {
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
    let mut run = || {
        let before = COUNT.get();
        func.call(&mut store, args, results).expect("no trap");
        COUNT.get() - before
    };
    // The first call can set something up.
    run();
    run()
}

/// How often it allocates to work on such a matrix.
fn count_matrix(name: &str, n: u32) -> usize {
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
    count(name, n, &args, &mut [])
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
            assert_eq!(count_matrix(name, n), 0, "{name} for {n}x{n}");
        }
    }
    // It does count.
    assert!(count_matrix("nox_inverse_f64", 40) > 0);
}

#[test]
fn text_allocates_nothing() {
    // The matrix is no more than zeros there, which is a view of no text.
    let [out, len, room] = [0, 512, 400].map(Val::I32);
    let text = Val::I32(1024);
    let args = [out.clone(), text.clone()];
    assert_eq!(count("metor_parse_f64", 1, &args, &mut []), 0);
    let fixed = i64::from(b'f') << 8;
    for (name, value, style) in [
        ("metor_format_f64", Val::F64(1e300.into()), fixed),
        ("metor_format_f64", Val::F64(1.25e-9.into()), 0),
        ("metor_format_f32", Val::F32(0.1.into()), 0),
        ("metor_format_u64", Val::I64(-1), 0),
        ("metor_format_text", text, 9 << 53),
    ] {
        let args = [
            out.clone(),
            len.clone(),
            value,
            Val::I64(style),
            room.clone(),
        ];
        let mut fits = [Val::I32(0)];
        assert_eq!(count(name, 1, &args, &mut fits), 0, "{name}");
    }
}
