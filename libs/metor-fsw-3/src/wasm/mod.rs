//! Runs packs built as WebAssembly modules.
//!
//! Each system instance runs in its own guest, with its own memory. A guest
//! works on copies of the host's rings, so it never touches host memory. Each
//! call into a guest has a fuel budget, so a guest cannot stall a cycle
//! forever.

#[cfg(feature = "host")]
mod abi;
mod guest;
#[cfg(feature = "host")]
mod io;
mod lang;
#[cfg(feature = "host")]
mod pack;
#[cfg(feature = "host")]
mod step;
#[cfg(all(test, feature = "host"))]
mod tests;

use serde::{Deserialize, Serialize};

pub use guest::{PAGE, Trap, WasmError};
pub use lang::{Arg, Called, LangPack, Message, MessageValue, Replay, Sent, Stepped};
#[cfg(feature = "host")]
pub use pack::WasmPack;
#[cfg(feature = "host")]
pub use step::WasmStep;

/// Resource limits for each guest of a module.
///
/// Unset fields use the defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The memory ceiling for each guest, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<usize>,
    /// The fuel each step gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel: Option<u64>,
}

/// The memory ceiling for each guest when the pack does not set one.
const DEFAULT_MEMORY: usize = 16 << 20;

/// The fuel each step gets when the pack does not set a limit.
const DEFAULT_FUEL: u64 = 10_000_000;

/// The fuel for each setup call.
///
/// Setup covers instantiation, reading the descriptor, `def`, `create`, and
/// the allocator calls around them.
const DEFAULT_SETUP_FUEL: u64 = 100 * DEFAULT_FUEL;
