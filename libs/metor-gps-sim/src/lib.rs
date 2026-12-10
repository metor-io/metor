//! A GPS L1 C/A signal simulator. `DESIGN.md` describes the whole system.

pub mod atmosphere;
pub mod broadcast;
pub mod ca_code;
pub mod consts;
pub mod ephemeris;
pub mod geodesy;
pub mod lnav;
pub mod observe;
mod prn;
#[cfg(test)]
mod reference;
pub mod rinex;

pub use broadcast::Broadcast;
pub use ephemeris::Ephemeris;
pub use hifitime::Epoch;
pub use prn::{InvalidPrn, Prn};

/// A 3-vector of `f64`.
pub type V3 = nox::Vector<f64, 3, nox::ArrayRepr>;
