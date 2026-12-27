//! Receives IQ samples from a [`Receiver`] on a background thread, framing them into 1 ms blocks.

use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver as Channel, SyncSender, sync_channel};

use crate::radio::{RadioError, Receiver, RxRead};
use crate::rf_thread::Worker;
use crate::timebase::RadioTime;
use crate::{BLOCK_SAMPLES, Iq16, SAMPLE_NANOS};

/// Maximum queued RX blocks waiting to be drained (1 second).
const BLOCK_QUEUE_LEN: usize = 1_000;

/// One 1 ms block of received complex baseband samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeardBlock {
    /// Sample index of this block's first sample, counted from the first received sample.
    pub first_sample: u64,
    /// Exactly [`BLOCK_SAMPLES`] complex baseband samples.
    pub samples: Vec<Iq16>,
}

/// Cumulative counters reported by [`RxThread`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RxCounts {
    /// Total 1 ms blocks assembled from the receiver.
    pub heard: u64,
    /// Number of RX overflow / sample-loss events reported by the radio.
    pub lost: u64,
    /// Number of assembled blocks dropped because the consumer queue was full.
    pub dropped: u64,
}

/// Why [`RxThread`] terminated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum RxThreadError {
    /// The underlying radio returned a fatal receive error.
    #[error(transparent)]
    Radio(#[from] RadioError),
    /// The receive thread exited cleanly on its own.
    #[error("the receive thread stopped")]
    Stopped,
    /// The receive thread panicked.
    #[error("the receive thread panicked")]
    Panicked,
}

#[derive(Default)]
struct AtomicCounts {
    heard: AtomicU64,
    lost: AtomicU64,
    dropped: AtomicU64,
}

impl AtomicCounts {
    fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Receives samples from a [`Receiver`] on a dedicated background thread.
///
/// Dropping [`RxThread`] stops the background thread and joins it.
pub struct RxThread {
    blocks: Channel<HeardBlock>,
    recycle: SyncSender<Vec<Iq16>>,
    counts: Arc<AtomicCounts>,
    /// `None` once thread termination has been reported.
    worker: Option<Worker<Result<(), RadioError>>>,
}

impl fmt::Debug for RxThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RxThread")
            .field("counts", &self.counts())
            .field("active", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl RxThread {
    /// Spawns a background receive thread reading continuously from `radio`.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if the OS thread cannot be spawned.
    pub fn spawn<R: Receiver + 'static>(radio: R) -> io::Result<Self> {
        let (heard, blocks) = sync_channel(BLOCK_QUEUE_LEN);
        let (recycle, free) = sync_channel(BLOCK_QUEUE_LEN);
        let counts = Arc::new(AtomicCounts::default());
        let counted = counts.clone();
        let worker = Worker::spawn("rx", move |stop| {
            receive_loop(radio, &heard, &free, &counted, stop)
        })?;
        Ok(Self {
            blocks,
            recycle,
            counts,
            worker: Some(worker),
        })
    }

    /// Drains all received blocks currently available without blocking.
    pub fn drain_blocks(&self) -> impl Iterator<Item = HeardBlock> + '_ {
        self.blocks.try_iter()
    }

    /// Returns a consumed block's buffer to the RX thread for reuse.
    pub fn recycle(&self, mut samples: Vec<Iq16>) {
        samples.clear();
        let _ = self.recycle.try_send(samples);
    }

    /// Returns a snapshot of cumulative receive counters.
    #[must_use]
    pub fn counts(&self) -> RxCounts {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        RxCounts {
            heard: load(&self.counts.heard),
            lost: load(&self.counts.lost),
            dropped: load(&self.counts.dropped),
        }
    }

