//! Minimal in-memory filesystem for the browser build of `metor-db`.
//!
//! One process-wide tree of directories, small files, and fixed-size mapped
//! regions (`MemBuf`). Removing or renaming over a path leaves any already
//! opened `Arc<MemBuf>` alive, matching POSIX unlinked-mmap semantics.

use std::{
    alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error},
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    ptr::NonNull,
    sync::{Arc, Mutex, MutexGuard},
};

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

enum Node {
    Dir,
    File(Arc<Mutex<Vec<u8>>>),
    Mapped(Arc<MemBuf>),
}

static TREE: Mutex<BTreeMap<PathBuf, Node>> = Mutex::new(BTreeMap::new());

fn tree() -> MutexGuard<'static, BTreeMap<PathBuf, Node>> {
    TREE.lock().unwrap_or_else(|e| e.into_inner())
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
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

fn parent_is_dir(tree: &BTreeMap<PathBuf, Node>, path: &Path) -> io::Result<()> {
    match path.parent() {
        None => Ok(()),
        Some(p) if p == Path::new("/") => Ok(()),
        Some(p) => match tree.get(p) {
            Some(Node::Dir) => Ok(()),
            Some(_) => Err(err(io::ErrorKind::NotADirectory, p, "not a directory")),
            None => Err(err(io::ErrorKind::NotFound, p, "not found")),
        },
    }
}

/// Every key at or below `path`. `PathBuf`'s `Ord` compares component-by-component,
/// so descendants of `path` form a contiguous range in `BTreeMap`.
fn subtree(tree: &BTreeMap<PathBuf, Node>, path: &Path) -> Vec<PathBuf> {
    tree.range(path.to_path_buf()..)
        .map(|(k, _)| k)
        .take_while(|k| k.starts_with(path))
        .cloned()
        .collect()
}

pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    if tree.contains_key(&path) {
        return Err(err(io::ErrorKind::AlreadyExists, &path, "already exists"));
    }
    parent_is_dir(&tree, &path)?;
    tree.insert(path, Node::Dir);
    Ok(())
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    let mut at = PathBuf::from("/");
    for component in path.components().skip(1) {
        at.push(component);
        match tree.get(&at) {
            Some(Node::Dir) => {}
            Some(_) => return Err(err(io::ErrorKind::AlreadyExists, &at, "already exists")),
            None => {
                tree.insert(at.clone(), Node::Dir);
            }
        }
    }
    Ok(())
}

pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    match tree.get(&path) {
        Some(Node::Dir) => {}
        Some(_) => return Err(err(io::ErrorKind::NotADirectory, &path, "not a directory")),
        None => return Err(err(io::ErrorKind::NotFound, &path, "not found")),
    }
    for key in subtree(&tree, &path) {
        tree.remove(&key);
    }
    Ok(())
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    match tree.get(&path) {
        Some(Node::Dir) => Err(err(io::ErrorKind::IsADirectory, &path, "is a directory")),
        Some(_) => {
            tree.remove(&path);
            Ok(())
        }
        None => Err(err(io::ErrorKind::NotFound, &path, "not found")),
    }
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let from = normalize(from.as_ref());
    let to = normalize(to.as_ref());
    let mut tree = tree();
    if !tree.contains_key(&from) {
        return Err(err(io::ErrorKind::NotFound, &from, "not found"));
    }
    if from == to {
        return Ok(());
    }
    parent_is_dir(&tree, &to)?;
    if tree.contains_key(&to) {
        if subtree(&tree, &to).len() > 1 {
            return Err(err(io::ErrorKind::DirectoryNotEmpty, &to, "not empty"));
        }
        tree.remove(&to);
    }
    for key in subtree(&tree, &from) {
        let node = tree.remove(&key).expect("listed");
        let moved = to.join(key.strip_prefix(&from).expect("under from"));
        tree.insert(moved, node);
    }
    Ok(())
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = normalize(path.as_ref());
    match tree().get(&path) {
        Some(Node::File(data)) => Ok(data.lock().unwrap().clone()),
        Some(Node::Mapped(buf)) => {
            let buf = buf.clone();
            Ok(unsafe { std::slice::from_raw_parts(buf.as_ptr(), buf.len()) }.to_vec())
        }
        Some(Node::Dir) => Err(err(io::ErrorKind::IsADirectory, &path, "is a directory")),
        None => Err(err(io::ErrorKind::NotFound, &path, "not found")),
    }
}

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(contents.as_ref())
}

