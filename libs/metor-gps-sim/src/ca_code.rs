//! GPS L1 C/A Gold code generation from IS-GPS-200 section 3.3.2.3.

use crate::Prn;

/// Number of chips in one 1 ms C/A code period.
pub const CA_CODE_CHIPS: usize = 1023;

/// G2 register tap stages (1-based) for each GPS PRN.
const G2_TAPS: [(u32, u32); Prn::COUNT] = [
    (2, 6),
    (3, 7),
    (4, 8),
    (5, 9),
    (1, 9),
    (2, 10),
    (1, 8),
    (2, 9),
    (3, 10),
    (2, 3),
    (3, 4),
    (5, 6),
    (6, 7),
    (7, 8),
    (8, 9),
    (9, 10),
    (1, 4),
    (2, 5),
    (3, 6),
    (4, 7),
    (5, 8),
    (6, 9),
    (1, 3),
    (4, 6),
    (5, 7),
    (6, 8),
    (7, 9),
    (8, 10),
    (1, 6),
    (2, 7),
    (3, 8),
    (4, 9),
];

const G1_FEEDBACK: u32 = stage_mask(&[3, 10]);
const G2_FEEDBACK: u32 = stage_mask(&[2, 3, 6, 8, 9, 10]);

impl Prn {
    /// Generates one 1023-chip period of this satellite's L1 C/A Gold code as `0`/`1` values.
    #[must_use]
    pub fn ca_code(self) -> [u8; CA_CODE_CHIPS] {
        let (a, b) = G2_TAPS[self.index()];
        let output = stage_mask(&[a, b]);
        let (mut g1, mut g2) = (ALL_ONES, ALL_ONES);
        std::array::from_fn(|_| {
            let chip = parity(g1 & stage_mask(&[10])) ^ parity(g2 & output);
            g1 = shift_register(g1, G1_FEEDBACK);
            g2 = shift_register(g2, G2_FEEDBACK);
            chip
        })
    }
}

/// A 10-stage shift register initialized to all ones. Stage `n` is bit `n - 1`.
const ALL_ONES: u32 = (1 << 10) - 1;

/// Returns the bitmask corresponding to 1-based register stages.
const fn stage_mask(stages: &[u32]) -> u32 {
    let mut mask = 0;
    let mut i = 0;
    while i < stages.len() {
        mask |= 1 << (stages[i] - 1);
        i += 1;
    }
    mask
}

/// Shifts every stage up by one and feeds the parity of `feedback` into stage 1.
fn shift_register(register: u32, feedback: u32) -> u32 {
    ((register << 1) | u32::from(parity(register & feedback))) & ALL_ONES
}

fn parity(bits: u32) -> u8 {
    (bits.count_ones() & 1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first 10 chips of each code, from IS-GPS-200 table 3-Ia.
    const FIRST_CHIPS: [u32; Prn::COUNT] = [
        0o1440, 0o1620, 0o1710, 0o1744, 0o1133, 0o1455, 0o1131, 0o1454, 0o1626, 0o1504, 0o1642,
        0o1750, 0o1764, 0o1772, 0o1775, 0o1776, 0o1156, 0o1467, 0o1633, 0o1715, 0o1746, 0o1763,
        0o1063, 0o1706, 0o1743, 0o1761, 0o1770, 0o1774, 0o1127, 0o1453, 0o1625, 0o1712,
    ];

    fn signs(prn: Prn) -> [i32; CA_CODE_CHIPS] {
        prn.ca_code().map(|chip| 1 - 2 * i32::from(chip))
    }

    /// The circular correlation of `a` with `b` delayed by `lag` chips.
    fn correlation(a: &[i32; CA_CODE_CHIPS], b: &[i32; CA_CODE_CHIPS], lag: usize) -> i32 {
        (0..CA_CODE_CHIPS)
            .map(|i| a[(i + lag) % CA_CODE_CHIPS] * b[i])
            .sum()
    }

    #[test]
    fn test_first_chips_match_the_spec() {
        for prn in Prn::all() {
            let first = prn.ca_code()[..10]
                .iter()
                .fold(0, |bits, &chip| bits << 1 | u32::from(chip));
            assert_eq!(first, FIRST_CHIPS[prn.index()], "{prn}");
        }
    }

    #[test]
    fn test_codes_are_balanced() {
        for prn in Prn::all() {
            let ones = prn.ca_code().iter().filter(|&&chip| chip == 1).count();
            assert_eq!(ones, 512, "{prn}");
        }
    }

    #[test]
    fn test_autocorrelation_peaks_only_at_zero_lag() {
        for prn in Prn::all() {
            let code = signs(prn);
            assert_eq!(correlation(&code, &code, 0), CA_CODE_CHIPS as i32, "{prn}");
            for lag in 1..CA_CODE_CHIPS {
                let value = correlation(&code, &code, lag);
                assert!([-65, -1, 63].contains(&value), "{prn} at {lag}: {value}");
            }
        }
    }

    #[test]
    fn test_neighboring_codes_do_not_correlate() {
        let codes: Vec<_> = Prn::all().map(signs).collect();
        for pair in codes.windows(2) {
            for lag in 0..CA_CODE_CHIPS {
                let value = correlation(&pair[0], &pair[1], lag);
                assert!([-65, -1, 63].contains(&value), "{value}");
            }
        }
    }
}
