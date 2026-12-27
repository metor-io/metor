//! The notebooks a database keeps for the people looking at it.
//!
//! Each is a file in the database's directory, `<name>.notebook.py`. They are not in a folder of
//! their own because versions from before notebooks take every folder there for a component and
//! refuse to open the database.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use metor_proto_wkt::NotebookMoved;

use crate::{DB, Error, fs, seal};

const SUFFIX: &str = ".notebook.py";
const MAX_NAME_LEN: usize = 100;

/// Held while comparing a notebook with what it should be and writing it.
static WRITING: Mutex<()> = Mutex::new(());

/// A database's notebooks (see [`DB::notebooks`]).
pub struct Notebooks<'a> {
    dir: &'a Path,
}

impl DB {
    pub fn notebooks(&self) -> Notebooks<'_> {
        Notebooks { dir: &self.path }
    }
}

impl Notebooks<'_> {
    /// The names, in alphabetical order.
    pub fn list(&self) -> Result<Vec<String>, Error> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.dir)? {
            let file = entry?.file_name();
            let name = file.to_str().and_then(|file| file.strip_suffix(SUFFIX));
            names.extend(name.filter(|name| is_name(name)).map(str::to_string));
        }
        names.sort();
        Ok(names)
    }

    /// Every notebook's file name and contents, for a snapshot.
    pub(crate) fn files(&self) -> Result<Vec<(String, Vec<u8>)>, Error> {
        let mut files = Vec::new();
        for name in self.list()? {
            let file = file_name(&name)?;
            let bytes = fs::read(self.dir.join(&file))?;
            files.push((file, bytes));
        }
        Ok(files)
    }

    /// The text of `name`, or `None` if there is no such notebook.
    pub fn get(&self, name: &str) -> Result<Option<String>, Error> {
        let bytes = match fs::read(self.dir.join(file_name(name)?)) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let text = String::from_utf8(bytes)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        Ok(Some(text))
    }

    /// Stores `text` as `name` if what is there is `replaces`. Returns whether it was.
    pub fn put(&self, name: &str, text: &str, replaces: Option<&str>) -> Result<bool, Error> {
        let file = file_name(name)?;
        let _writing: MutexGuard<()> = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let there = self.get(name)?;
        // Already there when the answer to an earlier try was lost.
        if there.as_deref() == Some(text) {
            return Ok(true);
        }
        if there.as_deref() != replaces {
            return Ok(false);
        }
        seal::atomic_write(self.dir, &file, text.as_bytes())?;
        Ok(true)
    }

    /// Calls `name` `to`, or deletes it when that is `None`, if its text is `text`.
    pub fn rename(&self, name: &str, to: Option<&str>, text: &str) -> Result<NotebookMoved, Error> {
        let from = self.dir.join(file_name(name)?);
        let to = to
            .map(|to| Ok::<_, Error>((to, file_name(to)?)))
            .transpose()?;
        let _writing: MutexGuard<()> = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let target = match &to {
            Some((to, _)) => self.get(to)?,
            None => None,
        };
        match self.get(name)? {
            // Already moved when the answer to an earlier try was lost.
            None if target.as_deref() == to.as_ref().map(|_| text) => {
                return Ok(NotebookMoved::Done);
            }
            Some(there) if there == text => {}
            _ => return Ok(NotebookMoved::Changed),
        }
        match to {
            _ if target.is_some() => return Ok(NotebookMoved::Taken),
            Some((_, file)) => fs::rename(from, self.dir.join(file))?,
            None => fs::remove_file(from)?,
        }
        seal::sync_dir(self.dir)?;
        Ok(NotebookMoved::Done)
    }
}

/// Whether `name` can name a notebook. It becomes part of a file's name, on any system.
pub fn is_name(name: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_');
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name.trim() == name
        && name.chars().all(allowed)
}

fn file_name(name: &str) -> Result<String, Error> {
    match is_name(name) {
        true => Ok(format!("{name}{SUFFIX}")),
        false => Err(Error::InvalidNotebookName(name.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notebook_is_only_replaced_by_someone_who_saw_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = DB::create(path.clone()).unwrap();
        let notebooks = db.notebooks();
        assert_eq!(notebooks.get("detumble").unwrap(), None);
        assert!(notebooks.put("detumble", "one", None).unwrap());
        assert!(!notebooks.put("detumble", "other", None).unwrap());
        assert!(notebooks.put("detumble", "two", Some("one")).unwrap());
        assert!(notebooks.put("detumble", "two", Some("one")).unwrap());
        assert!(!notebooks.put("detumble", "three", Some("one")).unwrap());
        assert!(!notebooks.put("gone", "three", Some("one")).unwrap());
        assert!(notebooks.put("a pass", "", None).unwrap());
        drop(db);

        let db = DB::open(path).unwrap();
        assert_eq!(db.notebooks().list().unwrap(), ["a pass", "detumble"]);
        let text = db.notebooks().get("detumble").unwrap();
        assert_eq!(text.as_deref(), Some("two"));
    }

    #[test]
    fn a_notebook_is_only_moved_by_someone_who_saw_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = DB::create(dir.path().join("db")).unwrap();
        let notebooks = db.notebooks();
        notebooks.put("a", "one", None).unwrap();
        notebooks.put("b", "two", None).unwrap();
        let rename = |name, to, text| notebooks.rename(name, to, text).unwrap();
        assert_eq!(rename("a", Some("c"), "old"), NotebookMoved::Changed);
        assert_eq!(rename("a", Some("b"), "one"), NotebookMoved::Taken);
        assert_eq!(rename("a", Some("c"), "one"), NotebookMoved::Done);
        assert_eq!(rename("a", Some("c"), "one"), NotebookMoved::Done);
        assert_eq!(notebooks.list().unwrap(), ["b", "c"]);
        assert_eq!(rename("c", None, "old"), NotebookMoved::Changed);
        assert_eq!(rename("c", None, "one"), NotebookMoved::Done);
        assert_eq!(rename("c", None, "one"), NotebookMoved::Done);
        assert_eq!(rename("c", Some("d"), "one"), NotebookMoved::Changed);
        assert_eq!(notebooks.list().unwrap(), ["b"]);
        assert!(notebooks.rename("b", Some("../b"), "two").is_err());
    }

    #[test]
    fn a_name_stays_inside_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let db = DB::create(dir.path().join("db")).unwrap();
        for name in ["", "../up", "a/b", "a\\b", ".hidden", " a", "a\n", "c:x"] {
            assert!(db.notebooks().put(name, "", None).is_err(), "{name:?}");
            assert!(db.notebooks().get(name).is_err(), "{name:?}");
        }
    }
}
