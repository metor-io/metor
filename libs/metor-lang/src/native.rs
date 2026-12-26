//! Runtime ABI and host context for invoking natively compiled `metor-lang` code.
//!
//! Each compiled function takes a `*mut Context`, an optional output pointer
//! (for non-void return values), and its arguments, returning
//! [`RAN`](crate::manifest::RAN) on success or a non-zero trap status code.
//! Compiled functions never unwind. A top-level function `f` is exported as
//! `f.call`.
//!
//! System entry points `NAME.init`, `NAME.params`, and `NAME.step` take a
//! `*mut Context` followed by the same parameters as their WebAssembly
//! counterparts.

#[cfg(feature = "run")]
use crate::kernels;
#[cfg(feature = "run")]
use crate::manifest::Manifest;

/// Symbol name exporting the embedded [`Manifest`]:
/// an 8-byte little-endian `u64` byte length followed by UTF-8 JSON bytes.
pub const MANIFEST: &str = crate::manifest::SECTION;

/// Stack budget in bytes permitted per native call.
///
/// The calling thread must have sufficient additional stack beyond this budget
/// for host frames and any Rust/kernel functions reached by the call.
pub const STACK: usize = 256 * 1024;

/// Trap status: an index or slice length was out of range.
pub const OUT_OF_RANGE: i32 = 2;
/// Trap status: integer division or modulo by zero.
pub const DIVIDED_BY_ZERO: i32 = 3;
/// Trap status: call exceeded the [`STACK`] budget.
pub const STACK_OVERFLOW: i32 = 4;

/// Returns a human-readable description for a native trap status code, or
/// `None` for non-trap statuses (such as [`RAN`](crate::manifest::RAN) or
/// [`WAITING`](crate::manifest::WAITING)).
pub fn describe(status: i32) -> Option<&'static str> {
    match status {
        OUT_OF_RANGE => Some("index or length out of range"),
        DIVIDED_BY_ZERO => Some("integer division by zero"),
        STACK_OVERFLOW => Some("stack overflow"),
        _ => None,
    }
}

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

/// Resolves a built-in `nox` matrix kernel by symbol name.
#[cfg(feature = "run")]
fn kernel(name: &str) -> Option<*const ()> {
    Some(match name {
        "matmul_f32" => kernels::matmul_f32 as *const (),
        "matmul_f64" => kernels::matmul_f64 as *const (),
        "transpose_f32" => kernels::transpose_f32 as *const (),
        "transpose_f64" => kernels::transpose_f64 as *const (),
        "inverse_f32" => kernels::inverse_f32 as *const (),
        "inverse_f64" => kernels::inverse_f64 as *const (),
        "cholesky_f32" => kernels::cholesky_f32 as *const (),
        "cholesky_f64" => kernels::cholesky_f64 as *const (),
        _ => return None,
    })
}
