//! Minimal in-memory filesystem for the browser build of `metor-db`.
//!
//! One process-wide tree of directories, small files, and fixed-size mapped
//! regions (`MemBuf`). Removing or renaming over a path leaves any already
//! opened `Arc<MemBuf>` alive, matching POSIX unlinked-mmap semantics.

use std::{
    alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error},
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    ptr::NonNull,
    sync::{Arc, Mutex, MutexGuard},
};

use smallvec::SmallVec;

const BUF_ALIGN: usize = 16;

/// Fixed-size, 16-byte-aligned byte buffer backing an in-memory [`super::Storage`].
///
/// Allocated directly via `alloc_zeroed` and held as a raw `NonNull<u8>` rather
/// than a `Vec<u8>` so concurrent `AppendLog` readers (`&[u8]`) and the single
/// writer (`*mut u8`) on disjoint ranges do not violate `Vec`/`Unique` aliasing
/// or `Header<E>` alignment requirements.
pub(super) struct MemBuf {
    ptr: NonNull<u8>,
    len: usize,
    cap: usize,
}

// SAFETY: `MemBuf` owns plain bytes; access is governed by `AppendLog`'s
// single-writer / committed-prefix protocol, just like an OS mmap.
unsafe impl Send for MemBuf {}
unsafe impl Sync for MemBuf {}

impl MemBuf {
    fn new_zeroed(len: usize) -> io::Result<Self> {
        let cap = len.max(BUF_ALIGN);
        let layout = Layout::from_size_align(cap, BUF_ALIGN)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "buffer too large"))?;
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };
        Ok(Self { ptr, len, cap })
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }
}

impl Drop for MemBuf {
    fn drop(&mut self) {
        let layout = unsafe { Layout::from_size_align_unchecked(self.cap, BUF_ALIGN) };
        unsafe { dealloc(self.ptr.as_ptr(), layout) };
    }
}

/// A directory's entries by name. Paths are walked a name at a time, so an
/// entry holds its own name rather than its whole path: a db is a directory
/// per component, and tens of thousands of them.
type Dir = BTreeMap<Box<OsStr>, Node>;

enum Node {
    Dir(Dir),
    File(Arc<Mutex<Vec<u8>>>),
    Mapped(Arc<MemBuf>),
}

/// The root directory.
static TREE: Mutex<Dir> = Mutex::new(BTreeMap::new());

fn tree() -> MutexGuard<'static, Dir> {
    TREE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The names from the root to `path`, with `.` and `..` resolved.
fn names(path: &Path) -> SmallVec<[&OsStr; 8]> {
    let mut out = SmallVec::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

fn err(kind: io::ErrorKind, path: &Path, msg: &str) -> io::Error {
    io::Error::new(kind, format!("{}: {msg}", path.display()))
}

fn not_found(path: &Path) -> io::Error {
    err(io::ErrorKind::NotFound, path, "not found")
}

fn is_a_dir(path: &Path) -> io::Error {
    err(io::ErrorKind::IsADirectory, path, "is a directory")
}

fn exists(path: &Path) -> io::Error {
    err(io::ErrorKind::AlreadyExists, path, "already exists")
}

/// The directory at `names`, for an operation on `path`.
fn dir<'a>(root: &'a Dir, names: &[&OsStr], path: &Path) -> io::Result<&'a Dir> {
    names
        .iter()
        .try_fold(root, |dir, name| match dir.get(*name) {
            Some(Node::Dir(dir)) => Ok(dir),
            Some(_) => Err(err(io::ErrorKind::NotADirectory, path, "not a directory")),
            None => Err(not_found(path)),
        })
}

/// [`dir`], to change its entries.
fn dir_mut<'a>(root: &'a mut Dir, names: &[&OsStr], path: &Path) -> io::Result<&'a mut Dir> {
    names
        .iter()
        .try_fold(root, |dir, name| match dir.get_mut(*name) {
            Some(Node::Dir(dir)) => Ok(dir),
            Some(_) => Err(err(io::ErrorKind::NotADirectory, path, "not a directory")),
            None => Err(not_found(path)),
        })
}

/// Runs `f` on the node at `path`, which isn't the root.
fn with_node<T>(path: &Path, f: impl FnOnce(&Node) -> io::Result<T>) -> io::Result<T> {
    let names = names(path);
    let (name, parent) = names.split_last().ok_or_else(|| is_a_dir(path))?;
    let tree = tree();
    f(dir(&tree, parent, path)?
        .get(*name)
        .ok_or_else(|| not_found(path))?)
}

