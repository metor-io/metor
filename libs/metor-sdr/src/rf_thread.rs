//! Runs a [`Sender`] on dedicated background threads, fed blocks made elsewhere.

use std::collections::VecDeque;
use std::fmt::{self, Display};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::ahead::Mark;
use crate::power::PowerPlan;
use crate::radio::{Monitor, RadioError, Transmitter};
use crate::sender::{Block, NextBlock, RunId, Sender, SenderInput, SenderStatus};
use crate::timebase::{ClockReading, HostTime};
use crate::{BLOCK_SAMPLES, Iq16};

/// Maximum queued control inputs.
const INPUT_QUEUE_LEN: usize = 256;
/// Maximum queued TX blocks in transit from producer to RF thread (128 ms).
const BLOCK_CHANNEL_LEN: usize = 128;
/// Maximum buffered TX blocks held inside the RF thread.
const MAX_QUEUED_BLOCKS: usize = 256;
/// Missing blocks are waited on until buffered lead drops below this threshold (ns).
const MUST_SEND_LEAD_NANOS: i64 = 8_000_000;
/// Period between hardware clock readings.
const CLOCK_PERIOD: Duration = Duration::from_secs(1);
/// Poll timeout when waiting for asynchronous radio events.
const EVENT_WAIT: Duration = Duration::from_millis(100);
/// Idle sleep when no stream is active.
const IDLE_SLEEP: Duration = Duration::from_millis(10);
/// Poll interval while waiting for a due block to arrive.
const POLL_SLEEP: Duration = Duration::from_micros(500);

/// An owned millisecond block queued for transmission by [`RfThread`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedBlock {
    /// Stream run identifier this block belongs to.
    pub run: RunId,
    /// Sample index within `run` of this block's first sample.
    pub first_sample: u64,
    /// Whether the signal generator marked this block valid to transmit.
    pub valid: bool,
    /// Exactly [`BLOCK_SAMPLES`] complex baseband samples.
    pub samples: Vec<Iq16>,
}

impl QueuedBlock {
    fn as_block(&self) -> Block<'_> {
        Block {
            run: self.run,
            first_sample: self.first_sample,
            valid: self.valid,
            samples: &self.samples,
        }
    }
}

/// Snapshot of [`RfThread`] telemetry reported back to the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RfReport {
    /// Current RF safety state and counters.
    pub radio: SenderStatus,
    /// Current stream mark, if streaming and the radio clock has been read.
    pub mark: Option<Mark>,
    /// Buffered lead time ahead of departure in nanoseconds (may be negative if late).
    pub buffered_nanos: Option<i64>,
}

/// Why [`RfThread`] terminated unexpectedly.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RfThreadError {
    /// Opening the radio hardware failed.
    #[error("{0}")]
    Open(String),
    /// Spawning the radio monitor thread failed.
    #[error("could not start the RF watch thread: {0}")]
    SpawnWatch(#[source] io::Error),
    /// The background RF thread panicked.
    #[error("the RF thread panicked")]
    Panicked,
}

/// Shared slot holding the newest [`RfReport`].
#[derive(Clone, Default)]
struct ReportSlot(Arc<Mutex<Option<RfReport>>>);

