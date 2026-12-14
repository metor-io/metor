//! Runs a sender on threads of its own, with blocks made elsewhere.

use std::collections::VecDeque;
use std::fmt::Display;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{BLOCK_SAMPLES, Iq16};
use crate::ahead::Mark;
use crate::power::PowerPlan;
use crate::radio::{Monitor, RadioError, Transmitter};
use crate::sender::{Block, Input, Next, Sender, Status};
use crate::timebase::{HostTime, Reading};

/// Inputs that may wait for the thread.
const INPUTS: usize = 256;
/// Blocks that may wait to be queued: 128 ms.
const BLOCKS: usize = 128;
/// The most blocks queued.
const QUEUED: usize = 256;
/// A missing block is waited for until less signal (ns) than this is waiting
/// to leave, or for as long as the radio's clock is unread, as until then no
/// maker knows which block is due.
const MUST_SEND: i64 = 8_000_000;
/// How often the radio's clock is read.
const CLOCK_PERIOD: Duration = Duration::from_secs(1);
/// How long the monitor waits for an event.
const EVENT_WAIT: Duration = Duration::from_millis(100);
/// How long to wait when there is nothing to do.
const IDLE: Duration = Duration::from_millis(10);
/// How long to wait for a block.
const POLL: Duration = Duration::from_micros(500);

/// A block on its way to the radio.
#[derive(Clone, Debug, PartialEq)]
pub struct Queued {
    pub run: u64,
    pub first: u64,
    pub valid: bool,
    pub samples: Vec<Iq16>,
}

impl Queued {
    fn block(&self) -> Block<'_> {
        Block {
            run: self.run,
            first: self.first,
            valid: self.valid,
            samples: &self.samples,
        }
    }
}

/// What the RF thread said last.
#[derive(Clone, Copy, Debug)]
pub struct Report {
    pub radio: Status,
    /// Where the stream is, if it is streaming and its clock has been read.
    pub mark: Option<Mark>,
    /// How much signal (ns) is waiting to leave, if that is known.
    pub waiting: Option<i64>,
}

/// The newest report.
type Slot = Arc<Mutex<Option<Report>>>;

/// A radio sending blocks on threads of its own. Dropping it mutes the radio
/// and waits for its threads.
pub struct RfThread {
    inputs: SyncSender<Input>,
    blocks: SyncSender<Queued>,
    free: Receiver<Vec<Iq16>>,
    report: Slot,
    /// None once its end has been reported.
    worker: Option<Worker<Result<(), String>>>,
}

