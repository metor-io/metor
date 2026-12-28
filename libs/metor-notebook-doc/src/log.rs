//! Notebooks as entries in message logs, which a server keeps and orders without reading them.
//!
//! Everyone reads the same entries in the same order and skips the same ones, so [`Log`] and
//! [`Catalog`] come out the same everywhere.

use std::collections::HashMap;

use metor_text::FIRST_USER;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::document::Document;
use crate::live::Batch;
use crate::presence::is_agent;
use crate::results::Ran;

/// Names a log.
pub type LogId = [u8; 8];

/// A random id. Logs whose ids begin with 224 are the server's own.
pub fn new_log() -> LogId {
    let mut id = fastrand::u64(..).to_le_bytes();
    id[0] = fastrand::u8(1..224);
    id
}

/// One entry of a notebook's log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Entry {
    /// What the log begins with.
    Start(Document),
    /// Whoever writes this is `person`, a random number that they keep on a new connection.
    Join {
        person: u64,
    },
    Batch(Batch),
    /// The notebook goes on in another log, which starts with it as it was after `taken`
    /// batches and runs. It doesn't count if there have been others.
    Next {
        log: LogId,
        taken: u32,
    },
    /// Someone ran a cell. The last for a cell holds.
    Ran(Ran),
    /// What an agent is called, by the number of its visit. It stays with what the agent ran.
    Named {
        me: u64,
        name: String,
    },
}

/// What an entry that counts said.
#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Start(Document),
    Joined { person: u64, replica: u16 },
    Batch(Batch),
    Next(LogId),
    Ran(Ran),
    Named { me: u64, name: String },
}

/// Reads a notebook's log, and skips what doesn't count.
#[derive(Clone, Debug, Default)]
pub struct Log {
    started: bool,
    /// The connection that began it. The results it begins with are written there, before
    /// anyone joins.
    beginner: Option<u64>,
    replicas: HashMap<u64, u16>,
    /// Who writes on each connection.
    writers: HashMap<u64, u16>,
    /// The last batch number taken from each replica.
    numbers: HashMap<u16, u32>,
    taken: u32,
    ended: bool,
}

impl Log {
    /// How many batches and runs counted.
    pub fn taken(&self) -> u32 {
        self.taken
    }

    /// Reads the next entry, which came on the connection `writer`. `None` if it doesn't count.
    pub fn read(&mut self, writer: u64, entry: Entry) -> Option<Said> {
        if self.ended || self.started == matches!(entry, Entry::Start(_)) {
            return None;
        }
        Some(match entry {
            Entry::Start(document) => {
                self.started = true;
                self.beginner = Some(writer);
                Said::Start(document)
            }
            Entry::Join { person } => {
                let next = FIRST_USER.checked_add(u16::try_from(self.replicas.len()).ok()?);
                let replica = match self.replicas.get(&person) {
                    Some(replica) => *replica,
                    None => next?,
                };
                self.replicas.insert(person, replica);
                self.writers.insert(writer, replica);
                Said::Joined { person, replica }
            }
            Entry::Batch(batch) => {
                let replica = *self.writers.get(&writer)?;
                let number = self.numbers.entry(replica).or_default();
                if !batch.is_by(replica) || batch.number != *number + 1 {
                    return None;
                }
                *number += 1;
                self.taken += 1;
                Said::Batch(batch)
            }
            Entry::Next { log, taken } => {
                if taken != self.taken {
                    return None;
                }
                self.ended = true;
                Said::Next(log)
            }
            Entry::Ran(ran) => {
                if !self.writers.contains_key(&writer) && self.beginner != Some(writer) {
                    return None;
                }
                self.taken += 1;
                Said::Ran(ran)
            }
            // It is written again in every log, so one that ends early loses nothing.
            Entry::Named { me, name } => {
                let known = self.writers.contains_key(&writer) || self.beginner == Some(writer);
                if !known || !is_agent(me) || !is_name(&name) {
                    return None;
                }
                Said::Named { me, name }
            }
        })
    }
}