/// Runs `f` on the directory holding `path` and `path`'s name in it.
fn with_parent<T>(path: &Path, f: impl FnOnce(&mut Dir, &OsStr) -> io::Result<T>) -> io::Result<T> {
    let names = names(path);
    let (name, parent) = names.split_last().ok_or_else(|| is_a_dir(path))?;
    f(dir_mut(&mut tree(), parent, path)?, name)
}

pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    with_parent(path, |parent, name| {
        if parent.contains_key(name) {
            return Err(exists(path));
        }
        parent.insert(name.into(), Node::Dir(Dir::new()));
        Ok(())
    })
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    let mut tree = tree();
    let mut at: &mut Dir = &mut tree;
    for name in names(path) {
        if !at.contains_key(name) {
            at.insert(name.into(), Node::Dir(Dir::new()));
        }
        at = match at.get_mut(name) {
            Some(Node::Dir(dir)) => dir,
            _ => return Err(exists(path)),
        };
    }
    Ok(())
}

pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    let removed = with_parent(path, |parent, name| match parent.get(name) {
        Some(Node::Dir(_)) => Ok(parent.remove(name)),
        Some(_) => Err(err(io::ErrorKind::NotADirectory, path, "not a directory")),
        None => Err(not_found(path)),
    })?;
    // Freed outside the lock.
    drop(removed);
    Ok(())
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    with_parent(path, |parent, name| match parent.get(name) {
        Some(Node::Dir(_)) => Err(is_a_dir(path)),
        Some(_) => {
            parent.remove(name);
            Ok(())
        }
        None => Err(not_found(path)),
    })
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    let (from_names, to_names) = (names(from), names(to));
    let (from_name, from_parent) = from_names.split_last().ok_or_else(|| is_a_dir(from))?;
    let (to_name, to_parent) = to_names.split_last().ok_or_else(|| is_a_dir(to))?;
    let mut tree = tree();
    if !dir(&tree, from_parent, from)?.contains_key(*from_name) {
        return Err(not_found(from));
    }
    if from_names == to_names {
        return Ok(());
    }
    if to_names.starts_with(&from_names) {
        return Err(err(
            io::ErrorKind::InvalidInput,
            to,
            "is inside what it would replace",
        ));
    }
    // Everything that can fail is checked before the node moves.
    if let Some(Node::Dir(target)) = dir(&tree, to_parent, to)?.get(*to_name)
        && !target.is_empty()
    {
        return Err(err(io::ErrorKind::DirectoryNotEmpty, to, "not empty"));
    }
    let node = dir_mut(&mut tree, from_parent, from)?
        .remove(*from_name)
        .ok_or_else(|| not_found(from))?;
    dir_mut(&mut tree, to_parent, to)?.insert((*to_name).into(), node);
    Ok(())
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = path.as_ref();
    with_node(path, |node| match node {
        Node::File(data) => Ok(data.lock().unwrap().clone()),
        // SAFETY: the buffer holds `len` initialized bytes.
        Node::Mapped(buf) => {
            Ok(unsafe { std::slice::from_raw_parts(buf.as_ptr(), buf.len()) }.to_vec())
        }
        Node::Dir(_) => Err(is_a_dir(path)),
    })
}

/// Puts a file of exactly `contents` at `path`, replacing any there.
fn put(path: &Path, contents: Vec<u8>) -> io::Result<Arc<Mutex<Vec<u8>>>> {
    with_parent(path, |parent, name| {
        if matches!(parent.get(name), Some(Node::Dir(_))) {
            return Err(is_a_dir(path));
        }
        let data = Arc::new(Mutex::new(contents));
        parent.insert(name.into(), Node::File(data.clone()));
        Ok(data)
    })
}

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    put(path.as_ref(), contents.as_ref().to_vec()).map(drop)
}

pub(super) fn create_mapped(path: &Path, size: u64) -> io::Result<Arc<MemBuf>> {
    let len = usize::try_from(size).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "mapping exceeds address space")
    })?;
    with_parent(path, |parent, name| {
        if parent.contains_key(name) {
            return Err(exists(path));
        }
        let buf = Arc::new(MemBuf::new_zeroed(len)?);
        parent.insert(name.into(), Node::Mapped(buf.clone()));
        Ok(buf)
    })
}

