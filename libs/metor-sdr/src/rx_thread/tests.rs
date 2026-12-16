use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::BLOCK_NANOS;
use crate::fake::Script;
use crate::radio::RadioError;

const BLOCK: u64 = BLOCK_SAMPLES as u64;

fn gather(reads: &[(i64, usize)]) -> Vec<HeardBlock> {
    let mut blocks = Blocks::default();
    let mut full = Vec::new();
    for (read, &(at, count)) in reads.iter().enumerate() {
        let samples = vec![Script::sample(read as i16); count];
        blocks.add(RadioTime(at), &samples, |block| full.push(block));
    }
    full
}

fn firsts(blocks: &[HeardBlock]) -> Vec<u64> {
    blocks.iter().map(|block| block.first).collect()
}

/// Waits for the thread to have counted something.
fn until(thread: &RxThread, done: impl Fn(RxCounts) -> bool) -> RxCounts {
    let start = Instant::now();
    while !done(thread.counts()) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            thread.counts()
        );
        thread::sleep(Duration::from_millis(1));
    }
    thread.counts()
}

#[test]
fn test_reads_of_any_size_make_whole_blocks() {
    let third = BLOCK_SAMPLES / 3;
    let at = |samples: usize| 1_000 + samples as i64 * SAMPLE_NANOS;
    let reads = [
        (at(0), third),
        (at(third), BLOCK_SAMPLES),
        (at(third + BLOCK_SAMPLES), BLOCK_SAMPLES),
    ];
    let blocks = gather(&reads);
    assert_eq!(firsts(&blocks), [0, BLOCK]);
    assert!(
        blocks
            .iter()
            .all(|block| block.samples.len() == BLOCK_SAMPLES)
    );
    assert_eq!(blocks[0].samples[third - 1], Script::sample(0));
    assert_eq!(blocks[0].samples[third], Script::sample(1));
}

#[test]
fn test_a_gap_drops_the_block_it_cuts() {
    let half = BLOCK_SAMPLES / 2;
    let after_gap = 5 * BLOCK_NANOS;
    let reads = [
        (0, BLOCK_SAMPLES),
        (BLOCK_NANOS, half),
        (after_gap, 2 * BLOCK_SAMPLES),
    ];
    assert_eq!(firsts(&gather(&reads)), [0, 5 * BLOCK, 6 * BLOCK]);
}

#[test]
fn test_samples_are_numbered_to_the_nearest() {
    let early = BLOCK_NANOS - SAMPLE_NANOS / 3;
    let reads = [(0, BLOCK_SAMPLES), (early, BLOCK_SAMPLES)];
    assert_eq!(firsts(&gather(&reads)), [0, BLOCK]);
}

#[test]
fn test_the_thread_passes_on_blocks_in_order() {
    let thread = RxThread::spawn(Script::blocks(20)).unwrap();
    until(&thread, |counts| counts.heard == 20);
    let blocks: Vec<_> = thread.take().collect();
    let expected: Vec<_> = (0..20).map(|block| block * BLOCK).collect();
    assert_eq!(firsts(&blocks), expected);
    assert_eq!(blocks[7].samples[0], Script::sample(7));
    assert_eq!(thread.counts().dropped, 0);
}

#[test]
fn test_blocks_not_taken_are_dropped_and_counted() {
    let thread = RxThread::spawn(Script::blocks(BLOCKS + 5)).unwrap();
    let counts = until(&thread, |counts| counts.heard == BLOCKS as u64 + 5);
    assert_eq!(counts.dropped, 5);
    assert_eq!(thread.take().count(), BLOCKS);
}

#[test]
fn test_lost_samples_are_counted() {
    let mut radio = Script::blocks(2);
    radio.reads.insert(1, Ok(Heard::Lost));
    let thread = RxThread::spawn(radio).unwrap();
    let counts = until(&thread, |counts| counts.heard == 2);
    assert_eq!(counts.lost, 1);
}

#[test]
fn test_a_failed_radio_ends_the_thread_once() {
    let mut radio = Script::blocks(1);
    radio.reads.push_back(Err(RadioError::Driver(3)));
    let mut thread = RxThread::spawn(radio).unwrap();
    let start = Instant::now();
    let ended = loop {
        if let Some(why) = thread.ended() {
            break why;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1));
    };
    assert!(ended.contains("error 3"), "{ended}");
    assert_eq!(thread.ended(), None);
    assert_eq!(thread.take().count(), 1);
}
