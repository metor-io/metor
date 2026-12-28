//! Runtime ABI and host context for invoking natively compiled `metor-lang` code.
//!
//! Each compiled function takes a `*mut Context`, an optional output pointer
//! (for non-void return values), and its arguments, returning
//! [`RAN`] on success or a non-zero trap status code. Compiled functions never
//! unwind.
//!
//! Whatever a WebAssembly module exports as `NAME` is `NAME.call` here. For a
//! host that does not know a function's type when it is built, each one in
//! [`Manifest::functions`](crate::manifest::Manifest::functions), and each in
//! [`constructors`](crate::manifest::Manifest::constructors) that has parameters,
//! is also exported as an [`Invoke`], called `NAME.invoke`. A constructor without
//! any only takes the memory to fill.

#[cfg(feature = "run")]
use crate::manifest::Manifest;
#[cfg(feature = "run")]
use crate::{kernels, text};

/// Symbol name exporting the embedded [`Manifest`]:
/// an 8-byte little-endian `u64` byte length followed by UTF-8 JSON bytes.
pub const MANIFEST: &str = crate::manifest::SECTION;

/// Stack budget in bytes permitted per native call.
///
/// The calling thread must have sufficient additional stack beyond this budget
/// for host frames and any Rust/kernel functions reached by the call.
pub const STACK: usize = 256 * 1024;

/// What a function returns when it ran.
pub const RAN: i32 = 0;
/// Trap status: an index or slice length was out of range.
pub const OUT_OF_RANGE: i32 = 2;
/// Trap status: integer division or modulo by zero.
pub const DIVIDED_BY_ZERO: i32 = 3;
/// Trap status: call exceeded the [`STACK`] budget.
pub const STACK_OVERFLOW: i32 = 4;

/// Returns a human-readable description for a native trap status code, or
/// `None` for any other, such as [`RAN`].
pub fn describe(status: i32) -> Option<&'static str> {
    match status {
        OUT_OF_RANGE => Some("index or length out of range"),
        DIVIDED_BY_ZERO => Some("integer division by zero"),
        STACK_OVERFLOW => Some("stack overflow"),
        _ => None,
    }
}

/// Calls a function, given where to leave its result, and a list with the address
/// of each argument.
///
/// The address of a `Slice` or a `str` is that of its 16 bytes: the address of
/// its first element, and a `usize` that says how many there are. For the `None`
/// of an optional argument it is null, and otherwise that of the value. A
/// constructor's first argument is the memory to fill.
#[cfg(feature = "run")]
pub type Invoke = unsafe extern "C" fn(*mut Context, *mut u8, *const *const u8) -> i32;

/// Per-call runtime context shared between host and natively compiled code.
///
/// Not `Send` or `Sync`; each thread must use its own `Context`.
///
/// Compiled code reads the first three fields at fixed offsets (`0`, `usize`,
/// `2 * usize`): `stack_limit`, `log`, and `kernels`.
#[cfg(feature = "run")]
#[derive(Debug)]
#[repr(C)]
pub struct Context {
    /// Lowest stack address compiled code may reach (assuming a downward-growing
    /// stack). Initialized to `usize::MAX` so omitting [`enter`](Self::enter)
    /// deterministically triggers [`STACK_OVERFLOW`].
    stack_limit: usize,
    /// Pointer to the host log buffer described by [`Log`](crate::manifest::Log),
    /// or null if the manifest has no log sites.
    log: *mut u8,
    /// Pointer to the owned kernel function-pointer table. Stored as a raw
    /// pointer + length rather than `Box<[_]>` so moving `Context` or taking
    /// `&mut self` never invalidates pointers read by compiled code under
    /// Stacked Borrows.
    kernels: *const *const (),
    kernels_len: usize,
}

#[cfg(feature = "run")]
const _: () = {
    assert!(core::mem::offset_of!(Context, stack_limit) == 0);
    assert!(core::mem::offset_of!(Context, log) == size_of::<usize>());
    assert!(core::mem::offset_of!(Context, kernels) == 2 * size_of::<usize>());
};

#[cfg(feature = "run")]
impl Drop for Context {
    fn drop(&mut self) {
        let slice = core::ptr::slice_from_raw_parts_mut(self.kernels.cast_mut(), self.kernels_len);
        // SAFETY: `self.kernels` and `self.kernels_len` came from
        // `Box::into_raw` on a `Box<[*const ()]>` in `Context::new`, and no
        // compiled code is executing when `Context` is dropped.
        drop(unsafe { Box::from_raw(slice) });
    }
}

/// Error returned by [`Context::new`] when a manifest references a built-in
/// kernel not provided by this host.
#[cfg(feature = "run")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingKernel {
    name: String,
}

#[cfg(feature = "run")]
impl MissingKernel {
    /// Returns the name of the missing kernel symbol.
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(feature = "run")]
impl std::fmt::Display for MissingKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "host does not provide required kernel `{}`", self.name)
    }
}

