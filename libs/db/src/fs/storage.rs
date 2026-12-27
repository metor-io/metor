use std::{io, path::Path};

/// A fixed-size byte region backing an append log: a memory-mapped file
/// natively, a 16-byte-aligned heap buffer in the browser.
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
    #[cfg(target_family = "wasm")]
    Heap(#[allow(dead_code)] std::sync::Arc<super::mem::MemBuf>),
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

#[cfg(windows)]
fn set_sparse(file: &std::fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let mut bytes_returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
fn map_native(file: &std::fs::File) -> io::Result<Storage> {
    #[cfg(unix)]
    let map = memmap2::MmapRaw::map_raw(std::os::fd::AsRawFd::as_raw_fd(file))?;
    #[cfg(windows)]
    let map = memmap2::MmapRaw::map_raw(std::os::windows::io::AsRawHandle::as_raw_handle(file))?;
    Ok(Storage {
        ptr: map.as_mut_ptr(),
        len: map.len(),
        owner: Owner::Mmap(map),
    })
}

impl Storage {
    /// Creates a new fixed-size mapping at `path` (failing if it already exists).
    pub fn create(path: impl AsRef<Path>, size: u64) -> io::Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        {
            use std::io::{Seek, SeekFrom, Write as _};
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .read(true)
                .open(path)?;
            #[cfg(windows)]
            if let Err(e) = set_sparse(&file) {
                tracing::warn!(%e, "failed to mark append log sparse; file will pre-allocate its full size");
            }
            file.seek(SeekFrom::Start(size))?;
            file.write_all(&[0])?;
            map_native(&file)
        }
        #[cfg(target_family = "wasm")]
        {
            let buf = super::mem::create_mapped(path.as_ref(), size)?;
            Ok(Storage {
                ptr: buf.as_ptr(),
                len: buf.len(),
                owner: Owner::Heap(buf),
            })
        }
    }

    /// Opens an existing mapping at `path`.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .read(true)
                .open(path)?;
            map_native(&file)
        }
        #[cfg(target_family = "wasm")]
        {
            let buf = super::mem::open_mapped(path.as_ref())?;
            Ok(Storage {
                ptr: buf.as_ptr(),
                len: buf.len(),
                owner: Owner::Heap(buf),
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