/// One entry of the log that lists the notebooks. A notebook is known by its first log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Listing {
    Made {
        id: LogId,
        name: String,
    },
    Renamed {
        id: LogId,
        name: String,
    },
    Deleted {
        id: LogId,
    },
    Restored {
        id: LogId,
    },
    /// The notebook went on in `log`. Its older logs say so too.
    Moved {
        id: LogId,
        log: LogId,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notebook {
    pub id: LogId,
    /// The log to open.
    pub log: LogId,
    pub name: String,
    pub deleted: bool,
}

/// The notebooks there are, and those that were deleted.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    notebooks: Vec<Notebook>,
}

impl Catalog {
    /// All of them, oldest first.
    pub fn notebooks(&self) -> &[Notebook] {
        &self.notebooks
    }

    pub fn get(&self, id: LogId) -> Option<&Notebook> {
        self.notebooks.iter().find(|notebook| notebook.id == id)
    }

    /// The notebook called `name`.
    pub fn named(&self, name: &str) -> Option<&Notebook> {
        let mut notebooks = self.notebooks.iter();
        notebooks.find(|notebook| !notebook.deleted && notebook.name == name)
    }

    /// `name`, with a number if there is one called that.
    fn free(&self, name: String) -> String {
        let mut names = (2..).map(|n| format!("{name} {n}"));
        match self.named(&name) {
            None => name,
            Some(_) => names
                .find(|name| self.named(name).is_none())
                .unwrap_or_default(),
        }
    }

    pub fn read(&mut self, listing: Listing) {
        let (Listing::Made { id, .. }
        | Listing::Renamed { id, .. }
        | Listing::Deleted { id }
        | Listing::Restored { id }
        | Listing::Moved { id, .. }) = listing;
        let at = self.notebooks.iter().position(|other| other.id == id);
        match (listing, at) {
            (Listing::Made { name, .. }, None) => {
                let name = self.free(name);
                self.notebooks.push(Notebook {
                    id,
                    log: id,
                    name,
                    deleted: false,
                });
            }
            (Listing::Renamed { name, .. }, Some(at)) if self.named(&name).is_none() => {
                self.notebooks[at].name = name;
            }
            (Listing::Deleted { .. }, Some(at)) => self.notebooks[at].deleted = true,
            (Listing::Restored { .. }, Some(at)) if self.notebooks[at].deleted => {
                let name = self.free(self.notebooks[at].name.clone());
                self.notebooks[at].name = name;
                self.notebooks[at].deleted = false;
            }
            (Listing::Moved { log, .. }, Some(at)) => self.notebooks[at].log = log,
            _ => {}
        }
    }
}

/// Whether a notebook can be called `name`.
pub fn is_name(name: &str) -> bool {
    let fits = !name.is_empty() && name.len() <= 100;
    fits && name.trim() == name && !name.contains(char::is_control)
}

/// An entry as the server keeps it.
pub fn write(entry: &impl Serialize) -> Vec<u8> {
    postcard::to_allocvec(entry).expect("entries are plain data")
}

