//! Where notebooks are kept: on the metor-db server they query, or in files.

use std::net::SocketAddr;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
use std::time::Duration;

use metor_proto_stellar::Client;
use metor_proto_wkt::{
    FEATURE_NOTEBOOKS, GetDbInfo, GetNotebook, ListNotebooks, MoveNotebook, NotebookMoved,
    PutNotebook,
};
use stellarator::struc_con::{self, Joinable};

const TIMEOUT: Duration = Duration::from_secs(5);

/// The place of one notebook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Kept by a metor-db server under a name.
    Server { addr: SocketAddr, name: String },
    #[cfg(not(target_family = "wasm"))]
    File(PathBuf),
}

impl Place {
    /// What to call the notebook.
    pub fn label(&self) -> String {
        match self {
            Self::Server { name, .. } => name.clone(),
            #[cfg(not(target_family = "wasm"))]
            Self::File(path) => path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        }
    }

    /// The text there, or `None` if there is no notebook yet.
    pub async fn read(self) -> Result<Option<String>, String> {
        match self {
            Self::Server { addr, name } => {
                on_server(addr, async move |client| {
                    Ok(client.request(&GetNotebook { name }).await?.text)
                })
                .await
            }
            #[cfg(not(target_family = "wasm"))]
            Self::File(path) => read_file(&path),
        }
    }

    /// Stores `text` if what is there is `replaces`. Returns whether it was.
    pub async fn write(self, text: String, replaces: Option<String>) -> Result<bool, String> {
        match self {
            Self::Server { addr, name } => {
                on_server(addr, async move |client| {
                    let put = PutNotebook {
                        name,
                        text,
                        replaces,
                    };
                    Ok(client.request(&put).await?.stored)
                })
                .await
            }
            #[cfg(not(target_family = "wasm"))]
            Self::File(path) => write_file(&path, &text, replaces.as_deref()),
        }
    }

    /// The place beside this one that is called `name`.
    pub fn renamed(&self, name: &str) -> Self {
        match self {
            Self::Server { addr, .. } => Self::Server {
                addr: *addr,
                name: name.into(),
            },
            #[cfg(not(target_family = "wasm"))]
            Self::File(path) => Self::File(path.with_file_name(name)),
        }
    }

    /// Calls the notebook `to`, or deletes it when that is `None`, if its text is `text`.
    pub async fn rename(self, to: Option<String>, text: String) -> Result<NotebookMoved, String> {
        match self {
            Self::Server { addr, name } => {
                on_server(addr, async move |client| {
                    client.request(&MoveNotebook { name, to, text }).await
                })
                .await
            }
            #[cfg(not(target_family = "wasm"))]
            Self::File(path) => move_file(&path, to.as_deref(), &text),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn move_file(path: &Path, to: Option<&str>, text: &str) -> Result<NotebookMoved, String> {
    if read_file(path)?.as_deref() != Some(text) {
        return Ok(NotebookMoved::Changed);
    }
    let done = match to {
        None => std::fs::remove_file(path),
        Some(to) => {
            let to = path.with_file_name(to);
            // Unlike a rename, this fails if the new name is taken.
            match std::fs::hard_link(path, &to) {
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Ok(NotebookMoved::Taken);
                }
                linked => linked.and_then(|()| std::fs::remove_file(path)),
            }
        }
    };
    done.map_err(|err| err.to_string())?;
    Ok(NotebookMoved::Done)
}

/// The names of the notebooks that `addr` keeps.
pub async fn list(addr: SocketAddr) -> Result<Vec<String>, String> {
    on_server(addr, async |client| {
        Ok(client.request(&ListNotebooks).await?.names)
    })
    .await
}

/// Runs `ask` on a connection of its own, once the server is known to keep notebooks.
async fn on_server<T: Send + Sync + 'static>(
    addr: SocketAddr,
    ask: impl AsyncFnOnce(&mut Client) -> Result<T, metor_proto_stellar::Error> + Send + 'static,
) -> Result<T, String> {
    let work = move || async move {
        let work = async {
            let mut client = Client::connect(addr).await.map_err(said)?;
            let info = client.request(&GetDbInfo).await.map_err(said)?;
            if info.features & FEATURE_NOTEBOOKS == 0 {
                return Err("its metor-db is too old to keep notebooks".to_string());
            }
            ask(&mut client).await.map_err(said)
        };
        let timeout = async {
            stellarator::sleep(TIMEOUT).await;
            Err("no answer".to_string())
        };
        futures_lite::future::or(work, timeout)
            .await
            .map_err(|err| format!("{addr}: {err}"))
    };
    struc_con::stellar(work)
        .join()
        .await
        .map_err(|err| err.to_string())?
        .unwrap_or_else(|| Err("cancelled".into()))
}

fn said(err: metor_proto_stellar::Error) -> String {
    err.to_string()
}

#[cfg(not(target_family = "wasm"))]
fn read_file(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(not(target_family = "wasm"))]
fn write_file(path: &Path, text: &str, replaces: Option<&str>) -> Result<bool, String> {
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
    use crate::sql::tests::{database, serve};
    use futures_lite::future::block_on;

    fn replaced_by_who_saw_it(place: Place) {
        let write = |text: &str, replaces: Option<&str>| {
            let write = place
                .clone()
                .write(text.into(), replaces.map(str::to_string));
            block_on(write).unwrap()
        };
        assert_eq!(block_on(place.clone().read()).unwrap(), None);
        assert!(write("one", None));
        assert!(write("two", Some("one")));
        assert!(!write("three", Some("one")));
        assert_eq!(
            block_on(place.clone().read()).unwrap().as_deref(),
            Some("two")
        );
        let other = place.renamed("other");
        let rename = |place: &Place, to: Option<&str>, text: &str| {
            let to = to.map(str::to_string);
            block_on(place.clone().rename(to, text.into())).unwrap()
        };
        assert!(block_on(other.clone().write("two".into(), None)).unwrap());
        assert_eq!(rename(&place, Some("other"), "two"), NotebookMoved::Taken);
        assert_eq!(rename(&other, None, "one"), NotebookMoved::Changed);
        assert_eq!(rename(&other, None, "two"), NotebookMoved::Done);
        assert_eq!(rename(&place, Some("other"), "two"), NotebookMoved::Done);
        assert_eq!(block_on(place.clone().read()).unwrap(), None);
        assert_eq!(
            rename(&other, Some(&place.label()), "two"),
            NotebookMoved::Done
        );
        assert_eq!(block_on(place.read()).unwrap().as_deref(), Some("two"));
    }

    #[test]
    fn a_server_keeps_notebooks() {
        let (_dir, db) = database(1);
        let (addr, server) = serve(db);
        let name = "detumble".to_string();
        replaced_by_who_saw_it(Place::Server { addr, name });
        assert_eq!(block_on(list(addr)).unwrap(), ["detumble"]);
        let name = "../up".to_string();
        let refused = Place::Server { addr, name }.write(String::new(), None);
        let refused = block_on(refused).unwrap_err();
        assert!(refused.contains("can't name a notebook"), "{refused}");
        block_on(server.cancel()).unwrap();
    }

    #[test]
    fn a_file_is_a_notebook() {
        let dir = tempfile::tempdir().unwrap();
        replaced_by_who_saw_it(Place::File(dir.path().join("a.py")));
    }
}
