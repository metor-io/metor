//! Pure-Rust GPS L1 C/A baseband signal simulator.
//!
//! Core entry points:
//! - [`Broadcast`] — parse RINEX 2/3 ephemerides ([`Broadcast::from_rinex`]) or generate a
//!   synthetic 24-satellite constellation ([`Broadcast::synthetic`]).
//! - [`Engine`] and [`EngineConfig`] — step the whole-sky signal 1 ms at a time with zero
//!   hot-path allocations.
//! - [`Signal`] — pair an [`Engine`] with extrapolated vehicle [`Motion`] for real-time radio
//!   transmission.
//! - [`Antenna`], [`GainPattern`], [`Faults`], [`Geodetic`], [`LookAngles`], and [`Prn`].

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links
)]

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
pub mod lnav;
mod noise;
pub mod observe;
mod prn;
#[cfg(test)]
mod reference;
pub mod rinex;
pub mod signal;
mod synthetic;
pub mod vehicle;

pub use antenna::{Antenna, AntennaError, GainPattern, GainPatternError, GainPoint};
pub use broadcast::{Broadcast, Klobuchar, UtcParams};
pub use ca_code::CA_CODE_CHIPS;
pub use channel::SatelliteView;
pub use engine::{Engine, EngineConfig, EngineError, SAMPLE_RATE_HZ, SIGNAL_DBFS, STEP_SAMPLES};
pub use ephemeris::{Ephemeris, SatelliteClock, SatelliteState};
pub use faults::{Faults, SatelliteFault};
pub use geodesy::{Geodetic, LookAngles};
pub use hifitime::Epoch;
pub use lnav::{InvalidInterval, IonoPageInterval, NavMessage, Subframe};
pub use metor_sdr::{Iq16, iq};
pub use observe::{Delays, Observation};
pub use prn::{InvalidPrn, Prn};
pub use rinex::RinexError;
pub use signal::Signal;
pub use vehicle::{Motion, VehicleState};

/// A 3-element `f64` vector.
pub type Vec3 = nox::Vector<f64, 3, nox::ArrayRepr>;

/// A unit rotation quaternion of `f64`.
pub type Quaternion = nox::Quaternion<f64, nox::ArrayRepr>;
