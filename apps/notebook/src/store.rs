//! Where notebooks are kept: on the metor-db server they query, or in files.

use std::net::SocketAddr;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
use std::time::Duration;

use metor_proto_stellar::Client;
use metor_proto_wkt::{FEATURE_NOTEBOOKS, GetDbInfo, GetNotebook, ListNotebooks, PutNotebook};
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
