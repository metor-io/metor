//! An in-memory filesystem with the slice of `std::fs`'s API the db uses.
//!
//! One process-wide tree of directories and files keyed by normalized path.
//! A file's bytes live behind an `Arc`, so an open [`File`] or a
//! [`Mapping`] keeps them alive after the file is removed or renamed over,
//! as on a real filesystem. Mapping a file pins its length: an append log's
//! readers hold raw pointers into the buffer, so it must never reallocate.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use web_time::SystemTime;

struct Data {
    bytes: Vec<u8>,
    /// Live [`Mapping`]s; while non-zero the length can't change.
    maps: usize,
    modified: SystemTime,
}

type Shared = Arc<Mutex<Data>>;

enum Node {
    Dir { modified: SystemTime },
    File(Shared),
}

static TREE: Mutex<BTreeMap<PathBuf, Node>> = Mutex::new(BTreeMap::new());

fn tree() -> MutexGuard<'static, BTreeMap<PathBuf, Node>> {
    TREE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `path` with `.` and `..` resolved and rooted at `/`, so every spelling of
/// a path finds the same node.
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

fn not_found(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: not found", path.display()),
    )
}

fn exists_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{}: already exists", path.display()),
    )
}

fn parent_is_dir(tree: &BTreeMap<PathBuf, Node>, path: &Path) -> io::Result<()> {
    match path.parent() {
        None => Ok(()),
        Some(parent) if parent == Path::new("/") => Ok(()),
        Some(parent) => match tree.get(parent) {
            Some(Node::Dir { .. }) => Ok(()),
            Some(Node::File(_)) => Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{}: not a directory", parent.display()),
            )),
            None => Err(not_found(parent)),
        },
    }
}

/// Every key at or below `path`.
fn subtree(tree: &BTreeMap<PathBuf, Node>, path: &Path) -> Vec<PathBuf> {
    tree.range(path.to_path_buf()..)
        .map(|(key, _)| key)
        .take_while(|key| key.starts_with(path))
        .cloned()
        .collect()
}

pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    if tree.contains_key(&path) {
        return Err(exists_error(&path));
    }
    parent_is_dir(&tree, &path)?;
    tree.insert(
        path,
        Node::Dir {
            modified: SystemTime::now(),
        },
    );
    Ok(())
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    let mut at = PathBuf::from("/");
    for component in path.components().skip(1) {
        at.push(component);
        match tree.get(&at) {
            Some(Node::Dir { .. }) => {}
            Some(Node::File(_)) => return Err(exists_error(&at)),
            None => {
                tree.insert(
                    at.clone(),
                    Node::Dir {
                        modified: SystemTime::now(),
                    },
                );
            }
        }
    }
    Ok(())
}

pub fn remove_dir(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    match tree.get(&path) {
        Some(Node::Dir { .. }) => {}
        Some(Node::File(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{}: not a directory", path.display()),
            ));
        }
        None => return Err(not_found(&path)),
    }
    if subtree(&tree, &path).len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::DirectoryNotEmpty,
            format!("{}: not empty", path.display()),
        ));
    }
    tree.remove(&path);
    Ok(())
}

pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = normalize(path.as_ref());
    let mut tree = tree();
    match tree.get(&path) {
        Some(Node::Dir { .. }) => {}
        Some(Node::File(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{}: not a directory", path.display()),
            ));
        }
        None => return Err(not_found(&path)),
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
        Some(Node::File(_)) => {
            tree.remove(&path);
            Ok(())
        }
        Some(Node::Dir { .. }) => Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{}: is a directory", path.display()),
        )),
        None => Err(not_found(&path)),
    }
}

