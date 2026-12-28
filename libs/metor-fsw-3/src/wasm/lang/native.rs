//! Runs a pack's machine code, from a shared library.

use core::ptr::NonNull;
use std::sync::Arc;

use libloading::Library;
use metor_lang::manifest::{Log, Manifest, RAN, System, WAITING};
use metor_lang::native::{Context, MANIFEST, describe};

use crate::dl::PackError;
use crate::wasm::guest::WasmError;

use super::logs::HEADER;
use super::step::{Failure, StepArgs};
use super::{BLOCK_ALIGN, Machine};

type FillFn = unsafe extern "C" fn(*mut Context, *mut u8) -> i32;
type StepFn = unsafe extern "C" fn(
    *mut Context,
    *mut u8,
    i64,
    *const u8,
    *const *const u8,
    *const *mut u8,
) -> i32;

/// Bytes of an address in a table.
const ADDRESS: u32 = size_of::<*const u8>() as u32;
/// Upper bound on an embedded manifest section (16 MiB).
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// Reads the manifest of a pack compiled from Python, or `None` if `library`
/// does not export a `metor-lang` manifest symbol.
///
/// # Safety
///
/// `library` must be a trusted shared library built for this host ABI whose
/// exported `MANIFEST` symbol (if present) points to a valid 8-byte
/// little-endian length prefix followed by that many readable bytes.
pub(super) unsafe fn manifest(library: &Library) -> Option<Result<Manifest, PackError>> {
    // SAFETY: caller guarantees that if `MANIFEST` is exported, it points to
    // the length-prefixed JSON manifest format emitted by `metor-lang`.
    let symbol = unsafe { library.get::<*const u8>(MANIFEST.as_bytes()).ok()? };
    let start = *symbol;
    if start.is_null() {
        return Some(Err(PackError::Decode));
    }
    // SAFETY: `start` is non-null and points to at least an 8-byte length
    // prefix per the caller's contract.
    let len = unsafe { u64::from_le_bytes(start.cast::<[u8; 8]>().read_unaligned()) };
    if len > MAX_MANIFEST_BYTES {
        return Some(Err(PackError::Decode));
    }
    let Ok(len) = usize::try_from(len) else {
        return Some(Err(PackError::Decode));
    };
    // SAFETY: `len <= MAX_MANIFEST_BYTES <= isize::MAX` and `start.add(8)` has
    // `len` valid bytes per the `MANIFEST` contract.
    let json = unsafe { core::slice::from_raw_parts(start.add(8), len) };
    Some(super::parse_manifest(json))
}

/// One system's memory, and the library that runs on it.
///
/// Addresses here are offsets into the memory, which starts with the log.
pub(super) struct Native {
    library: Arc<Library>,
    context: Context,
    memory: Memory,
    /// The first free byte.
    next: u32,
}

impl Native {
    /// Reserves all that `system` needs, and these blocks for its queues.
    ///
    /// # Safety
    ///
    /// `library` must be a trusted shared library compiled by `metor-lang`
    /// matching `manifest` and `system`.
    pub(super) unsafe fn new(
        library: &Arc<Library>,
        manifest: &Manifest,
        system: &System,
        queues: &[u32],
    ) -> Result<Self, WasmError> {
        let too_large = || WasmError::TooLarge(usize::MAX);
        let log = match &manifest.log {
            Some(log) => log_end(log).ok_or_else(too_large)?,
            None => 0,
        };
        let input_count = u32::try_from(system.inputs.len()).map_err(|_| too_large())?;
        let input_table = ADDRESS.checked_mul(input_count).ok_or_else(too_large)?;
        let output_count = u32::try_from(system.outputs.len()).map_err(|_| too_large())?;
        let output_table = ADDRESS.checked_mul(output_count).ok_or_else(too_large)?;
        let latches = system.inputs.iter().filter(|input| !input.queue);
        let inputs = latches.map(|input| input.frame.size);
        let outputs = system.outputs.iter().map(|output| output.size());
        let outputs = outputs.collect::<Option<Vec<_>>>().ok_or_else(too_large)?;
        let blocks = [
            log,
            system.state_size,
            system.params_size,
            input_table,
            output_table,
        ];
        let total = inputs
            .chain(outputs)
            .chain(blocks)
            .chain(queues.iter().copied())
            .try_fold(0_u64, |acc, size| {
                acc.checked_add(u64::from(size).checked_add(u64::from(BLOCK_ALIGN))?)
            })
            .ok_or_else(too_large)?;
        let memory = Memory::new(total)?;
        // Pass a null log pointer when the pack does not log so it cannot alias
        // state or params at offset 0.
        let log_ptr = if manifest.log.is_some() {
            memory.0.as_ptr().cast()
        } else {
            core::ptr::null_mut()
        };
        let context = Context::new(manifest, log_ptr).map_err(|missing| {
            WasmError::Manifest(format!(
                "it calls `{}`, which this metor does not have",
                missing.name()
            ))
        })?;
        Ok(Self {
            library: library.clone(),
            context,
            memory,
            next: log,
        })
    }

