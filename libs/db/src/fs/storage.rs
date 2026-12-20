use std::io;

use super::File;

/// A fixed-size byte region backing an append log: a memory-mapped file
/// natively, the in-memory file's buffer in the browser.
///
/// It hands out raw pointers rather than slices because the log's single
/// writer appends while readers hold slices of the committed prefix; the log
/// is what keeps those two regions apart.
pub struct Storage {
    ptr: *mut u8,
    len: usize,
    owner: Owner,
}

enum Owner {
    #[cfg(not(target_family = "wasm"))]
    Mmap(memmap2::MmapRaw),
    // Held to keep the buffer alive (and its length fixed) while mapped.
    #[cfg(target_family = "wasm")]
    Heap(#[allow(dead_code)] super::mem::Mapping),
}

// SAFETY: the region is plain bytes, shared the way an mmap is; the append
// log's protocol (one writer, readers below `committed_len`) governs access.
unsafe impl Send for Storage {}
unsafe impl Sync for Storage {}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage").field("len", &self.len).finish()
    }
}

impl Storage {
    /// Maps all of `file`, read-write.
    pub fn map(file: &File) -> io::Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        {
            #[cfg(unix)]
            let map = memmap2::MmapRaw::map_raw(std::os::fd::AsRawFd::as_raw_fd(file))?;
            #[cfg(windows)]
            let map =
                memmap2::MmapRaw::map_raw(std::os::windows::io::AsRawHandle::as_raw_handle(file))?;
            Ok(Storage {
                ptr: map.as_mut_ptr(),
                len: map.len(),
                owner: Owner::Mmap(map),
            })
        }
        #[cfg(target_family = "wasm")]
        {
            let mapping = file.map()?;
            Ok(Storage {
                ptr: mapping.ptr(),
                len: mapping.len(),
                owner: Owner::Heap(mapping),
            })
        }
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Writes the region back to its file; a no-op in memory.
    pub fn flush(&self) -> io::Result<()> {
        match &self.owner {
            #[cfg(not(target_family = "wasm"))]
            Owner::Mmap(map) => map.flush(),
            #[cfg(target_family = "wasm")]
            Owner::Heap(_) => Ok(()),
        }
    }
}