pub(super) fn open_mapped(path: &Path) -> io::Result<Arc<MemBuf>> {
    with_parent(path, |parent, name| {
        let buf = match parent.get(name) {
            Some(Node::Mapped(buf)) => return Ok(buf.clone()),
            Some(Node::File(data)) => {
                let bytes = data.lock().unwrap();
                let buf = MemBuf::new_zeroed(bytes.len())?;
                // SAFETY: a fresh buffer of `bytes.len()` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.as_ptr(), bytes.len());
                }
                Arc::new(buf)
            }
            Some(Node::Dir(_)) => return Err(is_a_dir(path)),
            None => return Err(not_found(path)),
        };
        parent.insert(name.into(), Node::Mapped(buf.clone()));
        Ok(buf)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileType {
    dir: bool,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        self.dir
    }

    pub fn is_file(&self) -> bool {
        !self.dir
    }
}

#[derive(Clone, Debug)]
pub struct Metadata {
    file_type: FileType,
    len: u64,
}

impl Metadata {
    pub fn is_dir(&self) -> bool {
        self.file_type.dir
    }

    pub fn is_file(&self) -> bool {
        !self.file_type.dir
    }

    pub fn len(&self) -> u64 {
        self.len
    }
}

fn node_metadata(node: &Node) -> Metadata {
    let (dir, len) = match node {
        Node::Dir(_) => (true, 0),
        Node::File(data) => (false, data.lock().unwrap().len() as u64),
        Node::Mapped(buf) => (false, buf.len() as u64),
    };
    Metadata {
        file_type: FileType { dir },
        len,
    }
}

pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let path = path.as_ref();
    if names(path).is_empty() {
        return Ok(Metadata {
            file_type: FileType { dir: true },
            len: 0,
        });
    }
    with_node(path, |node| Ok(node_metadata(node)))
}

#[derive(Debug)]
pub struct DirEntry {
    path: PathBuf,
    file_type: FileType,
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn file_name(&self) -> OsString {
        self.path.file_name().unwrap_or_default().to_os_string()
    }

    pub fn file_type(&self) -> io::Result<FileType> {
        Ok(self.file_type)
    }
}

pub struct ReadDir(std::vec::IntoIter<DirEntry>);

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(Ok)
    }
}

pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    let path = path.as_ref();
    let names = names(path);
    let mut at = PathBuf::from("/");
    at.extend(&names);
    let entries: Vec<_> = dir(&tree(), &names, path)?
        .iter()
        .map(|(name, node)| DirEntry {
            path: at.join(&**name),
            file_type: FileType {
                dir: matches!(node, Node::Dir(_)),
            },
        })
        .collect();
    Ok(ReadDir(entries.into_iter()))
}

pub struct File(Arc<Mutex<Vec<u8>>>);

impl File {
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        put(path.as_ref(), Vec::new()).map(Self)
    }

    pub fn sync_all(&self) -> io::Result<()> {
        Ok(())
    }
}

impl Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// In-memory `ScratchDir` for the browser (no process locks or crash sweep).
pub mod scratch {
    use crate::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    #[derive(Debug)]
    pub struct ScratchDir {
        path: PathBuf,
        active: bool,
    }

    impl ScratchDir {
        pub fn create(prefix: &str) -> io::Result<Self> {
            Self::create_in(&fs::temp_dir(), prefix)
        }

