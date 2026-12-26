//! What a host needs to call compiled machine code.
//!
//! Each function takes a [`Context`], then its result's address if it has a
//! result, then its arguments. It returns [`RAN`](crate::manifest::RAN), or
//! why it stopped. It never unwinds. A function `f` is exported as `f.call`.
//!
//! A system's `NAME.init`, `NAME.params`, and `NAME.step` take a [`Context`]
//! and then what they take in WASM. `NAME.step` returns its status as it does
//! there, or why it stopped.

#[cfg(feature = "run")]
use crate::kernels;
#[cfg(feature = "run")]
use crate::manifest::Manifest;

/// The export that holds the [`Manifest`](crate::manifest::Manifest): how many
/// bytes it takes, as a little-endian `u64`, and then its JSON.
pub const MANIFEST: &str = "metor.manifest";

/// How much of its thread's stack a call can use. A thread needs more than
/// this, for whatever the call reaches in Rust.
pub const STACK: usize = 256 * 1024;

/// A step stopped because an index or a length was out of range.
pub const OUT_OF_RANGE: i32 = 2;
/// A step stopped because it divided an integer by zero.
pub const DIVIDED_BY_ZERO: i32 = 3;
/// A step stopped because it needed more than [`STACK`].
pub const STACK_OVERFLOW: i32 = 4;

/// Says why a call stopped, if `status` is a reason that it can.
pub fn describe(status: i32) -> Option<&'static str> {
    match status {
        OUT_OF_RANGE => Some("an index or a length is out of range"),
        DIVIDED_BY_ZERO => Some("an integer is divided by zero"),
        STACK_OVERFLOW => Some("the stack is full"),
        _ => None,
    }
}

/// What compiled code shares with its host. One thread uses it at a time.
#[cfg(feature = "run")]
#[derive(Debug)]
#[repr(C)]
pub struct Context {
    /// The lowest address the stack can reach.
    stack_limit: usize,
    log: *mut u8,
    /// The address of `table`'s elements. Compiled code knows this much.
    kernels: *const *const (),
    table: Box<[*const ()]>,
}

#[cfg(feature = "run")]
impl Context {
    /// `log` is the address of what [`Log`](crate::manifest::Log) describes,
    /// all zeros at first. It can be null if the manifest has no log.
    ///
    /// # Errors
    ///
    /// Returns the name of a function that the code calls and this host does
    /// not have.
    pub fn new(manifest: &Manifest, log: *mut u8) -> Result<Self, String> {
        let table = manifest.kernels.iter();
        let table = table.map(|name| kernel(name).ok_or_else(|| name.clone()));
        let table: Box<[_]> = table.collect::<Result<_, _>>()?;
        Ok(Context {
            stack_limit: 0,
            log,
            kernels: table.as_ptr(),
            table,
        })
    }

    /// Lets the next call use [`STACK`] bytes of this thread's stack.
    #[inline(never)]
    pub fn enter(&mut self) -> *mut Context {
        let here = 0_u8;
        self.stack_limit = std::ptr::from_ref(&here).addr().saturating_sub(STACK);
        self
    }
}

/// Finds one of nox's functions, which are in the host so that compiled code
/// can be linked without a Rust toolchain.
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
