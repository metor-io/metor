//! A GPS L1 C/A signal simulator. `DESIGN.md` describes the whole system.

pub mod antenna;
pub mod atmosphere;
pub mod broadcast;
pub mod ca_code;
mod channel;
pub mod consts;
pub mod engine;
pub mod ephemeris;
pub mod faults;
pub mod geodesy;
pub mod iq;
pub mod lnav;
mod noise;
pub mod observe;
mod prn;
#[cfg(test)]
mod reference;
pub mod rinex;
mod synthetic;
pub mod timebase;
pub mod vehicle;

pub use antenna::{Antenna, GainPattern};
pub use broadcast::Broadcast;
pub use channel::SatelliteView;
pub use engine::{Engine, EngineConfig, EngineError};
pub use ephemeris::Ephemeris;
pub use faults::{Faults, SatelliteFault};
pub use hifitime::Epoch;
pub use iq::Iq16;
pub use prn::{InvalidPrn, Prn};
pub use vehicle::{Motion, VehicleState};

/// A 3-vector of `f64`.
pub type V3 = nox::Vector<f64, 3, nox::ArrayRepr>;

/// A rotation.
pub type Quat = nox::Quaternion<f64, nox::ArrayRepr>;
