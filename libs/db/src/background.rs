//! Background worker threads owned by [`DB`](crate::DB) for draining WAL
//! buffers into storage and sealing rolled time-series nodes.

use std::{
    future::Future,
    mem,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
#[cfg(not(target_family = "wasm"))]
use std::{pin::Pin, sync::Condvar, thread};
#[cfg(not(target_family = "wasm"))]
use web_time::Instant;

use stellarator::sync::WaitQueue;
use tracing::error;

use crate::{Component, Error, msg_log::MsgLog};

/// A component or message log with WAL data to persist.
pub(crate) enum Pending {
    Component(Component),
    MsgLog(MsgLog),
}

impl Pending {
    fn persist(self) {
        // Cleared before draining, so a push that lands after the drain
        // queues the WAL again.
        let result = match self {
            Pending::Component(component) => {
                component.queued.swap(false, Ordering::AcqRel);
                component.flush_pending()
            }
            Pending::MsgLog(log) => {
                log.queued.swap(false, Ordering::AcqRel);
                log.flush_pending()
            }
        };
        if let Err(err) = result {
            error!(?err, "failed to persist wal data");
        }
    }
}

/// Batching policy for the background persistence thread.
///
/// Waiting briefly before draining lets multiple pushes coalesce into a single
/// wakeup and write pass. Larger windows add corresponding visibility latency
/// for persisted readers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gather {
    /// Sleeps for the gather window, minimizing idle CPU usage.
    Sleep(Duration),
    /// Yields in a loop for the gather window to minimize wake-up latency at
    /// the cost of higher CPU usage under load.
    Spin(Duration),
}

impl Gather {
    #[cfg(not(target_family = "wasm"))]
    fn wait(self) {
        match self {
            Gather::Sleep(window) if !window.is_zero() => thread::sleep(window),
            Gather::Sleep(_) => {}
            Gather::Spin(window) => {
                let gathered = Instant::now() + window;
                while Instant::now() < gathered {
                    thread::yield_now();
                }
            }
        }
    }
}

impl Default for Gather {
    /// Defaults to a 1 ms sleep window to minimize idle CPU usage.
    fn default() -> Self {
        Gather::Sleep(Duration::from_millis(1))
    }
}

/// The WALs waiting for the persist thread, which blocks on `ready` rather
/// than running an executor: persisting is synchronous, and a condvar wakes
/// it from any thread.
struct PersistQueue {
    state: Mutex<PersistState>,
    #[cfg(not(target_family = "wasm"))]
    ready: Condvar,
    /// The browser's persist task waits here instead: the page's only thread
    /// can't block on a condvar.
    #[cfg(target_family = "wasm")]
    woken: WaitQueue,
}

impl Default for PersistQueue {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            #[cfg(not(target_family = "wasm"))]
            ready: Condvar::new(),
            #[cfg(target_family = "wasm")]
            woken: WaitQueue::new(),
        }
    }
}

#[derive(Default)]
struct PersistState {
    pending: Vec<Pending>,
    gather: Gather,
    closed: bool,
}

impl PersistQueue {
    fn lock(&self) -> MutexGuard<'_, PersistState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Persists what is queued until the queue closes, draining any remaining
    /// queued batches before exiting.
    #[cfg(not(target_family = "wasm"))]
    fn run(&self) {
        let mut state = self.lock();
        loop {
            if state.pending.is_empty() {
                if state.closed {
                    return;
                }
                state = self
                    .ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let gather = state.gather;
            let closed = state.closed;
            drop(state);
            if !closed {
                gather.wait();
            }
            state = self.lock();
            let batch = mem::take(&mut state.pending);
            drop(state);
            for pending in batch {
                pending.persist();
            }
            state = self.lock();
        }
    }

    /// [`Self::run`] as a task, for the browser.
    #[cfg(target_family = "wasm")]
    async fn run_task(&self) {
        loop {
            let ready = self
                .woken
                .wait_for(|| {
                    let state = self.lock();
                    state.closed || !state.pending.is_empty()
                })
                .await;
            if ready.is_err() {
                return;
            }
            let (gather, closed) = {
                let state = self.lock();
                (state.gather, state.closed)
            };
            if !closed
                && let Gather::Sleep(window) | Gather::Spin(window) = gather
                && !window.is_zero()
            {
                stellarator::sleep(window).await;
            }
            let batch = mem::take(&mut self.lock().pending);
            for pending in batch {
                pending.persist();
            }
            if closed && self.lock().pending.is_empty() {
                return;
            }
        }
    }

    fn notify(&self) {
        #[cfg(not(target_family = "wasm"))]
        self.ready.notify_one();
        #[cfg(target_family = "wasm")]
        self.woken.wake_all();
    }

    fn close(&self) {
        self.lock().closed = true;
        self.notify();
    }
}

/// Hands components and message logs with new WAL data to the persist thread.
#[derive(Clone)]
pub(crate) struct Persister(Arc<PersistQueue>);

impl Persister {
    /// Queues a WAL for persisting unless its `queued` flag says it already
    /// is. Returns whether the persist thread needs a [`wake`](Self::wake),
    /// which a caller pushing many WALs at once sends after the last.
    pub(crate) fn queue(&self, queued: &AtomicBool, pending: impl FnOnce() -> Pending) -> bool {
        if queued.swap(true, Ordering::AcqRel) {
            return false;
        }
        let mut state = self.0.lock();
        state.pending.push(pending());
        state.pending.len() == 1
    }

