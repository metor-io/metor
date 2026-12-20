use zerocopy::{Immutable, IntoBytes};

use crate::Error;
use crate::fs::OpenOptions;
use crate::fs::Storage;
use std::{
    io::{self, Seek, SeekFrom, Write as _},
    marker::PhantomData,
    mem::offset_of,
    ops::Deref,
    path::Path,
    slice::{self, SliceIndex},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Mark the file sparse so extending it far past EOF leaves a hole instead of
/// allocating the full mapped size on disk. Unix filesystems do this
/// implicitly; NTFS allocates every cluster up to EOF unless the file carries
/// the sparse attribute, so this must run before the file is extended.
#[cfg(windows)]
fn set_sparse(file: &crate::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let mut bytes_returned = 0u32;
    // No input buffer: FILE_SET_SPARSE_BUFFER defaults to SetSparse = TRUE.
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
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn set_sparse(_file: &crate::fs::File) -> std::io::Result<()> {
    Ok(())
}

/// Read-only view of a memory-mapped append-only data file.
///
/// The file begins with a fixed-size header containing `committed_len` and a
/// user-defined `E`, followed by committed payload bytes. Writes are performed
/// exclusively through [`AppendLogWriter`], which advances `committed_len`
/// with release ordering after copying new bytes; readers observe only the
/// committed prefix.
pub struct AppendLog<E> {
    map: Arc<Storage>,
    header_extra: PhantomData<E>,
}

impl<E> Clone for AppendLog<E> {
    fn clone(&self) -> Self {
        Self {
            map: self.map.clone(),
            header_extra: PhantomData,
        }
    }
}

/// Exclusive writer handle for an [`AppendLog`].
///
/// Not `Clone`: requiring `&mut self` on [`AppendLogWriter::write`] ensures
/// at compile time that at most one thread appends to a given mapping at a
/// time, while any number of [`AppendLog`] clones read the committed prefix
/// concurrently.
pub struct AppendLogWriter<E> {
    log: AppendLog<E>,
}

impl<E> std::fmt::Debug for AppendLog<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppendLog")
            .field("capacity", &self.map.len())
            .finish_non_exhaustive()
    }
}

impl<E> std::fmt::Debug for AppendLogWriter<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppendLogWriter")
            .field("capacity", &self.log.map.len())
            .finish_non_exhaustive()
    }
}

impl<E> Deref for AppendLogWriter<E> {
    type Target = AppendLog<E>;

    fn deref(&self) -> &Self::Target {
        &self.log
    }
}

#[repr(C)]
struct Header<E> {
    pub committed_len: AtomicU64,
    pub _reserved: AtomicU64,
    pub extra: E,
}

fn map_file(file: &crate::fs::File) -> io::Result<Arc<Storage>> {
    Ok(Arc::new(Storage::map(file)?))
}

impl<E: IntoBytes + Immutable> AppendLog<E> {
    /// Opens an existing append log for reading and validates its header bounds.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let file = OpenOptions::new().write(true).read(true).open(path)?;
        let map = map_file(&file)?;
        let header_size = size_of::<Header<E>>();
        if map.len() < header_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "append log file is smaller than its header",
            )
            .into());
        }
        let log = Self {
            map,
            header_extra: PhantomData,
        };
        let committed = log.committed_len().load(Ordering::Acquire);
        if committed < header_size as u64 || committed > log.map.len() as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "append log committed_len ({committed}) out of bounds ({header_size}..={})",
                    log.map.len()
                ),
            )
            .into());
        }
        Ok(log)
    }

    /// Returns a slice of data offset into the committed data region of the [`AppendLog`].
    pub fn get(&self, range: impl SliceIndex<[u8], Output = [u8]>) -> Option<&'_ [u8]> {
        self.data().get(range)
    }

    fn header(&self) -> &Header<E> {
        let ptr = self.map.as_ptr();
        // SAFETY: `open` and `with_size` guarantee `map.len() >= size_of::<Header<E>>()`,
        // and mmap base addresses are page-aligned.
        unsafe { &*(ptr as *const Header<E>) }
    }

    /// Returns a reference to the [`AppendLog`]'s `committed_len`.
    ///
    /// Includes the header size, so an empty log has `committed_len == size_of::<Header<E>>()`.
    fn committed_len(&self) -> &AtomicU64 {
        &self.header().committed_len
    }

    /// Returns the extra metadata stored in the header.
    pub fn extra(&self) -> &E {
        &self.header().extra
    }

    /// Returns the current committed payload length, excluding the header.
    pub fn len(&self) -> u64 {
        self.committed_len()
            .load(Ordering::Acquire)
            .saturating_sub(size_of::<Header<E>>() as u64)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the committed payload bytes.
    pub fn data(&self) -> &[u8] {
        let header_size = size_of::<Header<E>>();
        let end = (self.committed_len().load(Ordering::Acquire) as usize)
            .clamp(header_size, self.map.len());
        // SAFETY: Never form a slice over mutable headers or the uncommitted
        // tail. `end` is clamped to `header_size..=map.len()`, and the single
        // writer only ever appends beyond `committed_len`.
        unsafe { slice::from_raw_parts(self.map.as_ptr().add(header_size), end - header_size) }
    }

    pub(crate) fn storage(&self) -> &Arc<Storage> {
        &self.map
    }

    /// Freeze a prefix bounded by its record index, whose commit follows data.
    pub(crate) fn freeze_prefix(&self, len: usize) -> Result<FrozenLog, Error> {
        let offset = size_of::<Header<E>>();
        if len as u64 > self.len() {
            return Err(Error::MapOverflow);
        }
        let extra_offset = offset_of!(Header<E>, extra);
        let mut header = vec![0; offset];
        header[..8].copy_from_slice(&((offset + len) as u64).to_le_bytes());
        header[extra_offset..extra_offset + size_of::<E>()]
            .copy_from_slice(self.extra().as_bytes());
        Ok(FrozenLog {
            map: self.map.clone(),
            offset,
            len,
            header,
        })
    }

    /// Returns the maximum payload capacity in bytes.
    pub fn capacity(&self) -> usize {
        self.map.len() - size_of::<Header<E>>()
    }

    /// Synchronously flushes the mapping to disk.
    pub fn flush(&self) -> Result<(), Error> {
        self.map.flush()?;
        Ok(())
    }
}

