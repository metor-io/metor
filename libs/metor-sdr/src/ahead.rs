//! Schedules which IQ blocks a signal generator owes a radio to stay ahead of it.

use std::time::Duration;

use crate::sender::{NextBlock, RunId};
use crate::timebase::WallTime;
use crate::{BLOCK_NANOS, BLOCK_SAMPLES, SAMPLE_NANOS};

/// Reference point on a radio stream: sample `sample` of `run` leaves at `leaves_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mark {
    /// Active stream run identifier.
    pub run: RunId,
    /// Sample index within the run.
    pub sample: u64,
    /// Wall-clock departure time of `sample`.
    pub leaves_at: WallTime,
}

impl Mark {
    /// Returns the exact wall-clock departure time of `sample` within this run.
    ///
    /// Uses 128-bit integer nanosecond arithmetic to avoid intermediate overflow
    /// and floating-point rounding error.
    #[must_use]
    pub fn departure_time_of(&self, sample: u64) -> WallTime {
        let delta_samples = i128::from(sample) - i128::from(self.sample);
        let delta_nanos = delta_samples.saturating_mul(i128::from(SAMPLE_NANOS));
        let leaves_nanos = i128::from(self.leaves_at.as_nanos())
            .saturating_add(delta_nanos)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        WallTime::from_nanos(leaves_nanos)
    }

    /// Returns the first block starting at or after `sample` that leaves strictly after `time`.
    fn first_after(&self, sample: u64, time: WallTime) -> u64 {
        let late =
            i128::from(time.as_nanos()) - i128::from(self.departure_time_of(sample).as_nanos());
        if late < 0 {
            return sample;
        }
        let block_nanos = i128::from(BLOCK_NANOS);
        let skip_blocks = u64::try_from(late.div_euclid(block_nanos) + 1).unwrap_or(u64::MAX);
        sample.saturating_add(skip_blocks.saturating_mul(BLOCK_SAMPLES as u64))
    }
}

/// Hands out blocks of a run in order until the lookahead horizon is reached.
///
/// Blocks that would depart before `now` are skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockScheduler {
    /// Lookahead horizon in exact integer nanoseconds.
    lead_nanos: i64,
    /// Current run and first sample of the next block owed.
    next: Option<(RunId, u64)>,
}

impl BlockScheduler {
    /// Creates a scheduler targeting a lookahead window of `lead`.
    #[must_use]
    pub fn new(lead: Duration) -> Self {
        let lead_nanos = i64::try_from(lead.as_nanos()).unwrap_or(i64::MAX);
        Self {
            lead_nanos,
            next: None,
        }
    }

    /// Returns the next block to synthesize, or `None` once the lookahead horizon is filled.
    #[must_use]
    pub fn next_block(&mut self, mark: Mark, now: WallTime) -> Option<NextBlock> {
        let owed = match self.next {
            Some((run, first)) if run == mark.run && first >= mark.sample => first,
            _ => mark.sample,
        };
        let first_sample = mark.first_after(owed, now);
        let leaves_at = mark.departure_time_of(first_sample);
        if i128::from(leaves_at.as_nanos())
            >= i128::from(now.as_nanos()) + i128::from(self.lead_nanos)
        {
            return None;
        }
        self.next = Some((mark.run, first_sample + BLOCK_SAMPLES as u64));
        Some(NextBlock {
            run: mark.run,
            first_sample,
            leaves_at: Some(leaves_at),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;
    const BLOCK: u64 = BLOCK_SAMPLES as u64;

    fn mark(run: u64, sample: u64, leaves_ms: i64) -> Mark {
        Mark {
            run: RunId::new(run).unwrap(),
            sample,
            leaves_at: WallTime::from_nanos(leaves_ms * MS),
        }
    }

    /// The block indices due now.
    fn due(scheduler: &mut BlockScheduler, mark: Mark, now_ms: i64) -> Vec<u64> {
        std::iter::from_fn(|| scheduler.next_block(mark, WallTime::from_nanos(now_ms * MS)))
            .map(|next| next.first_sample / BLOCK)
            .collect()
    }

    #[test]
    fn test_it_stays_a_lead_ahead() {
        let mut scheduler = BlockScheduler::new(Duration::from_millis(40));
        let mark = mark(1, 0, 100);
        assert_eq!(due(&mut scheduler, mark, 50), [] as [u64; 0]);
        assert_eq!(due(&mut scheduler, mark, 62), [0, 1]);
        assert_eq!(due(&mut scheduler, mark, 72), (2..12).collect::<Vec<_>>());
        assert_eq!(due(&mut scheduler, mark, 72), [] as [u64; 0]);
    }

    #[test]
    fn test_each_block_says_when_it_leaves() {
        let mut scheduler = BlockScheduler::new(Duration::from_millis(40));
        let mark = mark(3, 8 * BLOCK, 1_000);
        let next = scheduler
            .next_block(mark, WallTime::from_nanos(970 * MS))
            .unwrap();
        assert_eq!((next.run.get(), next.first_sample), (3, 8 * BLOCK));
        assert_eq!(next.leaves_at, Some(WallTime::from_nanos(1_000 * MS)));
        let next = scheduler
            .next_block(mark, WallTime::from_nanos(970 * MS))
            .unwrap();
        assert_eq!(next.leaves_at, Some(WallTime::from_nanos(1_001 * MS)));
    }

    #[test]
    fn test_a_new_run_starts_from_its_mark() {
        let mut scheduler = BlockScheduler::new(Duration::from_millis(40));
        due(&mut scheduler, mark(1, 0, 100), 90);
        assert_eq!(due(&mut scheduler, mark(2, 0, 200), 165), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn test_blocks_too_late_to_send_are_skipped() {
        let mut scheduler = BlockScheduler::new(Duration::from_millis(40));
        let mark = mark(1, 0, 100);
        assert_eq!(due(&mut scheduler, mark, 61), [0]);
        assert_eq!(due(&mut scheduler, mark, 103), (4..43).collect::<Vec<_>>());
        let mark = self::mark(1, 100 * BLOCK, 200);
        assert_eq!(due(&mut scheduler, mark, 103), [] as [u64; 0]);
        assert_eq!(
            due(&mut scheduler, mark, 210),
            (111..150).collect::<Vec<_>>()
        );
    }
}