    pub(crate) fn wake(&self) {
        self.0.notify();
    }

    /// Takes effect from the next batch.
    pub(crate) fn set_gather(&self, gather: Gather) {
        self.0.lock().gather = gather;
    }
}

#[cfg(not(target_family = "wasm"))]
type Job = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()>>> + Send>;

/// How often the seal thread checks for jobs and its close without a wake.
/// A wake from another thread can go missing, and this bounds what that
/// costs: a delayed spawn, rather than a db that never finishes dropping.
#[cfg(not(target_family = "wasm"))]
const SEAL_POLL: Duration = Duration::from_millis(100);

/// Tasks handed from any thread to the seal thread's executor.
#[cfg(not(target_family = "wasm"))]
struct Jobs {
    queue: Mutex<Vec<Job>>,
    waker: WaitQueue,
    closed: AtomicBool,
}

#[cfg(not(target_family = "wasm"))]
impl Jobs {
    fn new() -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            waker: WaitQueue::new(),
            closed: AtomicBool::new(false),
        }
    }

    /// Spawns what is queued until the queue closes.
    async fn run(&self) {
        while !self.closed.load(Ordering::Acquire) {
            let woken = self
                .waker
                .wait_for(|| self.closed.load(Ordering::Acquire) || !self.lock().is_empty());
            let woken = async {
                let _ = woken.await;
            };
            futures_lite::future::or(woken, stellarator::sleep(SEAL_POLL)).await;
            for job in mem::take(&mut *self.lock()) {
                stellarator::spawn(job());
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Job>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.waker.wake_all();
    }
}

/// Spawns tasks onto the seal thread from any thread (or directly onto the
/// page's executor in the browser, where there is only one thread).
#[derive(Clone)]
pub(crate) struct Spawner(#[cfg(not(target_family = "wasm"))] Arc<Jobs>);

impl Spawner {
    pub(crate) fn spawn<F: Future<Output = ()> + 'static>(
        &self,
        task: impl FnOnce() -> F + Send + 'static,
    ) {
        #[cfg(not(target_family = "wasm"))]
        {
            self.0.lock().push(Box::new(move || Box::pin(task())));
            self.0.waker.wake_all();
        }
        #[cfg(target_family = "wasm")]
        drop(stellarator::spawn(task()));
    }
}

/// Handles to the db's threads, for the components and logs it creates.
#[derive(Clone)]
pub struct Background {
    pub(crate) persister: Persister,
    /// Runs each time series' lifecycle task, whose seals checksum and fsync
    /// off the persist thread.
    pub(crate) sealer: Spawner,
}

/// The db's threads, closed and joined on drop. In the browser the persister
/// is a task on the page-driven executor, which ends once closed.
pub struct Workers {
    background: Background,
    #[cfg(not(target_family = "wasm"))]
    threads: Vec<thread::JoinHandle<()>>,
}

impl Workers {
    #[cfg(target_family = "wasm")]
    pub fn new() -> Result<Self, Error> {
        let persist = Arc::new(PersistQueue::default());
        let run_persist = persist.clone();
        drop(stellarator::spawn(async move {
            run_persist.run_task().await;
        }));
        Ok(Self {
            background: Background {
                persister: Persister(persist),
                sealer: Spawner(),
            },
        })
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn new() -> Result<Self, Error> {
        let persist = Arc::new(PersistQueue::default());
        let seal = Arc::new(Jobs::new());
        let threads = vec![
            thread::Builder::new()
                .name("metor-db-persist".into())
                .spawn({
                    let persist = persist.clone();
                    move || persist.run()
                })?,
            thread::Builder::new().name("metor-db-seal".into()).spawn({
                let seal = seal.clone();
                move || stellarator::run(|| async move { seal.run().await })
            })?,
        ];
        Ok(Self {
            background: Background {
                persister: Persister(persist),
                sealer: Spawner(seal),
            },
            threads,
        })
    }

    pub fn background(&self) -> &Background {
        &self.background
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.background.persister.0.close();
        #[cfg(not(target_family = "wasm"))]
        {
            self.background.sealer.0.close();
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
    }
}

/// Threads shared by the tests that create components outside a db.
#[cfg(test)]
pub(crate) fn test_background() -> &'static Background {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    WORKERS
        .get_or_init(|| Workers::new().expect("spawning db threads"))
        .background()
}
