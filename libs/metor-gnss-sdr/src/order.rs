//! Keeps GNSS-SDR's samples in order, inserting zero samples for short gaps so
//! that receiver sample time stays aligned.

use metor_sdr::SAMPLE_RATE_HZ;

/// Maximum number of missing samples padded with zeros (1 second). Larger gaps
/// trigger a receiver restart.
const MAX_ZERO_FILL_SAMPLES: u64 = SAMPLE_RATE_HZ as u64;

/// Action to take for an incoming IQ sample block.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockAction {
    /// Forward the block after writing `zero_samples` zero-valued samples.
    Send { zero_samples: u64 },
    /// Drop the block because its samples have already been sent.
    Drop,
    /// Restart GNSS-SDR because the stream restarted or gapped too far.
    ///
    /// Returning `Restart` leaves the cursor unchanged; the caller is expected
    /// to create a fresh [`StreamOrder`] for the restarted process.
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StreamCursor {
    run_id: u64,
    next_sample: u64,
}

/// Tracks stream continuity across incoming IQ blocks for a single GNSS-SDR
/// process lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StreamOrder {
    cursor: Option<StreamCursor>,
}

impl StreamOrder {
    /// Creates an empty stream tracker awaiting the first block.
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self { cursor: None }
    }

    /// Evaluates the next block starting at `first_sample` with `sample_count`
    /// samples from `run_id`, updating the cursor when [`BlockAction::Send`] is
    /// returned.
    pub(crate) fn next_action(
        &mut self,
        run_id: u64,
        first_sample: u64,
        sample_count: u64,
    ) -> BlockAction {
        let Some(end_sample) = first_sample.checked_add(sample_count) else {
            return BlockAction::Restart;
        };
        let action = match self.cursor {
            None => BlockAction::Send { zero_samples: 0 },
            Some(cursor) if cursor.run_id != run_id => BlockAction::Restart,
            Some(cursor) => match first_sample.checked_sub(cursor.next_sample) {
                None => BlockAction::Drop,
                Some(gap) if gap > MAX_ZERO_FILL_SAMPLES => BlockAction::Restart,
                Some(zero_samples) => BlockAction::Send { zero_samples },
            },
        };
        if let BlockAction::Send { .. } = action {
            self.cursor = Some(StreamCursor {
                run_id,
                next_sample: end_sample,
            });
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: u64 = 4_000;

    #[test]
    fn test_blocks_in_order_are_sent() {
        let mut order = StreamOrder::new();
        assert_eq!(
            order.next_action(1, 8_000, BLOCK),
            BlockAction::Send { zero_samples: 0 }
        );
        assert_eq!(
            order.next_action(1, 12_000, BLOCK),
            BlockAction::Send { zero_samples: 0 }
        );
    }

    #[test]
    fn test_missing_samples_are_sent_as_zeros() {
        let mut order = StreamOrder::new();
        let _ = order.next_action(1, 0, BLOCK);
        let zero_samples = 3 * BLOCK;
        assert_eq!(
            order.next_action(1, 4 * BLOCK, BLOCK),
            BlockAction::Send { zero_samples }
        );
        assert_eq!(
            order.next_action(1, 5 * BLOCK, BLOCK),
            BlockAction::Send { zero_samples: 0 }
        );
    }

    #[test]
    fn test_samples_already_sent_are_dropped() {
        let mut order = StreamOrder::new();
        let _ = order.next_action(1, 0, BLOCK);
        let _ = order.next_action(1, BLOCK, BLOCK);
        assert_eq!(order.next_action(1, 0, BLOCK), BlockAction::Drop);
        assert_eq!(order.next_action(1, BLOCK / 2, BLOCK), BlockAction::Drop);
        assert_eq!(
            order.next_action(1, 2 * BLOCK, BLOCK),
            BlockAction::Send { zero_samples: 0 }
        );
    }

    #[test]
    fn test_a_long_gap_or_a_new_run_restarts() {
        let mut order = StreamOrder::new();
        let _ = order.next_action(1, 0, BLOCK);
        assert_eq!(
            order.next_action(1, BLOCK + MAX_ZERO_FILL_SAMPLES + 1, BLOCK),
            BlockAction::Restart
        );
        assert_eq!(order.next_action(2, BLOCK, BLOCK), BlockAction::Restart);
        let zero_samples = MAX_ZERO_FILL_SAMPLES;
        assert_eq!(
            order.next_action(1, BLOCK + zero_samples, BLOCK),
            BlockAction::Send { zero_samples }
        );
    }
}
