//! Deterministic white Gaussian thermal noise generator for I and Q channels.

use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use rand_distr::StandardNormal;

/// Standard deviation on each of I and Q, in 16-bit sample units.
pub(crate) const DEVIATION: f32 = 2_000.0;

#[derive(Debug)]
pub(crate) struct Noise(SmallRng);

impl Noise {
    /// Creates a deterministic Gaussian noise generator seeded with `seed`.
    pub(crate) fn new(seed: u64) -> Self {
        Self(SmallRng::seed_from_u64(seed))
    }

    pub(crate) fn fill(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = DEVIATION * self.0.sample::<f32, _>(StandardNormal);
        }
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;

    fn noise(seed: u64) -> Vec<f32> {
        let mut samples = vec![0.0; 200_000];
        Noise::new(seed).fill(&mut samples);
        samples
    }

    #[test]
    fn test_noise_is_gaussian_and_white() {
        let samples: Vec<f64> = noise(1).iter().map(|s| f64::from(s / DEVIATION)).collect();
        let mean = |values: &mut dyn Iterator<Item = f64>| values.sum::<f64>() / 200_000.0;
        assert_abs_diff_eq!(mean(&mut samples.iter().copied()), 0.0, epsilon = 0.01);
        assert_abs_diff_eq!(
            mean(&mut samples.iter().map(|s| s * s)),
            1.0,
            epsilon = 0.02
        );
        assert_abs_diff_eq!(
            mean(&mut samples.iter().map(|s| s.powi(4))),
            3.0,
            epsilon = 0.1
        );
        for lag in 1..5 {
            let mut products = samples.windows(lag + 1).map(|w| w[0] * w[lag]);
            assert_abs_diff_eq!(mean(&mut products), 0.0, epsilon = 0.01);
        }
    }

    #[test]
    fn test_a_seed_repeats() {
        assert!(noise(1) == noise(1));
        assert!(noise(1) != noise(2));
    }
}