/// Moves a file or a whole directory, replacing a file (or an empty
/// directory) at `to` as POSIX `rename` does.
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let from = normalize(from.as_ref());
    let to = normalize(to.as_ref());
    let mut tree = tree();
    if !tree.contains_key(&from) {
        return Err(not_found(&from));
    }
    if from == to {
        return Ok(());
    }
    parent_is_dir(&tree, &to)?;
    if tree.contains_key(&to) {
        let existing = subtree(&tree, &to);
        if existing.len() > 1 {
            return Err(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                format!("{}: not empty", to.display()),
            ));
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

fn file_data(path: &Path) -> io::Result<Shared> {
    let path = normalize(path);
    match tree().get(&path) {
        Some(Node::File(data)) => Ok(data.clone()),
        Some(Node::Dir { .. }) => Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{}: is a directory", path.display()),
        )),
        None => Err(not_found(&path)),
    }
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let data = file_data(path.as_ref())?;
    let bytes = data.lock().unwrap().bytes.clone();
    Ok(bytes)
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(contents.as_ref())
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

    pub fn is_symlink(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct Metadata {
    file_type: FileType,
    len: u64,
    modified: SystemTime,
}

impl Metadata {
    pub fn file_type(&self) -> FileType {
        self.file_type
    }

    pub fn is_dir(&self) -> bool {
        self.file_type.dir
    }

    pub fn is_file(&self) -> bool {
        !self.file_type.dir
    }

    pub fn is_symlink(&self) -> bool {
        false
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn modified(&self) -> io::Result<SystemTime> {
        Ok(self.modified)
    }

    pub fn accessed(&self) -> io::Result<SystemTime> {
        Ok(self.modified)
    }
}

fn node_metadata(node: &Node) -> Metadata {
    match node {
        Node::Dir { modified } => Metadata {
            file_type: FileType { dir: true },
            len: 0,
            modified: *modified,
        },
        Node::File(data) => {
            let data = data.lock().unwrap();
            Metadata {
                file_type: FileType { dir: false },
                len: data.bytes.len() as u64,
                modified: data.modified,
            }
        }
    }
}

pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let path = normalize(path.as_ref());
    if path == Path::new("/") {
        return Ok(Metadata {
            file_type: FileType { dir: true },
            len: 0,
            modified: SystemTime::UNIX_EPOCH,
        });
    }
    tree()
        .get(&path)
        .map(node_metadata)
        .ok_or_else(|| not_found(&path))
}

pub fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    metadata(path)
}

pub fn exists(path: impl AsRef<Path>) -> io::Result<bool> {
    Ok(metadata(path).is_ok())
}

#[derive(Debug)]
pub struct DirEntry {
    path: PathBuf,
    metadata: Metadata,
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn file_name(&self) -> OsString {
        self.path.file_name().unwrap_or_default().to_os_string()
    }

    pub fn file_type(&self) -> io::Result<FileType> {
        Ok(self.metadata.file_type)
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        Ok(self.metadata.clone())
    }
}

pub struct ReadDir(std::vec::IntoIter<DirEntry>);

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(Ok)
    }
}

/// A snapshot of `path`'s children, sorted by name.
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    let path = normalize(path.as_ref());
    let tree = tree();
    if path != Path::new("/") {
        match tree.get(&path) {
            Some(Node::Dir { .. }) => {}
            Some(Node::File(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{}: not a directory", path.display()),
                ));
            }
            None => return Err(not_found(&path)),
        }
    }
    let entries = tree
        .range(path.clone()..)
        .take_while(|(key, _)| key.starts_with(&path))
        .filter(|(key, _)| key.parent() == Some(path.as_path()))
        .map(|(key, node)| DirEntry {
            path: key.clone(),
            metadata: node_metadata(node),
        })
        .collect::<Vec<_>>();
    Ok(ReadDir(entries.into_iter()))
}

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
}

