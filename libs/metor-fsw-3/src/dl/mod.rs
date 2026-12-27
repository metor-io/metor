//! Loads packs and registers their systems into a [`SystemTable`].
//!
//! A pack is a separately built library of system types. It lets a target use
//! systems that are not compiled into the host binary. A pack is either a
//! shared library loaded into this process ([`DlPack`]) or a WebAssembly
//! module ([`WasmPack`]). Both export a descriptor listing their systems. One
//! compiled from Python is a [`LangPack`] either way.

#[cfg(feature = "host")]
pub(crate) mod codec;
#[cfg(feature = "host")]
mod loaded;
#[cfg(feature = "host")]
mod pack;
#[cfg(feature = "host")]
mod pack_ref;
#[cfg(feature = "host")]
pub mod slot;
#[cfg(feature = "host")]
pub mod store;

use metor_fsw_3_ring::RingBuffer;

use crate::coordinator::MakeError;
use crate::pack::ABI_VERSION;
use crate::wasm::{Trap, WasmError};

#[cfg(feature = "host")]
pub use loaded::Pack;
#[cfg(feature = "host")]
pub use pack::{DlPack, DlStep};
#[cfg(feature = "host")]
pub(crate) use pack::{is_loaded, is_verified, mark_verified};
#[cfg(feature = "host")]
pub use pack_ref::{PackKind, PackRef, WASM_TRIPLE, cdylib_name, triple, wasm_name};

/// An error from opening a pack.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(feature = "host", derive(miette::Diagnostic))]
pub enum PackError {
    #[cfg(feature = "host")]
    #[error("loading the pack: {0}")]
    #[diagnostic(code(M0420))]
    Open(#[source] libloading::Error),
    #[error("pack does not export `{0}`")]
    #[cfg_attr(feature = "host", diagnostic(code(M0421)))]
    MissingSymbol(&'static str),
    #[error("pack is built against ABI {found}, host expects ABI {expected}")]
    #[cfg_attr(
        feature = "host",
        diagnostic(code(M0422), help("rebuild the pack against this metor"))
    )]
    AbiMismatch { found: u32, expected: u32 },
    #[error("the pack's descriptor did not decode")]
    #[cfg_attr(feature = "host", diagnostic(code(M0423)))]
    Decode,
    #[error("pack descriptor exceeds {capacity} bytes")]
    #[cfg_attr(feature = "host", diagnostic(code(M0424)))]
    DescriptorTooLarge { capacity: usize },
    #[error("pack descriptor export failed with status {0}")]
    #[cfg_attr(feature = "host", diagnostic(code(M0425)))]
    DescriptorStatus(u32),
    #[error("reading the module: {0}")]
    #[cfg_attr(feature = "host", diagnostic(code(M0426)))]
    Read(#[source] std::io::Error),
    #[error("the module: {0}")]
    #[cfg_attr(feature = "host", diagnostic(code(M0427)))]
    Wasm(#[from] WasmError),
    #[error("the module trapped: {0}")]
    #[cfg_attr(feature = "host", diagnostic(code(M0428)))]
    Trap(#[from] Trap),
    #[error("pack was compiled for module version {found}, host expects version {expected}")]
    #[cfg_attr(
        feature = "host",
        diagnostic(code(M0429), help("run `metor pack dev` with this metor"))
    )]
    ManifestMismatch { found: u32, expected: u32 },
}

impl PackError {
    /// Refuses a pack built against an ABI other than [`ABI_VERSION`].
    pub(crate) fn check_abi(found: u32) -> Result<(), Self> {
        match found {
            ABI_VERSION => Ok(()),
            found => Err(Self::AbiMismatch {
                found,
                expected: ABI_VERSION,
            }),
        }
    }
}

/// The system type name that [`DlSlot`](slot::DlSlot) is registered under.
#[cfg(feature = "host")]
pub const SLOT_TYPE: &str = "fsw.dl_slot";

/// An instance's input and output rings.
#[derive(Clone, Copy, Debug)]
pub struct InstanceRings<'a> {
    pub inputs: &'a [Vec<&'a RingBuffer>],
    pub outputs: &'a [&'a RingBuffer],
}

impl From<PackError> for MakeError {
    /// A trap means the guest panicked. Any other failure is the host's.
    fn from(error: PackError) -> Self {
        match error {
            PackError::Trap(trap) => MakeError::Panicked(trap.to_string()),
            error => MakeError::Wasm(error.to_string()),
        }
    }
}