        pub fn create_in(parent: &Path, prefix: &str) -> io::Result<Self> {
            loop {
                let path = parent.join(format!("{prefix}{:08x}", fastrand::u32(..)));
                match fs::create_dir(&path) {
                    Ok(()) => return Ok(Self { path, active: true }),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn keep(mut self) -> io::Result<PathBuf> {
            self.active = false;
            Ok(std::mem::take(&mut self.path))
        }

        pub fn remove(mut self) -> io::Result<()> {
            if !std::mem::replace(&mut self.active, false) {
                return Ok(());
            }
            match fs::remove_dir_all(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            if std::mem::replace(&mut self.active, false) {
                let _ = fs::remove_dir_all(&self.path);
            }
        }
    }

    pub fn sweep(_prefix: &str) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn sweep_in(_parent: &Path, _prefix: &str) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Browser builds have no persistent disk peer cache (OPFS handles paging).
pub mod peer_cache {
    use crate::{DB, Error, fs};
    use metor_proto_wkt::InstanceId;
    use std::{
        io,
        path::{Path, PathBuf},
        time::Duration,
    };

    #[derive(Debug, Clone)]
    pub struct PeerCache(PathBuf);

    impl PeerCache {
        pub fn new(root: PathBuf) -> Self {
            Self(root)
        }

        pub fn default_root() -> Option<PathBuf> {
            None
        }

        pub fn root(&self) -> &Path {
            &self.0
        }

        pub fn open(&self, _: InstanceId) -> io::Result<Option<CachedDb>> {
            Ok(None)
        }

        pub fn prune(&self, _: u64, _: Duration, _: Option<InstanceId>) -> Vec<PathBuf> {
            Vec::new()
        }
    }

    #[derive(Debug)]
    pub struct CachedDb {
        path: PathBuf,
        pub fresh: bool,
    }

    impl CachedDb {
        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn db_path(&self) -> PathBuf {
            self.path.join("db")
        }

        pub fn open_db(&mut self) -> Result<DB, Error> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "peer cache unsupported in browser",
            )
            .into())
        }
    }

    pub fn disk_usage(path: &Path) -> u64 {
        let Ok(meta) = fs::metadata(path) else {
            return 0;
        };
        if !meta.is_dir() {
            return meta.len();
        }
        fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| disk_usage(&e.path()))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use io::ErrorKind;

    fn kind<T>(result: io::Result<T>) -> Option<ErrorKind> {
        result.err().map(|e| e.kind())
    }

    #[test]
    fn a_tree_keeps_files_and_directories_apart() {
        create_dir_all("/tree/a/b").unwrap();
        create_dir_all("/tree/a/b").unwrap();
        assert_eq!(kind(create_dir("/tree/a")), Some(ErrorKind::AlreadyExists));
        assert_eq!(kind(create_dir("/tree/x/y")), Some(ErrorKind::NotFound));
        write("/tree/a/f", b"one").unwrap();
        write("/tree/a/f", b"two").unwrap();
        assert_eq!(read("/tree/a/../a/./f").unwrap(), b"two");
        assert_eq!(kind(read("/tree/a")), Some(ErrorKind::IsADirectory));
        assert_eq!(kind(write("/tree/a", b"")), Some(ErrorKind::IsADirectory));
        assert_eq!(
            kind(create_dir_all("/tree/a/f/g")),
            Some(ErrorKind::AlreadyExists)
        );
        assert_eq!(kind(read("/tree/a/f/g")), Some(ErrorKind::NotADirectory));
        let listed: Vec<_> = read_dir("/tree/a")
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.path(), e.file_type().unwrap().is_dir()))
            .collect();
        assert_eq!(
            listed,
            [("/tree/a/b".into(), true), ("/tree/a/f".into(), false)]
        );
        assert!(metadata("/").unwrap().is_dir());
        assert_eq!(metadata("/tree/a/f").unwrap().len(), 3);
        remove_dir_all("/tree/a").unwrap();
        assert_eq!(kind(metadata("/tree/a/f")), Some(ErrorKind::NotFound));
    }

    #[test]
    fn rename_moves_a_subtree_and_keeps_open_buffers() {
        create_dir_all("/mv/from/sub").unwrap();
        create_dir_all("/mv/full/sub").unwrap();
        let buf = create_mapped(Path::new("/mv/from/sub/data"), 8).unwrap();
        // SAFETY: eight bytes long, and nothing else reads it yet.
        unsafe { buf.as_ptr().write(7) };
        assert_eq!(
            kind(rename("/mv/from", "/mv/full")),
            Some(ErrorKind::DirectoryNotEmpty)
        );
        assert_eq!(
            kind(rename("/mv/from", "/mv/from/sub/deeper")),
            Some(ErrorKind::InvalidInput)
        );
        rename("/mv/from", "/mv/to").unwrap();
        assert_eq!(kind(metadata("/mv/from")), Some(ErrorKind::NotFound));
        let moved = open_mapped(Path::new("/mv/to/sub/data")).unwrap();
        assert!(Arc::ptr_eq(&buf, &moved));
        write("/mv/new", b"new").unwrap();
        write("/mv/old", b"old").unwrap();
        rename("/mv/new", "/mv/old").unwrap();
        assert_eq!(read("/mv/old").unwrap(), b"new");
        assert_eq!(read("/mv/to/sub/data").unwrap()[0], 7);
    }
}