impl OpenOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&mut self, read: bool) -> &mut Self {
        self.read = read;
        self
    }

    pub fn write(&mut self, write: bool) -> &mut Self {
        self.write = write;
        self
    }

    pub fn append(&mut self, append: bool) -> &mut Self {
        self.append = append;
        self
    }

    pub fn truncate(&mut self, truncate: bool) -> &mut Self {
        self.truncate = truncate;
        self
    }

    pub fn create(&mut self, create: bool) -> &mut Self {
        self.create = create;
        self
    }

    pub fn create_new(&mut self, create_new: bool) -> &mut Self {
        self.create_new = create_new;
        self
    }

    pub fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
        let path = normalize(path.as_ref());
        let mut tree = tree();
        let data = match tree.get(&path) {
            Some(_) if self.create_new => return Err(exists_error(&path)),
            Some(Node::Dir { .. }) => {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    format!("{}: is a directory", path.display()),
                ));
            }
            Some(Node::File(data)) => {
                let data = data.clone();
                if self.truncate {
                    let mut locked = data.lock().unwrap();
                    if locked.maps > 0 {
                        return Err(mapped_error());
                    }
                    locked.bytes.clear();
                    locked.modified = SystemTime::now();
                }
                data
            }
            None if self.create || self.create_new => {
                parent_is_dir(&tree, &path)?;
                let data = Arc::new(Mutex::new(Data {
                    bytes: Vec::new(),
                    maps: 0,
                    modified: SystemTime::now(),
                }));
                tree.insert(path.clone(), Node::File(data.clone()));
                data
            }
            None => return Err(not_found(&path)),
        };
        Ok(File {
            data,
            pos: 0,
            append: self.append,
        })
    }
}

fn mapped_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        "an in-memory file can't change length while mapped",
    )
}

/// Never returned: the in-memory tree has no other process to contend with.
#[derive(Debug)]
pub enum TryLockError {
    Error(io::Error),
    WouldBlock,
}

impl std::fmt::Display for TryLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TryLockError::Error(err) => err.fmt(f),
            TryLockError::WouldBlock => f.write_str("lock would block"),
        }
    }
}

impl std::error::Error for TryLockError {}

pub struct File {
    data: Shared,
    pos: u64,
    append: bool,
}

impl File {
    pub fn open(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new().read(true).open(path)
    }

    pub fn create(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
    }

    pub fn create_new(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
    }

    pub fn options() -> OpenOptions {
        OpenOptions::new()
    }

    pub fn sync_all(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn set_len(&self, len: u64) -> io::Result<()> {
        let mut data = self.data.lock().unwrap();
        if data.maps > 0 && len as usize != data.bytes.len() {
            return Err(mapped_error());
        }
        data.bytes.resize(len as usize, 0);
        data.modified = SystemTime::now();
        Ok(())
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        Ok(node_metadata(&Node::File(self.data.clone())))
    }

    pub fn set_modified(&self, time: SystemTime) -> io::Result<()> {
        self.data.lock().unwrap().modified = time;
        Ok(())
    }

    pub fn try_lock(&self) -> Result<(), TryLockError> {
        Ok(())
    }

    pub fn lock(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn unlock(&self) -> io::Result<()> {
        Ok(())
    }

    /// Pins the file's buffer for an append log; see [`super::Storage`].
    pub(super) fn map(&self) -> io::Result<Mapping> {
        let mut data = self.data.lock().unwrap();
        data.maps += 1;
        let ptr = data.bytes.as_mut_ptr();
        let len = data.bytes.len();
        Ok(Mapping {
            data: self.data.clone(),
            ptr,
            len,
        })
    }
}

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("File")
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let data = self.data.lock().unwrap();
        let start = (self.pos as usize).min(data.bytes.len());
        let n = buf.len().min(data.bytes.len() - start);
        buf[..n].copy_from_slice(&data.bytes[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut data = self.data.lock().unwrap();
        if self.append {
            self.pos = data.bytes.len() as u64;
        }
        let start = self.pos as usize;
        let end = start + buf.len();
        if end > data.bytes.len() {
            if data.maps > 0 {
                return Err(mapped_error());
            }
            data.bytes.resize(end, 0);
        }
        data.bytes[start..end].copy_from_slice(buf);
        data.modified = SystemTime::now();
        self.pos = end as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for File {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let len = self.data.lock().unwrap().bytes.len() as i64;
        let next = match pos {
            SeekFrom::Start(at) => at as i64,
            SeekFrom::End(delta) => len + delta,
            SeekFrom::Current(delta) => self.pos as i64 + delta,
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start of the file",
            ));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

/// A file's buffer pinned at a fixed address and length.
pub struct Mapping {
    data: Shared,
    ptr: *mut u8,
    len: usize,
}

impl Mapping {
    pub(super) fn ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        if let Ok(mut data) = self.data.lock() {
            data.maps -= 1;
        }
    }
}
