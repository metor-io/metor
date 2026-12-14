//! Hears a radio on a thread of its own, a block at a time.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver as Channel, SyncSender, sync_channel};

use crate::radio::{Heard, Receiver};
use crate::rf_thread::Worker;
use crate::timebase::RadioTime;
use crate::{BLOCK_SAMPLES, Iq16, SAMPLE_RATE};

/// Blocks that may wait to be taken: a second.
const BLOCKS: usize = 1_000;
/// How long (ns) a sample lasts.
const SAMPLE_NANOS: i64 = 1_000_000_000 / SAMPLE_RATE as i64;

/// A millisecond heard.
#[derive(Clone, Debug, PartialEq)]
pub struct HeardBlock {
    /// The number of its first sample, counted from the first heard.
    pub first: u64,
    pub samples: Vec<Iq16>,
}

/// What the thread has counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RxCounts {
    /// Blocks heard.
    pub heard: u64,
    /// Times the radio lost samples, as they were not read in time.
    pub lost: u64,
    /// Blocks dropped, as they were not taken in time.
    pub dropped: u64,
}

#[derive(Default)]
struct Counts {
    heard: AtomicU64,
    lost: AtomicU64,
    dropped: AtomicU64,
}

impl Counts {
    fn add(count: &AtomicU64) {
        count.fetch_add(1, Ordering::Relaxed);
    }
}

/// A radio heard on a thread of its own. Dropping it stops the radio
/// hearing, and waits for the thread.
pub struct RxThread {
    blocks: Channel<HeardBlock>,
    recycle: SyncSender<Vec<Iq16>>,
    counts: Arc<Counts>,
    /// None once its end has been reported.
    worker: Option<Worker<Result<(), String>>>,
}

impl RxThread {
    pub fn spawn<R: Receiver + 'static>(radio: R) -> io::Result<Self> {
        let (heard, blocks) = sync_channel(BLOCKS);
        let (recycle, free) = sync_channel(BLOCKS);
        let counts = Arc::new(Counts::default());
        let counted = counts.clone();
        let worker = Worker::spawn("rx", move |stop| {
            hear(radio, &heard, &free, &counted, stop)
        })?;
        Ok(Self {
            blocks,
            recycle,
            counts,
            worker: Some(worker),
        })
    }

    /// The blocks heard since the last call, in order. Never waits.
    pub fn take(&self) -> impl Iterator<Item = HeardBlock> + '_ {
        self.blocks.try_iter()
    }

    /// Returns a consumed block's buffer to the RX thread for reuse.
    pub fn recycle(&self, mut samples: Vec<Iq16>) {
        samples.clear();
        let _ = self.recycle.try_send(samples);
    }

    pub fn counts(&self) -> RxCounts {
        let count = |count: &AtomicU64| count.load(Ordering::Relaxed);
        RxCounts {
            heard: count(&self.counts.heard),
            lost: count(&self.counts.lost),
            dropped: count(&self.counts.dropped),
        }
    }

    /// Why the thread ended, if it has. Its end is reported once.
    pub fn ended(&mut self) -> Option<String> {
        let worker = self.worker.take_if(|worker| worker.is_finished())?;
        match worker.join() {
            Some(Ok(())) => Some("the receive thread stopped".into()),
            Some(Err(why)) => Some(why),
            None => Some("the receive thread panicked".into()),
        }
    }
}

/// Passes on what the radio hears until stopped.
fn hear<R: Receiver>(
    mut radio: R,
    out: &SyncSender<HeardBlock>,
    free: &Channel<Vec<Iq16>>,
    counts: &Counts,
    stop: &AtomicBool,
) -> Result<(), String> {
    radio.start().map_err(|error| error.to_string())?;
    let mut read = vec![Iq16::default(); BLOCK_SAMPLES];
    let mut blocks = Blocks::default();
    let mut pass_on = |block: HeardBlock| {
        Counts::add(&counts.heard);
        if out.try_send(block).is_err() {
            Counts::add(&counts.dropped);
        }
    };
    while !stop.load(Ordering::Relaxed) {
        match radio.read(&mut read).map_err(|error| error.to_string())? {
            Heard::Samples { count, at } => {
                let samples = read.get(..count).unwrap_or(&read);
                blocks.add_with(
                    at,
                    samples,
                    || {
                        free.try_recv()
                            .unwrap_or_else(|_| Vec::with_capacity(BLOCK_SAMPLES))
                    },
                    &mut pass_on,
                );
            }
            Heard::Lost => Counts::add(&counts.lost),
            Heard::Nothing => {}
        }
    }
    Ok(())
}

/// Gathers samples into blocks, numbered by when they were heard.
#[derive(Default)]
struct Blocks {
    /// When the first sample was heard.
    zero: Option<RadioTime>,
    /// The number of the sample expected next.
    next: u64,
    filling: Option<HeardBlock>,
}

impl Blocks {
    /// Adds samples, the first heard at `at`, and passes on each block they
    /// fill. A block left part filled by a gap is dropped.
    #[cfg(test)]
    fn add(&mut self, at: RadioTime, samples: &[Iq16], full: impl FnMut(HeardBlock)) {
        self.add_with(
            at,
            samples,
            || Vec::with_capacity(BLOCK_SAMPLES),
            full,
        );
    }

    fn add_with(
        &mut self,
        at: RadioTime,
        samples: &[Iq16],
        mut alloc: impl FnMut() -> Vec<Iq16>,
        mut full: impl FnMut(HeardBlock),
    ) {
        let zero = *self.zero.get_or_insert(at);
        let since = (at.0 - zero.0).max(0);
        let mut first = ((since + SAMPLE_NANOS / 2) / SAMPLE_NANOS) as u64;
        if first != self.next {
            self.filling = None;
        }
        self.next = first + samples.len() as u64;
        let mut rest = samples;
        while !rest.is_empty() {
            let block = self.filling.get_or_insert_with(|| {
                let mut buf = alloc();
                buf.clear();
                HeardBlock {
                    first,
                    samples: buf,
                }
            });
            let room = BLOCK_SAMPLES - block.samples.len();
            let (now, later) = rest.split_at(room.min(rest.len()));
            block.samples.extend_from_slice(now);
            first += now.len() as u64;
            rest = later;
            if block.samples.len() == BLOCK_SAMPLES {
                self.filling.take().into_iter().for_each(&mut full);
            }
        }
    }
}

#[cfg(test)]
mod tests;