impl ReportSlot {
    fn lock(&self) -> MutexGuard<'_, Option<RfReport>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Owns background TX and monitor threads for a software-defined radio.
///
/// Dropping [`RfThread`] signals shutdown, mutes the radio, and joins its threads.
pub struct RfThread {
    inputs: SyncSender<SenderInput>,
    blocks: SyncSender<QueuedBlock>,
    free: Receiver<Vec<Iq16>>,
    report: ReportSlot,
    /// `None` once thread termination has been reported.
    worker: Option<Worker<Result<(), RfThreadError>>>,
}

impl fmt::Debug for RfThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RfThread")
            .field("active", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl RfThread {
    /// Spawns background TX and monitor threads.
    ///
    /// `open` runs on the background thread because opening SDR hardware can take seconds.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if the OS thread cannot be spawned.
    pub fn spawn<T, M, E>(
        plan: PowerPlan,
        open: impl FnOnce() -> Result<(T, M), E> + Send + 'static,
    ) -> io::Result<Self>
    where
        T: Transmitter,
        M: Monitor + 'static,
        E: Display,
    {
        let (inputs, heard) = sync_channel(INPUT_QUEUE_LEN);
        let (blocks, queued) = sync_channel(BLOCK_CHANNEL_LEN);
        let (recycle, free) = sync_channel(BLOCK_CHANNEL_LEN);
        for _ in 0..BLOCK_CHANNEL_LEN {
            let _ = recycle.try_send(vec![Iq16::ZERO; BLOCK_SAMPLES]);
        }
        let report = ReportSlot::default();
        let to_self = inputs.clone();
        let reports = report.clone();
        let worker = Worker::spawn("rf", move |stop| {
            let (radio, monitor) =
                open().map_err(|error| RfThreadError::Open(error.to_string()))?;
            let sender = Sender::new(radio, plan);
            let _watch = Worker::spawn("rf-watch", move |stop| watch(monitor, &to_self, stop))
                .map_err(RfThreadError::SpawnWatch)?;
            transmit(sender, &heard, &queued, &recycle, &reports, stop);
            Ok(())
        })?;
        Ok(Self {
            inputs,
            blocks,
            free,
            report,
            worker: Some(worker),
        })
    }

    /// Returns a recycled sample buffer of length [`BLOCK_SAMPLES`] if available,
    /// avoiding steady-state heap allocations on the cyclic thread.
    #[must_use]
    pub fn take_buffer(&self) -> Vec<Iq16> {
        let mut buf = self
            .free
            .try_recv()
            .unwrap_or_else(|_| Vec::with_capacity(BLOCK_SAMPLES));
        buf.resize(BLOCK_SAMPLES, Iq16::ZERO);
        buf
    }

    /// Sends a control input without blocking.
    ///
    /// # Errors
    ///
    /// Returns [`TrySendError`] if the input queue is full or the RF thread has exited.
    pub fn send(&self, input: SenderInput) -> Result<(), TrySendError<SenderInput>> {
        self.inputs.try_send(input)
    }

    /// Queues a block for transmission without blocking.
    ///
    /// # Errors
    ///
    /// Returns [`TrySendError`] containing the rejected [`QueuedBlock`] if the queue is full
    /// or the RF thread has exited (allowing callers to recycle `block.samples`).
    pub fn queue(&self, block: QueuedBlock) -> Result<(), TrySendError<QueuedBlock>> {
        self.blocks.try_send(block)
    }

    /// Returns the newest [`RfReport`], or the [`RfThreadError`] that terminated the thread.
    ///
    /// Termination is reported at most once; subsequent calls return `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns [`RfThreadError`] if the background thread failed or panicked.
    pub fn report(&mut self) -> Result<Option<RfReport>, RfThreadError> {
        if let Some(worker) = self.worker.take_if(|w| w.is_finished()) {
            let ended = worker.join().map_err(|_| RfThreadError::Panicked)?;
            ended?;
            *self.report.lock() = None;
        }
        Ok(*self.report.lock())
    }
}

/// Runs the transmit loop until `stop` is set.
fn transmit<T: Transmitter>(
    mut sender: Sender<T>,
    inputs: &Receiver<SenderInput>,
    blocks: &Receiver<QueuedBlock>,
    recycle: &SyncSender<Vec<Iq16>>,
    report: &ReportSlot,
    stop: &AtomicBool,
) {
    let mut queue = Queue::with_recycle(recycle.clone());
    while !stop.load(Ordering::Relaxed) {
        inputs
            .try_iter()
            .take(INPUT_QUEUE_LEN)
            .for_each(|input| sender.apply(input));
        queue.extend(blocks.try_iter().take(BLOCK_CHANNEL_LEN));
        let now = HostTime::now();
        let due = sender.next_block(now);
        let buffered_nanos = due.and_then(|next| {
            next.leaves_at
                .map(|leaves_at| leaves_at.signed_duration_since(now.wall))
        });
        *report.lock() = Some(RfReport {
            radio: sender.status(now),
            mark: due.and_then(NextBlock::to_mark),
            buffered_nanos,
        });
        let Some(due) = due else {
            thread::sleep(IDLE_SLEEP);
            continue;
        };
        let queued = queue.take(&due);
        if queued.is_none() && buffered_nanos.is_none_or(|lead| lead > MUST_SEND_LEAD_NANOS) {
            thread::sleep(POLL_SLEEP);
            continue;
        }
        sender.send(now, queued.as_ref().map(QueuedBlock::as_block));
        if let Some(queued) = queued {
            let _ = recycle.try_send(queued.samples);
        }
    }
}

/// FIFO queue of pending transmit blocks, discarding stale entries and recycling buffers.
#[derive(Default)]
struct Queue {
    blocks: VecDeque<QueuedBlock>,
    recycle: Option<SyncSender<Vec<Iq16>>>,
}

impl Queue {
    fn with_recycle(recycle: SyncSender<Vec<Iq16>>) -> Self {
        Self {
            blocks: VecDeque::new(),
            recycle: Some(recycle),
        }
    }

    fn release(&self, block: QueuedBlock) {
        if let Some(recycle) = &self.recycle {
            let _ = recycle.try_send(block.samples);
        }
    }

    /// Appends blocks, dropping the oldest if capacity is exceeded.
    fn extend(&mut self, blocks: impl Iterator<Item = QueuedBlock>) {
        for block in blocks {
            if self.blocks.len() == MAX_QUEUED_BLOCKS
                && let Some(old) = self.blocks.pop_front()
            {
                self.release(old);
            }
            self.blocks.push_back(block);
        }
    }

    /// Pops the block matching `due`, discarding earlier blocks or blocks from other runs.
    fn take(&mut self, due: &NextBlock) -> Option<QueuedBlock> {
        let stale =
            |block: &QueuedBlock| block.run != due.run || block.first_sample < due.first_sample;
        while self.blocks.front().is_some_and(stale) {
            if let Some(old) = self.blocks.pop_front() {
                self.release(old);
            }
        }
        if self.blocks.front()?.first_sample == due.first_sample {
            self.blocks.pop_front()
        } else {
            None
        }
    }
}

/// A background thread that is signaled to stop and joined automatically on drop.
pub(crate) struct Worker<R> {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<R>>,
}

impl<R: Send + 'static> Worker<R> {
    /// Spawns a named thread running `body` with a shared cancellation flag.
    pub(crate) fn spawn(
        name: &str,
        body: impl FnOnce(&AtomicBool) -> R + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn(move || body(&stopped))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl<R> Worker<R> {
    pub(crate) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Consumes the worker and returns its thread join result.
    pub(crate) fn join(mut self) -> thread::Result<R> {
        // `self.thread` is always `Some` prior to `Drop`.
        self.thread.take().expect("worker already joined").join()
    }
}

impl<R> Drop for Worker<R> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Polls hardware clock readings and asynchronous events from `radio` until `stop` is set.
pub(crate) fn watch<M: Monitor, I: From<SenderInput>>(
    mut radio: M,
    inputs: &SyncSender<I>,
    stop: &AtomicBool,
) {
    let mut last_clock: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let due = last_clock.is_none_or(|at| at.elapsed() >= CLOCK_PERIOD);
        let heard = if due {
            last_clock = Some(Instant::now());
            read_clock(&mut radio)
        } else {
            radio
                .recv_event(EVENT_WAIT)
                .map(|event| event.map(SenderInput::Event))
        };
        match heard {
            Ok(Some(input)) => send_blocking(input.into(), inputs, stop),
            Ok(None) => {}
            Err(error) => {
                send_blocking(SenderInput::MonitorFailed(error).into(), inputs, stop);
                thread::sleep(EVENT_WAIT);
            }
        }
    }
}

fn read_clock<M: Monitor>(radio: &mut M) -> Result<Option<SenderInput>, RadioError> {
    let before = HostTime::now();
    let radio_time = radio.radio_time()?;
    let after = HostTime::now();
    Ok(ClockReading::new(before, radio_time, after).map(SenderInput::Clock))
}

/// Delivers `input`, retrying while full so no fault or clock reading is lost.
fn send_blocking<I>(mut input: I, inputs: &SyncSender<I>, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        match inputs.try_send(input) {
            Err(TrySendError::Full(back)) => {
                input = back;
                thread::sleep(IDLE_SLEEP);
            }
            Ok(()) | Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

#[cfg(test)]
mod tests;