pub(super) fn create_mapped(path: &Path, size: u64) -> io::Result<Arc<MemBuf>> {
    let len = usize::try_from(size).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "mapping exceeds address space")
    })?;
    let path = normalize(path);
    let mut tree = tree();
    if tree.contains_key(&path) {
        return Err(err(io::ErrorKind::AlreadyExists, &path, "already exists"));
    }
    parent_is_dir(&tree, &path)?;
    let buf = Arc::new(MemBuf::new_zeroed(len)?);
    tree.insert(path, Node::Mapped(buf.clone()));
    Ok(buf)
}

pub(super) fn open_mapped(path: &Path) -> io::Result<Arc<MemBuf>> {
    let path = normalize(path);
    let mut tree = tree();
    match tree.get(&path) {
        Some(Node::Mapped(buf)) => Ok(buf.clone()),
        Some(Node::File(data)) => {
            let bytes = data.lock().unwrap().clone();
            let buf = Arc::new(MemBuf::new_zeroed(bytes.len())?);
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.as_ptr(), bytes.len());
            }
            tree.insert(path, Node::Mapped(buf.clone()));
            Ok(buf)
        }
        Some(Node::Dir) => Err(err(io::ErrorKind::IsADirectory, &path, "is a directory")),
        None => Err(err(io::ErrorKind::NotFound, &path, "not found")),
    }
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
    match node {
        Node::Dir => Metadata {
            file_type: FileType { dir: true },
            len: 0,
        },
        Node::File(data) => Metadata {
            file_type: FileType { dir: false },
            len: data.lock().unwrap().len() as u64,
        },
        Node::Mapped(buf) => Metadata {
            file_type: FileType { dir: false },
            len: buf.len() as u64,
        },
    }
}

pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let path = normalize(path.as_ref());
    if path == Path::new("/") {
        return Ok(Metadata {
            file_type: FileType { dir: true },
            len: 0,
        });
    }
    tree()
        .get(&path)
        .map(node_metadata)
        .ok_or_else(|| err(io::ErrorKind::NotFound, &path, "not found"))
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
    let path = normalize(path.as_ref());
    let tree = tree();
    if path != Path::new("/") {
        match tree.get(&path) {
            Some(Node::Dir) => {}
            Some(_) => return Err(err(io::ErrorKind::NotADirectory, &path, "not a directory")),
            None => return Err(err(io::ErrorKind::NotFound, &path, "not found")),
        }
    }
    let entries = tree
        .range(path.clone()..)
        .take_while(|(k, _)| k.starts_with(&path))
        .filter(|(k, _)| k.parent() == Some(path.as_path()))
        .map(|(k, node)| DirEntry {
            path: k.clone(),
            file_type: FileType {
                dir: matches!(node, Node::Dir),
            },
        })
        .collect::<Vec<_>>();
    Ok(ReadDir(entries.into_iter()))
}

pub struct File(Arc<Mutex<Vec<u8>>>);

impl File {
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = normalize(path.as_ref());
        let mut tree = tree();
        if matches!(tree.get(&path), Some(Node::Dir)) {
            return Err(err(io::ErrorKind::IsADirectory, &path, "is a directory"));
        }
        parent_is_dir(&tree, &path)?;
        let data = Arc::new(Mutex::new(Vec::new()));
        tree.insert(path, Node::File(data.clone()));
        Ok(Self(data))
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
