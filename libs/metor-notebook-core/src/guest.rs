//! Takes part in a notebook without a window.
//!
//! To the others a guest is one more person in the notebook, with a name and a caret. It runs
//! what it changes, and stores what that leaves, as they do.
//!
//! A [`Guest`] has a thread of its own, on which its [`Desk`] hears the server. What is to be
//! done there is given to it as a function, and [`Guest::until`] waits for something to come of
//! it.

mod desk;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use futures_lite::future::or;
use stellarator::struc_con::{self, Joinable};
use web_time::Instant;

pub use self::desk::{Answer, Desk, Miss, Status, Undone};
use self::desk::{Done, State};
use crate::document::Document;
use crate::feed::{Feed, Heard};
use crate::peer::Peer;
use crate::presence;

/// How often to look for what is due.
const TICK: Duration = Duration::from_millis(200);
/// How long a server may take to give a notebook.
const OPENING: Duration = Duration::from_secs(20);
/// How long a guest who leaves waits for its last changes to be stored.
const LEAVING: Duration = Duration::from_secs(5);
/// How long its goodbye takes to be sent.
const GOODBYE: Duration = Duration::from_millis(100);

type Ask = Box<dyn FnOnce(&mut Desk) + Send>;

/// Who a guest is to the others.
#[derive(Clone, Debug)]
pub struct Visitor {
    /// The number of the visit; see [`crate::presence`].
    pub me: u64,
    /// What an agent is called. It has a made-up name without one.
    pub name: Option<String>,
}

impl Visitor {
    pub fn agent(name: Option<String>) -> Self {
        let me = presence::agent();
        Self { me, name }
    }
}

/// The names of the notebooks on a server.
pub async fn names(addr: SocketAddr) -> Result<Vec<String>, String> {
    let (feed, heard) = Feed::new(addr);
    let look = struc_con::stellar(move || async move {
        let mut peer = Peer::new(presence::visitor(), Some(feed));
        let listed = async {
            while !peer.is_listed() {
                peer.hear(heard.recv().await.ok()?);
            }
            Some(peer.names())
        };
        let late = async {
            stellarator::sleep(OPENING).await;
            None
        };
        or(listed, late).await
    });
    let names = look.join().await.ok().flatten().flatten();
    names.ok_or_else(|| format!("{addr} didn't answer."))
}

/// Someone in a notebook, for as long as this lives.
pub struct Guest {
    asks: Sender<Ask>,
}

/// The guest's thread is gone.
#[derive(Debug, PartialEq)]
pub struct Gone;

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the notebook is closed")
    }
}

impl std::error::Error for Gone {}

enum Event {
    Ask(Ask),
    Heard(Heard),
    Done(Done),
    Tick,
    Closed,
}

impl Guest {
    /// Goes into the notebook called `name`.
    pub async fn open(addr: SocketAddr, name: &str, who: Visitor) -> Result<Self, String> {
        Self::enter(addr, name, who, None).await
    }

    /// Makes a notebook called `name`, and runs what is in it.
    pub async fn create(
        addr: SocketAddr,
        name: &str,
        who: Visitor,
        document: Document,
    ) -> Result<Self, String> {
        Self::enter(addr, name, who, Some(document)).await
    }

    async fn enter(
        addr: SocketAddr,
        name: &str,
        who: Visitor,
        first: Option<Document>,
    ) -> Result<Self, String> {
        let (asks, asked) = async_channel::unbounded();
        let name = name.to_string();
        // It ends by itself once nothing can be asked of it.
        drop(struc_con::stellar(move || async move {
            let (feed, heard) = Feed::new(addr);
            let (tell, done) = async_channel::unbounded();
            let desk = Desk::new(addr, feed, name, who, first, tell);
            sit(desk, asked, heard, done).await;
        }));
        let guest = Self { asks };
        let state = guest.until(OPENING, |desk| match desk.state() {
            State::Opening => None,
            State::Here => Some(Ok(())),
            State::Ended(why) => Some(Err(why.clone())),
        });
        match state.await {
            Ok(Some(entered)) => entered.map(|()| guest),
            Ok(None) => Err(format!("{addr} didn't answer.")),
            Err(gone) => Err(gone.to_string()),
        }
    }

    /// Does something in the notebook.
    pub async fn with<R: Send + 'static>(
        &self,
        act: impl FnOnce(&mut Desk) -> R + Send + 'static,
    ) -> Result<R, Gone> {
        let (tell, told) = async_channel::bounded(1);
        let ask = move |desk: &mut Desk| drop(tell.try_send(act(desk)));
        self.asks.try_send(Box::new(ask)).map_err(|_| Gone)?;
        told.recv().await.map_err(|_| Gone)
    }

    /// Asks `look` each time something happened, until it has an answer. `None` if it had none
    /// for as long as `within`.
    pub async fn until<R: Send + 'static>(
        &self,
        within: Duration,
        mut look: impl FnMut(&mut Desk) -> Option<R> + Send + 'static,
    ) -> Result<Option<R>, Gone> {
        let (tell, told) = async_channel::bounded(1);
        let end = Instant::now() + within;
        let wait = move |desk: &mut Desk| {
            let found = look(desk);
            let over = found.is_some() || Instant::now() >= end;
            if over {
                let _ = tell.try_send(found);
            }
            over || tell.is_closed()
        };
        let ask = move |desk: &mut Desk| desk.wait(Box::new(wait));
        self.asks.try_send(Box::new(ask)).map_err(|_| Gone)?;
        told.recv().await.map_err(|_| Gone)
    }

    /// Waits until all that runs has ended and is stored. Returns whether it did `within` that
    /// time.
    pub async fn settle(&self, within: Duration) -> Result<bool, Gone> {
        let settled = self.until(within, |desk| desk.is_settled().then_some(()));
        Ok(settled.await?.is_some())
    }

    /// Leaves, once all that was changed is stored. Returns whether it was.
    pub async fn leave(&self) -> bool {
        let sent = self.until(LEAVING, |desk| (!desk.has_unsent()).then_some(()));
        let sent = matches!(sent.await, Ok(Some(())));
        let _ = self.with(Desk::leave).await;
        sent
    }
}

/// Runs a guest until nobody can ask anything of it.
async fn sit(mut desk: Desk, asked: Receiver<Ask>, heard: Receiver<Heard>, done: Receiver<Done>) {
    loop {
        // What is waited for longest is looked at last, but the clock can't be kept from it.
        let ask = async { asked.recv().await.map_or(Event::Closed, Event::Ask) };
        let hear = async { heard.recv().await.map_or(Event::Closed, Event::Heard) };
        let done = async { done.recv().await.map_or(Event::Closed, Event::Done) };
        let tick = async {
            stellarator::sleep(TICK).await;
            Event::Tick
        };
        match or(or(ask, done), or(hear, tick)).await {
            Event::Ask(ask) => ask(&mut desk),
            Event::Heard(heard) => desk.hear(heard),
            Event::Done(done) => desk.done(done),
            Event::Tick => {}
            Event::Closed => break,
        }
        desk.tend();
    }
    desk.leave();
    stellarator::sleep(GOODBYE).await;
}
