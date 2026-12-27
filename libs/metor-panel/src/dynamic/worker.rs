//! Runs dynamic-node constructors and producers on a dedicated stellarator
//! executor. Builds use a synchronous request/reply channel; node disposal
//! runs on the same thread to keep timer cancellation on its owning executor.
//!
//! The browser has one thread, whose executor is already the producers', so
//! there jobs and disposals run inline and no worker task exists.

use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use crossbeam_channel::{Receiver, TryRecvError};
#[cfg(not(target_family = "wasm"))]
use crossbeam_channel::{Sender, unbounded};

use crate::dynamic::Node;

/// A unit of work for the worker thread. The reply channel is closed over
/// rather than carried alongside, which is what lets one channel serve every
/// return type — a node graph builds nodes, a program builds nodes and the
/// cells that watch them, and the thread does not care which.
#[cfg(not(target_family = "wasm"))]
type Job = Box<dyn FnOnce() + Send + 'static>;

/// Cheap clonable handle to the worker, cloned out of its session so it
/// can travel into a build job and into the expression that job returns.
#[derive(Clone)]
pub struct WorkerHandle {
    #[cfg(not(target_family = "wasm"))]
    tx: Sender<Job>,
    /// Disposal channel for `Arc<Node>` whose strong count is
    /// about to go to 1 (then 0) on a non-worker thread. Routing them here
    /// guarantees the actual drop — and the cancellation of the underlying
    /// `JoinHandleDropGuard` — happens on the thread that owns the
    /// stellarator timer, which avoids the cross-thread spinlock deadlock
    /// in `maitake::time::Sleep::drop`.
    #[cfg(not(target_family = "wasm"))]
    dispose_tx: Sender<Arc<Node>>,
}

impl WorkerHandle {
    /// Run `f` on the worker thread; block until it returns.
    ///
    /// `None` means the worker thread is gone, which is the only way this
    /// fails. Everything a caller wants to say about *its own* failure travels
    /// in `T`.
    pub fn call<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        #[cfg(target_family = "wasm")]
        {
            Some(f())
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
            let job: Job = Box::new(move || {
                let _ = reply_tx.send(f());
            });
            if self.tx.send(job).is_err() {
                return None;
            }
            reply_rx.recv().ok()
        }
    }

    /// Hand `arc` to the worker thread for disposal. Best-effort: if the
    /// worker is gone, we drop locally as a fallback.
    pub fn dispose(&self, arc: Arc<Node>) {
        #[cfg(target_family = "wasm")]
        drop(arc);
        #[cfg(not(target_family = "wasm"))]
        if let Err(crossbeam_channel::SendError(arc)) = self.dispose_tx.send(arc) {
            drop(arc);
        }
    }
}

/// A session's worker thread. It runs until quit cancels it or, once its
/// session and every expression built on it are gone, nothing can reach it.
pub struct DynamicWorker {
    handle: WorkerHandle,
}

impl DynamicWorker {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::start(crate::background_tasks::BackgroundTasks::default())
    }

    pub(crate) fn start(tasks: crate::background_tasks::BackgroundTasks) -> Self {
        #[cfg(target_family = "wasm")]
        drop(tasks);
        #[cfg(not(target_family = "wasm"))]
        let (tx, rx) = unbounded::<Job>();
        #[cfg(not(target_family = "wasm"))]
        let (dispose_tx, dispose_rx) = unbounded::<Arc<Node>>();
        #[cfg(not(target_family = "wasm"))]
        tasks.spawn(stellarator::util::CancelToken::new(), move || async move {
            run_worker(rx, dispose_rx).await;
        });
        Self {
            #[cfg(not(target_family = "wasm"))]
            handle: WorkerHandle { tx, dispose_tx },
            #[cfg(target_family = "wasm")]
            handle: WorkerHandle {},
        }
    }

    /// Borrow the cheap clonable handle.
    pub fn handle(&self) -> &WorkerHandle {
        &self.handle
    }
}

/// Single drainer for both build jobs and Arc disposals. Disposing here —
/// rather than letting the gpui main thread drop the Arc directly — keeps
/// `Sleep::drop` (and any other timer-touching destructor inside the
/// spawned task) on the thread that owns the timer's spinlock.
#[cfg(not(target_family = "wasm"))]
async fn run_worker(rx: Receiver<Job>, dispose_rx: Receiver<Arc<Node>>) {
    loop {
        // A job closes over its own reply channel; if the requester went
        // away, the result is dropped silently.
        let jobs_closed = loop {
            match rx.try_recv() {
                Ok(job) => job(),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        // Drain the graveyard. `drop(arc)` here triggers the
        // `JoinHandleDropGuard` inside `Node`, which calls `cancel()`
        // on the underlying maitake task — and `cancel()` on the same
        // thread the task was spawned on synchronously deallocates without
        // needing to fight the timer's spinlock.
        let graveyard_closed = loop {
            match dispose_rx.try_recv() {
                Ok(arc) => drop(arc),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        // Nothing holds a handle: the session closed and its last
        // expression was disposed.
        if jobs_closed && graveyard_closed {
            return;
        }
        // Yield to the executor so the producer tasks we just spawned
        // actually get to run, and poll the inbox again shortly. Build
        // requests are rare (200 ms debounce) so the 2 ms re-poll is
        // invisible to the user.
        stellarator::sleep(Duration::from_millis(2)).await;
    }
}
