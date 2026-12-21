//! [`NodeStore`] on the browser's origin-private file system (OPFS).
//!
//! In the browser a DB lives in the wasm heap: there is no page cache to
//! keep cold history on disk the way an mmap does natively. Tiering offloads
//! sealed spans here and purges them from memory; a hydrator reads them back
//! when a view asks. Together they stand in for the kernel's paging.
//!
//! Layout: `root/<component_id>/<start_ts>`, one file per sealed node in
//! the [`node_file`](super::node_file) format.
//!
//! One file per node keeps the file count (and the async calls per node)
//! down, and a node is written in one `createWritable` … `close`, which the
//! browser commits atomically: a reader sees the old node or the new one.
//!
//! This uses OPFS's async API, which works on the main thread; its
//! synchronous access handles are only for workers. The store holds no JS
//! handles, only the root's name, so it is `Send` and `Sync` as the trait
//! requires; every call resolves its directory afresh.

use js_sys::{Promise, Reflect, Uint8Array};
use metor_proto::types::ComponentId;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, DomException, FileSystemDirectoryHandle, FileSystemFileHandle,
    FileSystemGetDirectoryOptions, FileSystemGetFileOptions, FileSystemRemoveOptions,
    FileSystemWritableFileStream, StorageManager,
};

use crate::seal::SealRecord;

use super::node_file::{decode, encode};

use super::{BoxFuture, NodeFile, NodeKey, NodeStaging, NodeStore, SealedNode, StoreError};

/// A [`NodeStore`] in a directory of the origin-private file system.
#[derive(Clone, Debug)]
pub struct OpfsStore {
    root: Vec<String>,
}

impl OpfsStore {
    /// A store rooted at `root`, a `/`-separated path under the origin's
    /// OPFS root. Directories are created as nodes are put.
    pub fn new(root: &str) -> Self {
        Self {
            root: root
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Remove everything under `path` (a `/`-separated path under the
    /// origin's OPFS root), such as stores a closed page left behind.
    /// Missing is fine.
    pub async fn remove(path: &str) -> Result<(), StoreError> {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some(last) = parts.pop() else {
            return Ok(());
        };
        let Some(parent) = walk(&parts, false).await? else {
            return Ok(());
        };
        let options = FileSystemRemoveOptions::new();
        options.set_recursive(true);
        match wait(parent.remove_entry_with_options(last, &options)).await {
            Ok(_) => Ok(()),
            Err(err) if is_not_found(&err) => Ok(()),
            Err(err) => Err(js_error(err)),
        }
    }

    async fn component_dir(
        &self,
        component_id: ComponentId,
        create: bool,
    ) -> Result<Option<FileSystemDirectoryHandle>, StoreError> {
        let id = component_id.0.to_string();
        let mut path: Vec<&str> = self.root.iter().map(String::as_str).collect();
        path.push(&id);
        walk(&path, create).await
    }

    /// The node file's bytes, or `None` if the store doesn't hold it.
    async fn read_node(
        &self,
        component_id: ComponentId,
        start_ts: i64,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(dir) = self.component_dir(component_id, false).await? else {
            return Ok(None);
        };
        read_file(&dir, &start_ts.to_string()).await
    }
}

impl NodeStore for OpfsStore {
    fn put<'a>(
        &'a self,
        key: NodeKey<'a>,
        node: SealedNode<'a>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            // Writing replaces the file atomically, so a re-put of the same
            // node is idempotent without reading what's there first.
            let file = encode(&node)?;
            let dir = self
                .component_dir(key.component_id, true)
                .await?
                .expect("created");
            write_file(&dir, &key.start_ts.0.to_string(), &file).await
        })
    }

    fn get<'a>(
        &'a self,
        key: NodeKey<'a>,
        dst: &'a mut NodeStaging,
    ) -> BoxFuture<'a, Result<SealRecord, StoreError>> {
        Box::pin(async move {
            let bytes = self
                .read_node(key.component_id, key.start_ts.0)
                .await?
                .ok_or(StoreError::NotFound)?;
            let (seal, index, data) = decode(&bytes)?;
            dst.append_file(NodeFile::Index, index)?;
            dst.append_file(NodeFile::Data, data)?;
            Ok(seal)
        })
    }

    fn list<'a>(
        &'a self,
        component_id: ComponentId,
        _component_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<SealRecord>, StoreError>> {
        Box::pin(async move {
            let mut seals = Vec::new();
            let Some(dir) = self.component_dir(component_id, false).await? else {
                return Ok(seals);
            };
            for name in names(&dir).await? {
                if name.parse::<i64>().is_err() {
                    continue;
                }
                if let Some(bytes) = read_file(&dir, &name).await? {
                    seals.push(decode(&bytes)?.0);
                }
            }
            seals.sort_unstable_by_key(|s| s.start_ts.0);
            Ok(seals)
        })
    }

    fn contains<'a>(&'a self, key: NodeKey<'a>) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            match self.read_node(key.component_id, key.start_ts.0).await? {
                Some(bytes) => Ok(decode(&bytes)?.0.checksum == key.checksum),
                None => Ok(false),
            }
        })
    }
}

