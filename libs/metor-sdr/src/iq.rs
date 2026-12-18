//! Complex baseband IQ samples and power/serialization helpers.

use std::io::{self, Write};

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// One complex baseband sample around the carrier, as signed 16-bit I and Q.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct Iq16 {
    /// In-phase component.
    pub i: i16,
    /// Quadrature component.
    pub q: i16,
}

impl Iq16 {
    /// A zero-amplitude sample (`i = 0, q = 0`).
    pub const ZERO: Self = Self { i: 0, q: 0 };

    /// Creates a complex baseband sample from in-phase (`i`) and quadrature (`q`) components.
    #[must_use]
    pub const fn new(i: i16, q: i16) -> Self {
        Self { i, q }
    }

    /// Writes `samples` as interleaved `i16` I/Q pairs in native byte order.
    ///
    /// # Errors
    ///
    /// Propagates any [`io::Error`] returned by `writer`.
    pub fn write_slice_ne(samples: &[Self], mut writer: impl Write) -> io::Result<()> {
        writer.write_all(samples.as_bytes())
    }

    /// Returns the mean power of `samples` relative to full scale, in dBFS.
    ///
    /// Returns `-inf` for an empty slice or all-zero samples.
    #[must_use]
    pub fn mean_power_dbfs(samples: &[Self]) -> f64 {
        let sum: f64 = samples
            .iter()
            .map(|s| f64::from(s.i).powi(2) + f64::from(s.q).powi(2))
            .sum();
        let mean = sum / samples.len().max(1) as f64;
        10.0 * (mean / 32_768f64.powi(2)).log10()
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;

    #[test]
    fn test_samples_interleave() {
        let mut out = Vec::new();
        Iq16::write_slice_ne(&[Iq16::new(1, -2), Iq16::new(3, 4)], &mut out).unwrap();
        let expected: Vec<u8> = [1i16, -2, 3, 4]
            .iter()
            .flat_map(|n| n.to_ne_bytes())
            .collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn test_a_full_writer_is_an_error() {
        let mut small = [0u8; 6];
        assert!(Iq16::write_slice_ne(&[Iq16::ZERO; 2], &mut small[..]).is_err());
    }

    #[test]
    fn test_power_is_measured_against_full_scale() {
        let full = [Iq16::new(32_767, 0); 4];
        assert_abs_diff_eq!(Iq16::mean_power_dbfs(&full), 0.0, epsilon = 0.01);
        let tenth = [Iq16::new(3_277, 0); 4];
        assert_abs_diff_eq!(Iq16::mean_power_dbfs(&tenth), -20.0, epsilon = 0.01);
        assert_eq!(Iq16::mean_power_dbfs(&[Iq16::ZERO; 4]), f64::NEG_INFINITY);
        assert_eq!(Iq16::mean_power_dbfs(&[]), f64::NEG_INFINITY);
    }
}