    /// Returns why the receive thread exited, if it has terminated.
    ///
    /// Termination is reported at most once; subsequent calls return `None`.
    #[must_use]
    pub fn take_exit_error(&mut self) -> Option<RxThreadError> {
        let worker = self.worker.take_if(|w| w.is_finished())?;
        Some(match worker.join() {
            Ok(Ok(())) => RxThreadError::Stopped,
            Ok(Err(error)) => RxThreadError::Radio(error),
            Err(_) => RxThreadError::Panicked,
        })
    }
}

/// Continuously reads samples from `radio` and emits fixed-size 1 ms blocks until `stop` is set.
fn receive_loop<R: Receiver>(
    mut radio: R,
    out: &SyncSender<HeardBlock>,
    free: &Channel<Vec<Iq16>>,
    counts: &AtomicCounts,
    stop: &AtomicBool,
) -> Result<(), RadioError> {
    radio.start()?;
    let mut read_buf = vec![Iq16::ZERO; BLOCK_SAMPLES];
    let mut assembler = BlockAssembler::default();
    let mut emit = |block: HeardBlock| {
        AtomicCounts::inc(&counts.heard);
        if out.try_send(block).is_err() {
            AtomicCounts::inc(&counts.dropped);
        }
    };
    while !stop.load(Ordering::Relaxed) {
        match radio.read(&mut read_buf)? {
            RxRead::Samples { count, start_time } => {
                let samples = read_buf.get(..count).unwrap_or(&read_buf);
                assembler.push_with(
                    start_time,
                    samples,
                    || {
                        free.try_recv()
                            .unwrap_or_else(|_| Vec::with_capacity(BLOCK_SAMPLES))
                    },
                    &mut emit,
                );
            }
            RxRead::Lost => AtomicCounts::inc(&counts.lost),
            RxRead::Nothing => {}
        }
    }
    Ok(())
}

/// Reassembles arbitrarily sized RX reads into contiguous [`BLOCK_SAMPLES`] blocks.
#[derive(Default)]
struct BlockAssembler {
    /// Hardware timestamp of the very first sample received.
    origin: Option<RadioTime>,
    /// Next contiguous sample index expected.
    next_sample: u64,
    filling: Option<HeardBlock>,
}

impl BlockAssembler {
    /// Appends `samples` starting at `start_time`, emitting each completed block to `on_full`.
    /// Any partially filled block interrupted by a timestamp gap is discarded.
    #[cfg(test)]
    fn push(&mut self, start_time: RadioTime, samples: &[Iq16], on_full: impl FnMut(HeardBlock)) {
        self.push_with(
            start_time,
            samples,
            || Vec::with_capacity(BLOCK_SAMPLES),
            on_full,
        );
    }

    fn push_with(
        &mut self,
        start_time: RadioTime,
        samples: &[Iq16],
        mut alloc: impl FnMut() -> Vec<Iq16>,
        mut on_full: impl FnMut(HeardBlock),
    ) {
        let origin = *self.origin.get_or_insert(start_time);
        let elapsed_nanos =
            (i128::from(start_time.as_nanos()) - i128::from(origin.as_nanos())).max(0);
        let sample_nanos = i128::from(SAMPLE_NANOS);
        let mut first_sample =
            u64::try_from((elapsed_nanos + sample_nanos / 2) / sample_nanos).unwrap_or(u64::MAX);
        if first_sample != self.next_sample {
            self.filling = None;
        }
        self.next_sample = first_sample.saturating_add(samples.len() as u64);
        let mut rest = samples;
        while !rest.is_empty() {
            let block = self.filling.get_or_insert_with(|| {
                let mut buf = alloc();
                buf.clear();
                HeardBlock {
                    first_sample,
                    samples: buf,
                }
            });
            let room = BLOCK_SAMPLES - block.samples.len();
            let (now, later) = rest.split_at(room.min(rest.len()));
            block.samples.extend_from_slice(now);
            first_sample += now.len() as u64;
            rest = later;
            if block.samples.len() == BLOCK_SAMPLES
                && let Some(done) = self.filling.take()
            {
                on_full(done);
            }
        }
    }
}

#[cfg(test)]
mod tests;