impl RfThread {
    /// `open` finds the radio, on the new thread as it can take seconds.
    pub fn spawn<T, M, E>(
        plan: PowerPlan,
        open: impl FnOnce() -> Result<(T, M), E> + Send + 'static,
    ) -> io::Result<Self>
    where
        T: Transmitter,
        M: Monitor + 'static,
        E: Display,
    {
        let (inputs, heard) = sync_channel(INPUTS);
        let (blocks, queued) = sync_channel(BLOCKS);
        let (recycle, free) = sync_channel(BLOCKS);
        for _ in 0..BLOCKS {
            let _ = recycle.try_send(vec![Iq16::default(); BLOCK_SAMPLES]);
        }
        let report = Slot::default();
        let to_self = inputs.clone();
        let reports = report.clone();
        let worker = Worker::spawn("rf", move |stop| {
            let (radio, monitor) = open().map_err(|error| error.to_string())?;
            let sender = Sender::new(radio, &plan).map_err(|error| error.to_string())?;
            let _watch = Worker::spawn("rf-watch", move |stop| watch(monitor, &to_self, stop))
                .map_err(|error| error.to_string())?;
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

    /// Returns a recycled sample buffer of length `BLOCK_SAMPLES` if available,
    /// avoiding steady-state heap allocations on the cyclic thread.
    pub fn take_buffer(&self) -> Vec<Iq16> {
        let mut buf = self
            .free
            .try_recv()
            .unwrap_or_else(|_| Vec::with_capacity(BLOCK_SAMPLES));
        buf.resize(BLOCK_SAMPLES, Iq16::default());
        buf
    }

    /// Never waits. Returns false if the thread is too far behind to take it.
    pub fn send(&self, input: Input) -> bool {
        self.inputs.try_send(input).is_ok()
    }

    /// Never waits. Returns false if the thread is too far behind to take it.
    pub fn queue(&self, block: Queued) -> bool {
        self.blocks.try_send(block).is_ok()
    }

    /// The newest report, if there has been one, or why the thread ended. Its
    /// end is reported once.
    pub fn report(&mut self) -> Result<Option<Report>, String> {
        if let Some(worker) = self.worker.take_if(|worker| worker.is_finished()) {
            let ended = worker.join().ok_or("the RF thread panicked")?;
            ended?;
            *lock(&self.report) = None;
        }
        Ok(*lock(&self.report))
    }
}

fn lock(slot: &Slot) -> std::sync::MutexGuard<'_, Option<Report>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends what is queued until stopped.
fn transmit<T: Transmitter>(
    mut sender: Sender<T>,
    inputs: &Receiver<Input>,
    blocks: &Receiver<Queued>,
    recycle: &SyncSender<Vec<Iq16>>,
    report: &Slot,
    stop: &AtomicBool,
) {
    let mut queue = Queue::with_recycle(recycle.clone());
    while !stop.load(Ordering::Relaxed) {
        inputs.try_iter().take(INPUTS).for_each(|i| sender.apply(i));
        queue.extend(blocks.try_iter().take(BLOCKS));
        let now = HostTime::now();
        let next = sender.next(now);
        let waiting = next.and_then(|next| Some(next.leaves?.0 - now.wall.0));
        *lock(report) = Some(Report {
            radio: sender.status(now),
            mark: next.and_then(mark),
            waiting,
        });
        let Some(next) = next else {
            thread::sleep(IDLE);
            continue;
        };
        let block = queue.take(&next);
        if block.is_none() && waiting.is_none_or(|waiting| waiting > MUST_SEND) {
            thread::sleep(POLL);
            continue;
        }
        sender.send(now, block.as_ref().map(Queued::block));
        if let Some(block) = block {
            let _ = recycle.try_send(block.samples);
        }
    }
}

fn mark(next: Next) -> Option<Mark> {
    Some(Mark {
        run: next.run,
        sample: next.first,
        leaves: next.leaves?,
    })
}

/// Blocks in the order they came.
#[derive(Default)]
struct Queue {
    blocks: VecDeque<Queued>,
    recycle: Option<SyncSender<Vec<Iq16>>>,
}

impl Queue {
    fn with_recycle(recycle: SyncSender<Vec<Iq16>>) -> Self {
        Self {
            blocks: VecDeque::new(),
            recycle: Some(recycle),
        }
    }

    fn release(&self, block: Queued) {
        if let Some(recycle) = &self.recycle {
            let _ = recycle.try_send(block.samples);
        }
    }

    /// Adds blocks, dropping the oldest if there are too many.
    fn extend(&mut self, blocks: impl Iterator<Item = Queued>) {
        for block in blocks {
            if self.blocks.len() == QUEUED
                && let Some(old) = self.blocks.pop_front()
            {
                self.release(old);
            }
            self.blocks.push_back(block);
        }
    }

    /// The block due, if it is first. Those before it, or of another run,
    /// are dropped.
    fn take(&mut self, next: &Next) -> Option<Queued> {
        let stale = |block: &Queued| block.run != next.run || block.first < next.first;
        while self.blocks.front().is_some_and(stale) {
            if let Some(old) = self.blocks.pop_front() {
                self.release(old);
            }
        }
        let due = self.blocks.front()?.first == next.first;
        due.then(|| self.blocks.pop_front()).flatten()
    }
}

/// A thread that is stopped and waited for when dropped.
pub struct Worker<R> {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<R>>,
}

impl<R: Send + 'static> Worker<R> {
    /// Runs `body` until it returns. It should return soon after its flag is
    /// set.
    pub fn spawn(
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
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// What the thread returned, or none if it panicked.
    pub fn join(mut self) -> Option<R> {
        self.thread.take()?.join().ok()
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

/// Passes on what the radio says until stopped.
pub fn watch<M: Monitor, I: From<Input>>(mut radio: M, inputs: &SyncSender<I>, stop: &AtomicBool) {
    let mut read: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let due = read.is_none_or(|at| at.elapsed() >= CLOCK_PERIOD);
        let heard = if due {
            read = Some(Instant::now());
            read_clock(&mut radio).map(Some)
        } else {
            radio.event(EVENT_WAIT).map(|event| event.map(Input::Event))
        };
        match heard {
            Ok(Some(input)) => pass_on(input.into(), inputs, stop),
            Ok(None) => {}
            Err(error) => {
                pass_on(Input::MonitorFailed(error).into(), inputs, stop);
                thread::sleep(EVENT_WAIT);
            }
        }
    }
}

fn read_clock<M: Monitor>(radio: &mut M) -> Result<Input, RadioError> {
    let before = HostTime::now();
    let radio = radio.now()?;
    let after = HostTime::now();
    Ok(Input::Clock(Reading {
        before,
        radio,
        after,
    }))
}

/// Waits for room, as no fault may be lost.
fn pass_on<I>(input: I, inputs: &SyncSender<I>, stop: &AtomicBool) {
    let mut input = input;
    while !stop.load(Ordering::Relaxed) {
        match inputs.try_send(input) {
            Err(TrySendError::Full(back)) => {
                input = back;
                thread::sleep(IDLE);
            }
            Ok(()) | Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

#[cfg(test)]
mod tests;