impl<E: IntoBytes + Immutable> AppendLogWriter<E> {
    /// Creates a new append log with the default capacity: a sparse 8 GiB
    /// natively, 16 MiB in the browser, where it is real memory up front
    /// (from a 4 GiB address space).
    pub fn create(path: impl AsRef<Path>, extra: E) -> Result<Self, Error> {
        #[cfg(not(target_family = "wasm"))]
        const FILE_SIZE: u64 = 1024 * 1024 * 1024 * 8;
        #[cfg(target_family = "wasm")]
        const FILE_SIZE: u64 = 1024 * 1024 * 16;
        Self::with_size(FILE_SIZE, path, extra)
    }

    /// Creates a new append log mapped to at least `size` bytes.
    pub fn with_size(size: u64, path: impl AsRef<Path>, extra: E) -> Result<Self, Error> {
        let header_size = size_of::<Header<E>>() as u64;
        if size < header_size {
            return Err(Error::MapOverflow);
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .read(true)
            .open(path)?;
        // Sparseness is an efficiency, not a correctness requirement: on a
        // filesystem without it (exFAT, SMB) the log still works, it just
        // pre-allocates its full size, so warn rather than fail.
        if let Err(e) = set_sparse(&file) {
            tracing::warn!(%e, "failed to mark append log sparse; file will pre-allocate its full size");
        }
        file.seek(SeekFrom::Start(size))?;
        file.write_all(&[0])?;
        let map = map_file(&file)?;
        let log = AppendLog {
            map,
            header_extra: PhantomData,
        };
        let extra_offset = offset_of!(Header<E>, extra);
        // SAFETY: `size >= size_of::<Header<E>>()`, so `extra` lies within the
        // mapping and no readers exist yet.
        unsafe {
            let dst = log.map.as_mut_ptr().add(extra_offset);
            let extra_buf = slice::from_raw_parts_mut(dst, size_of::<E>());
            extra_buf.copy_from_slice(extra.as_bytes());
        }
        log.committed_len().store(header_size, Ordering::SeqCst);
        log.header()._reserved.store(0, Ordering::SeqCst);
        Ok(Self { log })
    }

    /// Opens an existing append log for appending.
    ///
    /// Callers must ensure no other [`AppendLogWriter`] concurrently writes to
    /// the same underlying file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self {
            log: AppendLog::open(path)?,
        })
    }

    /// Returns a cloned read-only [`AppendLog`] view sharing the same mapping.
    pub fn log(&self) -> AppendLog<E> {
        self.log.clone()
    }

    /// Consumes the writer and returns a read-only [`AppendLog`] view.
    pub fn into_log(self) -> AppendLog<E> {
        self.log
    }

    /// Appends `buf` to the log and returns the starting payload offset.
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        let end = self.log.committed_len().load(Ordering::Acquire) as usize;
        let head_end = end.checked_add(buf.len()).ok_or(Error::MapOverflow)?;
        if head_end > self.log.map.len() {
            return Err(Error::MapOverflow);
        }
        // SAFETY: `&mut self` guarantees exclusive write access to the
        // uncommitted tail `[end..head_end)`. Concurrent readers only slice
        // bytes below `committed_len`.
        unsafe { slice::from_raw_parts_mut(self.log.map.as_mut_ptr().add(end), buf.len()) }
            .copy_from_slice(buf);

        self.log
            .committed_len()
            .store(head_end as u64, Ordering::Release);
        Ok(end - size_of::<Header<E>>())
    }
}

/// Pins the mapping even if its node is purged or its filename is reused.
/// The header is copied; the body is an immutable committed prefix.
pub(crate) struct FrozenLog {
    map: Arc<Storage>,
    offset: usize,
    len: usize,
    header: Vec<u8>,
}

impl FrozenLog {
    pub(crate) fn parts(&self) -> [&[u8]; 2] {
        // SAFETY: Normal storage writers only append beyond the captured
        // boundary; staging truncation never operates on a published node.
        let data = unsafe { slice::from_raw_parts(self.map.as_ptr().add(self.offset), self.len) };
        [&self.header, data]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_rejects_truncated_and_corrupt_logs() {
        let dir = tempfile::tempdir().unwrap();

        // Smaller than header.
        let tiny = dir.path().join("tiny");
        crate::fs::write(&tiny, [0u8; 8]).unwrap();
        assert!(AppendLog::<u64>::open(&tiny).is_err());

        // Committed length smaller than header size.
        let underflow = dir.path().join("underflow");
        let mut buf = vec![0u8; 64];
        buf[..8].copy_from_slice(&4u64.to_le_bytes());
        crate::fs::write(&underflow, &buf).unwrap();
        assert!(AppendLog::<u64>::open(&underflow).is_err());

        // Committed length past EOF.
        let overflow = dir.path().join("overflow");
        buf[..8].copy_from_slice(&9999u64.to_le_bytes());
        crate::fs::write(&overflow, &buf).unwrap();
        assert!(AppendLog::<u64>::open(&overflow).is_err());
    }
}