/// Reads what [`write`] made. `None` for what isn't an entry, such as one of a later version.
pub fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    postcard::from_bytes(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::CellId;
    use crate::results::Outcome;

    fn batch(replica: u16, number: u32) -> Entry {
        let ops = Vec::new();
        Entry::Batch(Batch {
            replica,
            number,
            ops,
        })
    }

    #[test]
    fn a_batch_counts_once_and_only_from_its_author() {
        let mut log = Log::default();
        assert_eq!(log.read(10, Entry::Join { person: 1 }), None, "not begun");
        assert!(log.read(10, Entry::Start(Document::default())).is_some());
        assert_eq!(log.read(10, Entry::Start(Document::default())), None);
        let joined = |person, replica| Some(Said::Joined { person, replica });
        assert_eq!(log.read(10, Entry::Join { person: 1 }), joined(1, 2));
        assert_eq!(log.read(20, Entry::Join { person: 2 }), joined(2, 3));
        assert_eq!(log.read(20, batch(2, 1)), None, "someone else's");
        assert_eq!(log.read(30, batch(2, 1)), None, "from nobody");
        assert_eq!(log.read(10, batch(2, 2)), None, "one is missing");
        assert!(log.read(10, batch(2, 1)).is_some());
        // The same person on a new connection sends it again.
        assert_eq!(log.read(11, Entry::Join { person: 1 }), joined(1, 2));
        assert_eq!(log.read(11, batch(2, 1)), None);
        assert!(log.read(11, batch(2, 2)).is_some());
        assert_eq!(log.taken(), 2);
    }

    #[test]
    fn a_log_ends_where_the_next_one_begins() {
        let mut log = Log::default();
        log.read(10, Entry::Start(Document::default()));
        log.read(10, Entry::Join { person: 1 });
        log.read(10, batch(2, 1));
        let next = new_log();
        let end = |taken| Entry::Next { log: next, taken };
        assert_eq!(log.read(20, end(0)), None, "it would lose a batch");
        assert_eq!(log.read(20, end(1)), Some(Said::Next(next)));
        assert_eq!(log.read(10, batch(2, 2)), None);
        assert_eq!(log.read(20, end(1)), None);
    }

    #[test]
    fn a_run_counts_from_whoever_joined_or_began_the_log() {
        let ran = || {
            Entry::Ran(Ran {
                cell: CellId::random(),
                recipe: 1,
                range: None,
                by: 1,
                at: 0,
                took: 0,
                outcome: Outcome::Failed(String::new()),
            })
        };
        let mut log = Log::default();
        assert_eq!(log.read(10, ran()), None, "not begun");
        log.read(10, Entry::Start(Document::default()));
        assert!(log.read(10, ran()).is_some());
        assert_eq!(log.read(20, ran()), None, "from nobody");
        log.read(20, Entry::Join { person: 1 });
        assert!(log.read(20, ran()).is_some());
        let end = |taken| Entry::Next {
            log: new_log(),
            taken,
        };
        assert_eq!(log.read(20, end(1)), None, "it would lose a result");
        assert!(log.read(20, end(2)).is_some());
    }

    #[test]
    fn only_agents_are_named() {
        let named = |me, name: &str| Entry::Named {
            me,
            name: name.into(),
        };
        let agent = crate::presence::agent();
        let mut log = Log::default();
        log.read(10, Entry::Start(Document::default()));
        assert_eq!(
            log.read(20, named(agent, "Claude Code")),
            None,
            "from nobody"
        );
        log.read(20, Entry::Join { person: 1 });
        assert!(log.read(20, named(agent, "Claude Code")).is_some());
        assert_eq!(log.read(20, named(agent, "")), None);
        let person = crate::presence::visitor();
        assert_eq!(log.read(20, named(person, "Someone")), None);
        assert_eq!(log.taken(), 0);
    }

    #[test]
    fn a_name_is_one_notebooks_at_a_time() {
        let mut catalog = Catalog::default();
        let [a, b, c] = [1, 2, 3].map(|n| [n; 8]);
        let made = |id, name: &str| Listing::Made {
            id,
            name: name.into(),
        };
        let renamed = |id, name: &str| Listing::Renamed {
            id,
            name: name.into(),
        };
        catalog.read(made(a, "rates"));
        catalog.read(made(b, "rates"));
        assert_eq!(catalog.get(b).unwrap().name, "rates 2");
        catalog.read(renamed(b, "rates"));
        assert_eq!(catalog.get(b).unwrap().name, "rates 2");
        catalog.read(Listing::Deleted { id: a });
        assert_eq!(catalog.named("rates"), None);
        catalog.read(renamed(b, "rates"));
        assert_eq!(catalog.named("rates").unwrap().id, b);
        catalog.read(Listing::Restored { id: a });
        assert_eq!(catalog.named("rates 2").unwrap().id, a);
        catalog.read(Listing::Moved { id: a, log: c });
        assert_eq!(catalog.get(a).unwrap().log, c);
        assert_eq!(catalog.notebooks().len(), 2);
    }

    #[test]
    fn entries_read_back() {
        let entry = batch(2, 7);
        assert_eq!(parse(&write(&entry)), Some(entry));
        assert_eq!(parse::<Entry>(&[99, 1, 2]), None);
    }
}