#[cfg(feature = "run")]
impl std::error::Error for MissingKernel {}

#[cfg(feature = "run")]
impl Context {
    /// Creates a `Context` resolving all `nox` kernels required by `manifest`.
    ///
    /// `log` must point to a zero-initialized buffer sized per
    /// [`Log`](crate::manifest::Log) whenever compiled code that logs is
    /// invoked; it may be null when `manifest.log` is `None`.
    ///
    /// # Errors
    ///
    /// Returns [`MissingKernel`] for the first required kernel not provided by
    /// this host.
    pub fn new(manifest: &Manifest, log: *mut u8) -> Result<Self, MissingKernel> {
        let table: Box<[*const ()]> = manifest
            .kernels
            .iter()
            .map(|name| kernel(name).ok_or_else(|| MissingKernel { name: name.clone() }))
            .collect::<Result<_, _>>()?;
        let kernels_len = table.len();
        let kernels = Box::into_raw(table).cast::<*const ()>();
        Ok(Context {
            stack_limit: usize::MAX,
            log,
            kernels,
            kernels_len,
        })
    }

    /// Sets the stack limit for the next native call to [`STACK`] bytes below
    /// the current thread's stack pointer and returns a pointer to this context.
    ///
    /// Call this immediately before invoking compiled code on the same thread.
    #[inline(never)]
    pub fn enter(&mut self) -> *mut Context {
        let here = 0_u8;
        self.stack_limit = std::ptr::from_ref(&here).addr().saturating_sub(STACK);
        self
    }
}

/// Resolves a built-in kernel by symbol name.
#[cfg(feature = "run")]
fn kernel(name: &str) -> Option<*const ()> {
    Some(match name {
        "matmul_f32" => kernels::matmul_f32 as *const (),
        "matmul_f64" => kernels::matmul_f64 as *const (),
        "matmul_u8" => kernels::matmul_u8 as *const (),
        "matmul_u16" => kernels::matmul_u16 as *const (),
        "matmul_u32" => kernels::matmul_u32 as *const (),
        "matmul_u64" => kernels::matmul_u64 as *const (),
        "transpose_f32" => kernels::transpose_f32 as *const (),
        "transpose_f64" => kernels::transpose_f64 as *const (),
        "inverse_f32" => kernels::inverse_f32 as *const (),
        "inverse_f64" => kernels::inverse_f64 as *const (),
        "cholesky_f32" => kernels::cholesky_f32 as *const (),
        "cholesky_f64" => kernels::cholesky_f64 as *const (),
        _ => return kernels::math(name).or_else(|| text::find(name)),
    })
}

#[cfg(all(test, feature = "run"))]
mod tests {
    use super::*;

    /// Does what compiled code does with a context.
    ///
    /// # Safety
    ///
    /// `context` must be from [`Context::enter`], and its table must have a
    /// `transpose_f64` first.
    unsafe fn compiled(context: *mut Context, out: &mut [f64; 6], from: &[f64; 6]) {
        type Transpose = unsafe extern "C" fn(*mut f64, *const f64, usize, usize);
        // SAFETY: the caller's contract. The fields are at these offsets, which
        // is checked above.
        unsafe {
            let words = context.cast::<usize>();
            assert_ne!(words.read(), usize::MAX);
            let log = words.add(1).cast::<*mut u8>().read();
            log.write(log.read() + 1);
            let kernels = words.add(2).cast::<*const *const ()>().read();
            let transpose: Transpose = std::mem::transmute(kernels.read());
            transpose(out.as_mut_ptr(), from.as_ptr(), 2, 3);
        }
    }

    #[test]
    fn a_context_can_move_between_calls() {
        let manifest = Manifest {
            kernels: vec!["transpose_f64".into(), "inverse_f32".into()],
            ..Manifest::default()
        };
        let mut log = [0_u8; 8];
        let context = Context::new(&manifest, log.as_mut_ptr()).expect("they are there");
        let mut contexts = vec![context];
        let from = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        for _ in 0..3 {
            let mut out = [0.0; 6];
            let context = contexts.last_mut().expect("one");
            // SAFETY: it was just entered, and its first kernel transposes.
            unsafe { compiled(context.enter(), &mut out, &from) };
            assert_eq!(out, [1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
            // Growing moves it.
            let more = Context::new(&Manifest::default(), std::ptr::null_mut());
            contexts.insert(0, more.expect("it needs none"));
        }
        drop(contexts);
        assert_eq!(log[0], 3);
    }

    #[test]
    fn a_missing_kernel_is_named() {
        let manifest = Manifest {
            kernels: vec!["transpose_f64".into(), "absent".into()],
            ..Manifest::default()
        };
        let missing = Context::new(&manifest, std::ptr::null_mut()).expect_err("no such kernel");
        assert_eq!(missing.name(), "absent");
    }
}
