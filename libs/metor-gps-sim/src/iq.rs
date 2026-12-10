//! Samples, and files of them.

use std::io::{self, Write};

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// One sample of the signal around its carrier.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct Iq16 {
    pub i: i16,
    pub q: i16,
}

/// Writes samples as interleaved 16-bit integers, in the machine's byte order.
pub fn write_iq(out: &mut impl Write, iq: &[Iq16]) -> io::Result<()> {
    out.write_all(iq.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_samples_interleave() {
        let mut out = Vec::new();
        write_iq(&mut out, &[Iq16 { i: 1, q: -2 }, Iq16 { i: 3, q: 4 }]).unwrap();
        let expected: Vec<u8> = [1i16, -2, 3, 4]
            .iter()
            .flat_map(|n| n.to_ne_bytes())
            .collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn test_a_full_writer_is_an_error() {
        let mut small = [0u8; 6];
        assert!(write_iq(&mut &mut small[..], &[Iq16::default(); 2]).is_err());
    }
}
