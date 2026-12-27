//! Where notebooks are kept: in the message log of the metor-db they query, or in files.

#[cfg(not(target_family = "wasm"))]
use std::net::SocketAddr;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};

use crate::log::LogId;
#[cfg(not(target_family = "wasm"))]
use crate::{
    document::Document,
    feed::{Feed, Heard},
    log::{self, Catalog, Entry, Listing},
};

/// The log that lists a server's notebooks.
pub const CATALOG: LogId = metor_proto::types::msg_id("metor-notebook.catalog");

/// Puts a new notebook on the server at `addr`, with nobody in it.
#[cfg(not(target_family = "wasm"))]
pub async fn publish(addr: SocketAddr, name: &str, document: Document) -> Result<(), String> {
    let (feed, heard) = Feed::new(addr);
    feed.follow(CATALOG, vec![Vec::new()]);
    let id = log::new_log();
    let mut catalog = Catalog::default();
    while let Ok(heard) = heard.recv().await {
        let (records, all) = match heard {
            Heard::Lost(err) => return Err(err),
            Heard::Caught(CATALOG, records) => (records, true),
            Heard::New(CATALOG, record) => (vec![record], false),
            // It is stored, so it can be listed.
            Heard::Caught(..) => {
                let name = name.to_string();
                feed.push(CATALOG, log::write(&Listing::Made { id, name }));
                continue;
            }
            _ => continue,
        };
        let listings = records.iter().filter_map(|record| log::parse(&record.body));
        listings.for_each(|listing| catalog.read(listing));
        if catalog.get(id).is_some() {
            return Ok(());
        }
        if all {
            if catalog.named(name).is_some() {
                return Err(format!("there is already a notebook called {name}"));
            }
            feed.follow(id, vec![log::write(&Entry::Start(document.clone()))]);
        }
    }
    Err("the connection ended".into())
}

/// The place of one notebook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// On the server, under a name.
    Server(String),
    #[cfg(not(target_family = "wasm"))]
    File(PathBuf),
}

impl Place {
    /// What to call the notebook.
    pub fn label(&self) -> String {
        match self {
            Self::Server(name) => name.clone(),
            #[cfg(not(target_family = "wasm"))]
            Self::File(path) => path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        }
    }
}

/// What became of renaming or deleting a file.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Done,
    /// The new name is another file's.
    Taken,
    /// It was changed by someone else.
    Changed,
}

/// Calls the file `to`, or deletes it when that is `None`, if its text is `text`.
#[cfg(not(target_family = "wasm"))]
pub fn move_file(path: &Path, to: Option<&str>, text: &str) -> Result<Moved, String> {
    if read_file(path)?.as_deref() != Some(text) {
        return Ok(Moved::Changed);
    }
    let done = match to {
        None => std::fs::remove_file(path),
        Some(to) => {
            let to = path.with_file_name(to);
            // Unlike a rename, this fails if the new name is taken.
            match std::fs::hard_link(path, &to) {
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Ok(Moved::Taken);
                }
                linked => linked.and_then(|()| std::fs::remove_file(path)),
            }
        }
    };
    done.map_err(|err| err.to_string())?;
    Ok(Moved::Done)
}

/// The text of a file, or `None` if there is none.
#[cfg(not(target_family = "wasm"))]
pub fn read_file(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Stores `text` if what is there is `replaces`. Returns whether it was.
#[cfg(not(target_family = "wasm"))]
pub fn write_file(path: &Path, text: &str, replaces: Option<&str>) -> Result<bool, String> {
    let there = read_file(path)?;
    if there.as_deref() == Some(text) {
        return Ok(true);
    }
    if there.as_deref() != replaces {
        return Ok(false);
    }
    // Renamed into place, so that a crash leaves one whole file or the other.
    let mut partial = path.to_path_buf().into_os_string();
    partial.push(".partial");
    std::fs::write(&partial, text)
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|err| err.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Cell, Content, Edit};
    use crate::sql::tests::{database, serve};
    use futures_lite::future::block_on;
    use stellarator::struc_con::Joinable;

    #[test]
    fn a_notebook_is_published_once() {
        let (_dir, db) = database(1);
        let (addr, server) = serve(db);
        let mut document = Document::default();
        let text = "hello".into();
        let cell = Cell::new(Content::Markdown { text });
        document.apply(Edit::Insert { after: None, cell });
        block_on(publish(addr, "a", document.clone())).unwrap();
        block_on(publish(addr, "b", document.clone())).unwrap();
        let again = block_on(publish(addr, "a", document)).unwrap_err();
        assert!(again.contains("already"), "{again}");
        block_on(server.cancel()).unwrap();
    }

    #[test]
    fn a_file_is_replaced_by_who_saw_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.py");
        assert_eq!(read_file(&path).unwrap(), None);
        assert!(write_file(&path, "one", None).unwrap());
        assert!(write_file(&path, "two", Some("one")).unwrap());
        assert!(!write_file(&path, "three", Some("one")).unwrap());
        assert_eq!(read_file(&path).unwrap().as_deref(), Some("two"));
        let other = dir.path().join("other.py");
        assert!(write_file(&other, "two", None).unwrap());
        let to = Some("other.py");
        assert_eq!(move_file(&path, to, "two").unwrap(), Moved::Taken);
        assert_eq!(move_file(&other, None, "one").unwrap(), Moved::Changed);
        assert_eq!(move_file(&other, None, "two").unwrap(), Moved::Done);
        assert_eq!(move_file(&path, to, "two").unwrap(), Moved::Done);
        assert_eq!(read_file(&path).unwrap(), None);
        assert_eq!(read_file(&other).unwrap().as_deref(), Some("two"));
    }
}
