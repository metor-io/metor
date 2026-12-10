//! A GPS L1 C/A signal simulator. `DESIGN.md` describes the whole system.

pub mod ca_code;
pub mod consts;
mod prn;

pub use prn::{InvalidPrn, Prn};
