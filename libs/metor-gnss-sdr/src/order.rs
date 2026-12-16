//! Keeps GNSS-SDR's samples in order, with zeros for those missing, so that
//! its time stays right.

use metor_sdr::SAMPLE_RATE;

/// The most missing samples sent as zeros: a second. Past that it is started
/// again.
const MOST_ZEROS: u64 = SAMPLE_RATE as u64;

/// What to do with a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send it, after this many zeros.
    Send { zeros: u64 },
    /// Drop it, as its samples were sent.
    Drop,
    /// Start GNSS-SDR again, as the stream is not the one it was given.
    Restart,
}

/// Where the stream sent to GNSS-SDR is.
#[derive(Default)]
pub struct Order {
    /// The run, and the sample due next.
    next: Option<(u64, u64)>,
}

impl Order {
    pub fn step(&mut self, run: u64, first: u64, samples: u64) -> Step {
        let Some(end) = first.checked_add(samples) else {
            return Step::Restart;
        };
        let step = match self.next {
            None => Step::Send { zeros: 0 },
            Some((was, _)) if was != run => Step::Restart,
            Some((_, next)) if first < next => Step::Drop,
            Some((_, next)) if first - next > MOST_ZEROS => Step::Restart,
            Some((_, next)) => Step::Send {
                zeros: first - next,
            },
        };
        if let Step::Send { .. } = step {
            self.next = Some((run, end));
        }
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: u64 = 4_000;

    #[test]
    fn test_blocks_in_order_are_sent() {
        let mut order = Order::default();
        assert_eq!(order.step(1, 8_000, BLOCK), Step::Send { zeros: 0 });
        assert_eq!(order.step(1, 12_000, BLOCK), Step::Send { zeros: 0 });
    }

    #[test]
    fn test_missing_samples_are_sent_as_zeros() {
        let mut order = Order::default();
        order.step(1, 0, BLOCK);
        let zeros = 3 * BLOCK;
        assert_eq!(order.step(1, 4 * BLOCK, BLOCK), Step::Send { zeros });
        assert_eq!(order.step(1, 5 * BLOCK, BLOCK), Step::Send { zeros: 0 });
    }

    #[test]
    fn test_samples_already_sent_are_dropped() {
        let mut order = Order::default();
        order.step(1, 0, BLOCK);
        order.step(1, BLOCK, BLOCK);
        assert_eq!(order.step(1, 0, BLOCK), Step::Drop);
        assert_eq!(order.step(1, BLOCK / 2, BLOCK), Step::Drop);
        assert_eq!(order.step(1, 2 * BLOCK, BLOCK), Step::Send { zeros: 0 });
    }

    #[test]
    fn test_a_long_gap_or_a_new_run_restarts() {
        let mut order = Order::default();
        order.step(1, 0, BLOCK);
        assert_eq!(order.step(1, BLOCK + MOST_ZEROS + 1, BLOCK), Step::Restart);
        assert_eq!(order.step(2, BLOCK, BLOCK), Step::Restart);
        let zeros = MOST_ZEROS;
        assert_eq!(order.step(1, BLOCK + zeros, BLOCK), Step::Send { zeros });
    }
}