fn storage() -> Result<StorageManager, StoreError> {
    if let Some(window) = web_sys::window() {
        return Ok(window.navigator().storage());
    }
    js_sys::global()
        .dyn_into::<web_sys::WorkerGlobalScope>()
        .map(|scope| scope.navigator().storage())
        .map_err(|_| StoreError::Unavailable("no window or worker to reach OPFS from".into()))
}

/// The directory at `path` under the OPFS root; `None` when it's missing
/// and `create` is off.
async fn walk(
    path: &[&str],
    create: bool,
) -> Result<Option<FileSystemDirectoryHandle>, StoreError> {
    let mut dir: FileSystemDirectoryHandle = wait(storage()?.get_directory())
        .await
        .map_err(|err| StoreError::Unavailable(format!("OPFS: {}", describe(&err))))?
        .unchecked_into();
    let options = FileSystemGetDirectoryOptions::new();
    options.set_create(create);
    for part in path {
        dir = match wait(dir.get_directory_handle_with_options(part, &options)).await {
            Ok(handle) => handle.unchecked_into(),
            Err(err) if is_not_found(&err) => return Ok(None),
            Err(err) => return Err(js_error(err)),
        };
    }
    Ok(Some(dir))
}

async fn read_file(
    dir: &FileSystemDirectoryHandle,
    name: &str,
) -> Result<Option<Vec<u8>>, StoreError> {
    let handle: FileSystemFileHandle = match wait(dir.get_file_handle(name)).await {
        Ok(handle) => handle.unchecked_into(),
        Err(err) if is_not_found(&err) => return Ok(None),
        Err(err) => return Err(js_error(err)),
    };
    let file: Blob = wait(handle.get_file())
        .await
        .map_err(js_error)?
        .unchecked_into();
    let buffer = wait(file.array_buffer()).await.map_err(js_error)?;
    Ok(Some(Uint8Array::new(&buffer).to_vec()))
}

async fn write_file(
    dir: &FileSystemDirectoryHandle,
    name: &str,
    bytes: &[u8],
) -> Result<(), StoreError> {
    let options = FileSystemGetFileOptions::new();
    options.set_create(true);
    let handle: FileSystemFileHandle = wait(dir.get_file_handle_with_options(name, &options))
        .await
        .map_err(js_error)?
        .unchecked_into();
    let stream: FileSystemWritableFileStream = wait(handle.create_writable())
        .await
        .map_err(js_error)?
        .unchecked_into();
    let written = match stream.write_with_u8_array(bytes) {
        Ok(promise) => wait(promise).await.map(drop),
        Err(err) => Err(err),
    };
    if let Err(err) = written {
        // Abandon the swap file so the old node (if any) stays.
        let _ = wait(stream.abort()).await;
        return Err(js_error(err));
    }
    wait(stream.close()).await.map_err(js_error)?;
    Ok(())
}

/// The names in `dir`.
async fn names(dir: &FileSystemDirectoryHandle) -> Result<Vec<String>, StoreError> {
    let iter = dir.keys();
    let mut names = Vec::new();
    loop {
        let next = wait(iter.next().map_err(js_error)?)
            .await
            .map_err(js_error)?;
        let done = Reflect::get(&next, &"done".into()).map_err(js_error)?;
        if done.is_truthy() {
            return Ok(names);
        }
        let value = Reflect::get(&next, &"value".into()).map_err(js_error)?;
        if let Some(name) = value.as_string() {
            names.push(name);
        }
    }
}

async fn wait(promise: Promise) -> Result<JsValue, JsValue> {
    JsFuture::from(promise).await
}

fn is_not_found(err: &JsValue) -> bool {
    err.dyn_ref::<DomException>()
        .is_some_and(|e| e.name() == "NotFoundError")
}

fn describe(err: &JsValue) -> String {
    match err.dyn_ref::<DomException>() {
        Some(e) => format!("{}: {}", e.name(), e.message()),
        None => format!("{err:?}"),
    }
}

fn js_error(err: JsValue) -> StoreError {
    if is_not_found(&err) {
        StoreError::NotFound
    } else {
        StoreError::Other(format!("OPFS: {}", describe(&err)))
    }
}