    fn entry<T: Copy>(&self, system: &System, what: &str) -> Result<T, WasmError> {
        let name = format!("{}.{what}", system.name);
        // SAFETY: the manifest's version fixes the type of each entry point.
        let found = unsafe { self.library.get::<T>(name.as_bytes()) };
        found
            .map(|symbol| *symbol)
            .map_err(|_| WasmError::Manifest(format!("the library has no `{name}` to match")))
    }

    fn at(&self, at: u32) -> *mut u8 {
        let start = self.memory.0.as_ptr().cast::<u8>();
        start.wrapping_add(at as usize)
    }

    fn check(&self, at: u32, len: usize) -> Result<(), WasmError> {
        match (at as usize).checked_add(len) {
            Some(end) if end <= self.memory.0.len() * size_of::<u128>() => Ok(()),
            _ => Err(WasmError::OutOfBounds { offset: at, len }),
        }
    }
}

/// Where a log that starts at 0 ends.
fn log_end(log: &Log) -> Option<u32> {
    log.size.checked_add(HEADER)
}

/// Zeroed memory that compiled code also points into, so nothing here holds a
/// reference to it across a call.
struct Memory(NonNull<[u128]>);

impl Memory {
    fn new(len: u64) -> Result<Self, WasmError> {
        // Every address has to fit a `u32`.
        let len = u32::try_from(len).map_err(|_| WasmError::TooLarge(usize::MAX))?;
        let words = vec![0_u128; (len as usize).div_ceil(size_of::<u128>())];
        Ok(Self(NonNull::from(Box::leak(words.into_boxed_slice()))))
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: `new` leaked it from a box, and nothing runs on it again.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

impl Machine for Native {
    type Step = StepFn;

    const ADDRESS: u32 = ADDRESS;

    fn alloc(&mut self, len: u32) -> Result<u32, WasmError> {
        let at = self
            .next
            .checked_next_multiple_of(BLOCK_ALIGN)
            .ok_or(WasmError::Alloc(len))?;
        let end = at.checked_add(len).ok_or(WasmError::Alloc(len))?;
        self.check(at, len as usize)
            .map_err(|_| WasmError::Alloc(len))?;
        self.next = end;
        Ok(at)
    }

    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), WasmError> {
        self.check(at, bytes.len())?;
        // SAFETY: the range is in the memory, which `bytes` is not part of.
        unsafe {
            self.at(at)
                .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len())
        };
        Ok(())
    }

    fn bytes(&self, at: u32, len: usize) -> Result<&[u8], WasmError> {
        self.check(at, len)?;
        // SAFETY: the range is in the memory, which only changes through
        // `&mut self`.
        Ok(unsafe { core::slice::from_raw_parts(self.at(at), len) })
    }

    fn write_address(&mut self, slot: u32, to: u32) -> Result<(), WasmError> {
        self.check(to, 0)?;
        let address = self.at(to).expose_provenance();
        self.write(slot, &address.to_ne_bytes())
    }

    fn call_initializer(&mut self, system: &System, what: &str, at: u32) -> Result<(), PackError> {
        let fill: FillFn = self.entry(system, what)?;
        let to = self.at(at);
        // SAFETY: the caller reserved what the manifest says it fills.
        match unsafe { fill(self.context.enter(), to) } {
            RAN => Ok(()),
            status => {
                let reason = describe(status).unwrap_or("it returned an unknown status");
                Err(WasmError::Manifest(format!("`{}.{what}`: {reason}", system.name)).into())
            }
        }
    }

    fn step(&self, system: &System) -> Result<StepFn, WasmError> {
        self.entry(system, "step")
    }

    fn run(&mut self, step: StepFn, args: StepArgs) -> Result<i32, Failure> {
        let (state, now, params, inputs, outputs) = args;
        let state_ptr = if state == 0 {
            core::ptr::null_mut()
        } else {
            self.at(state)
        };
        // SAFETY: these are blocks of the sizes in the manifest, and the
        // tables hold addresses of more.
        let status = unsafe {
            step(
                self.context.enter(),
                state_ptr,
                now,
                self.at(params),
                self.at(inputs).cast(),
                self.at(outputs).cast(),
            )
        };
        match describe(status) {
            None if status == RAN || status == WAITING => Ok(status),
            None => Err(Failure::Status),
            Some(reason) => Err(Failure::Stopped(reason)),
        }
    }
}
