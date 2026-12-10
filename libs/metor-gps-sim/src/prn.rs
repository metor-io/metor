use std::fmt;

/// A GPS satellite's number, from 1 to 32.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Prn(u8);

/// A number that names no GPS satellite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("PRN {0} is not from 1 to 32")]
pub struct InvalidPrn(pub u8);

impl Prn {
    pub const COUNT: usize = 32;

    pub fn new(prn: u8) -> Result<Self, InvalidPrn> {
        match prn {
            1..=32 => Ok(Self(prn)),
            _ => Err(InvalidPrn(prn)),
        }
    }

    pub fn get(self) -> u8 {
        self.0
    }

    /// The satellite's place in a table ordered by PRN.
    pub fn index(self) -> usize {
        usize::from(self.0) - 1
    }

    pub fn all() -> impl Iterator<Item = Self> {
        (1..=32).map(Self)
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
        assert_eq!(Prn::new(0), Err(InvalidPrn(0)));
        assert_eq!(Prn::new(33), Err(InvalidPrn(33)));
    }

    #[test]
    fn test_all_covers_the_table() {
        let indices: Vec<usize> = Prn::all().map(Prn::index).collect();
        assert_eq!(indices, (0..Prn::COUNT).collect::<Vec<_>>());
    }
}
