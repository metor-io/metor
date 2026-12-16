//! Which blocks a maker owes a radio, to stay ahead of it.

use crate::sender::Next;
use crate::timebase::WallTime;
use crate::{BLOCK_SAMPLES, SAMPLE_RATE};

/// How long (ns) a sample lasts.
const SAMPLE_NANOS: i64 = 1_000_000_000 / SAMPLE_RATE as i64;
const _: () = assert!(SAMPLE_NANOS * SAMPLE_RATE as i64 == 1_000_000_000);

/// Where a radio's stream is: this sample of this run leaves at this time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// Counted from 1.
    pub run: u64,
    pub sample: u64,
    pub leaves: WallTime,
}

impl Mark {
    /// When a sample of the run leaves.
    pub fn leaves(&self, sample: u64) -> WallTime {
        let after = sample.wrapping_sub(self.sample) as i64;
        WallTime(self.leaves.0 + after * SAMPLE_NANOS)
    }

    /// The first block from `sample` on that leaves after `time`.
    fn first_after(&self, sample: u64, time: WallTime) -> u64 {
        let late = time.0 - self.leaves(sample).0;
        if late < 0 {
            return sample;
        }
        let block = BLOCK_SAMPLES as i64 * SAMPLE_NANOS;
        sample + (late.div_euclid(block) as u64 + 1) * BLOCK_SAMPLES as u64
    }
}

/// Hands out the blocks of a run in order, until the last leaves a lead
/// from now. Blocks that would leave before they could be sent are skipped.
#[derive(Clone, Copy, Debug)]
pub struct Ahead {
    /// How far ahead (ns) to be.
    lead: i64,
    /// The run, and the first sample of the block owed next.
    next: Option<(u64, u64)>,
}

impl Ahead {
    pub fn new(lead: i64) -> Self {
        Self { lead, next: None }
    }

    /// The next block to make, if one is due.
    pub fn next(&mut self, mark: &Mark, now: WallTime) -> Option<Next> {
        if mark.run == 0 {
            return None;
        }
        let owed = match self.next {
            Some((run, first)) if run == mark.run && first >= mark.sample => first,
            _ => mark.sample,
        };
        let first = mark.first_after(owed, now);
        let leaves = mark.leaves(first);
        if leaves.0 >= now.0 + self.lead {
            return None;
        }
        self.next = Some((mark.run, first + BLOCK_SAMPLES as u64));
        Some(Next {
            run: mark.run,
            first,
            leaves: Some(leaves),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;
    const BLOCK: u64 = BLOCK_SAMPLES as u64;

    fn mark(run: u64, sample: u64, leaves: i64) -> Mark {
        Mark {
            run,
            sample,
            leaves: WallTime(leaves * MS),
        }
    }

    /// The first samples of the blocks due now.
    fn due(ahead: &mut Ahead, mark: &Mark, now: i64) -> Vec<u64> {
        std::iter::from_fn(|| ahead.next(mark, WallTime(now * MS)))
            .map(|next| next.first / BLOCK)
            .collect()
    }

    #[test]
    fn test_it_stays_a_lead_ahead() {
        let mut ahead = Ahead::new(40 * MS);
        let mark = mark(1, 0, 100);
        assert_eq!(due(&mut ahead, &mark, 50), [] as [u64; 0]);
        assert_eq!(due(&mut ahead, &mark, 62), [0, 1]);
        assert_eq!(due(&mut ahead, &mark, 72), (2..12).collect::<Vec<_>>());
        assert_eq!(due(&mut ahead, &mark, 72), [] as [u64; 0]);
    }

    #[test]
    fn test_each_block_says_when_it_leaves() {
        let mut ahead = Ahead::new(40 * MS);
        let mark = mark(3, 8 * BLOCK, 1_000);
        let next = ahead.next(&mark, WallTime(970 * MS)).unwrap();
        assert_eq!((next.run, next.first), (3, 8 * BLOCK));
        assert_eq!(next.leaves, Some(WallTime(1_000 * MS)));
        let next = ahead.next(&mark, WallTime(970 * MS)).unwrap();
        assert_eq!(next.leaves, Some(WallTime(1_001 * MS)));
    }

    #[test]
    fn test_a_new_run_starts_from_its_mark() {
        let mut ahead = Ahead::new(40 * MS);
        due(&mut ahead, &mark(1, 0, 100), 90);
        assert_eq!(due(&mut ahead, &mark(2, 0, 200), 165), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn test_blocks_too_late_to_send_are_skipped() {
        let mut ahead = Ahead::new(40 * MS);
        let mark = mark(1, 0, 100);
        assert_eq!(due(&mut ahead, &mark, 61), [0]);
        assert_eq!(due(&mut ahead, &mark, 103), (4..43).collect::<Vec<_>>());
        let mark = self::mark(1, 100 * BLOCK, 200);
        assert_eq!(due(&mut ahead, &mark, 103), [] as [u64; 0]);
        assert_eq!(due(&mut ahead, &mark, 210), (111..150).collect::<Vec<_>>());
    }

    #[test]
    fn test_no_run_owes_nothing() {
        let mut ahead = Ahead::new(40 * MS);
        assert_eq!(due(&mut ahead, &mark(0, 0, 100), 100), [] as [u64; 0]);
    }
}
