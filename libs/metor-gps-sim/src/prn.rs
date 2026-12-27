//! GPS satellite PRN identifiers (`1..=32`).

use std::fmt;

/// A GPS satellite's Pseudo-Random Noise (PRN) number, from 1 to 32.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Prn(u8);

/// Error returned when a satellite number falls outside the GPS PRN range `1..=32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("PRN {0} is not from 1 to 32")]
pub struct InvalidPrn(pub u8);

impl Prn {
    /// Total number of GPS PRN codes (1 through 32).
    pub const COUNT: usize = 32;

    /// Validates and constructs a [`Prn`] in `1..=32`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidPrn`] if `prn` is `0` or greater than `32`.
    pub const fn new(prn: u8) -> Result<Self, InvalidPrn> {
        match prn {
            1..=32 => Ok(Self(prn)),
            _ => Err(InvalidPrn(prn)),
        }
    }

    /// Returns the 1-based PRN number (`1..=32`).
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// Returns the 0-based table index (`0..32`) for this satellite.
    #[must_use]
    pub const fn index(self) -> usize {
        (self.0 - 1) as usize
    }

    /// Iterates over all 32 GPS PRNs in ascending order.
    pub fn all() -> impl ExactSizeIterator<Item = Self> + DoubleEndedIterator {
        (1..=32).map(Self)
    }
}

impl From<Prn> for u8 {
    fn from(prn: Prn) -> Self {
        prn.0
    }
}

impl TryFrom<u8> for Prn {
    type Error = InvalidPrn;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for Prn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "G{:02}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_prn_range() {
        assert_eq!(Prn::new(1).map(Prn::get), Ok(1));
        assert_eq!(Prn::new(32).map(Prn::get), Ok(32));
        assert_eq!(Prn::try_from(1).map(u8::from), Ok(1));
        assert_eq!(Prn::new(0), Err(InvalidPrn(0)));
        assert_eq!(Prn::new(33), Err(InvalidPrn(33)));
    }

    #[test]
    fn test_all_covers_the_table() {
        let indices: Vec<usize> = Prn::all().map(Prn::index).collect();
        assert_eq!(indices, (0..Prn::COUNT).collect::<Vec<_>>());
    }
}
