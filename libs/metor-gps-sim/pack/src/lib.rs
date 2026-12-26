//! The `gps_sim` pack: synthesizes GPS L1 C/A baseband IQ blocks for the `radio` pack
//! from live vehicle truth kinematics.
//!
//! Exposes [`pack`], [`GpsSim`], [`GpsSimParams`], [`GpsSimParamsError`],
//! [`AntennaParams`], and [`IonosphereParams`].

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links
)]

mod params;
mod system;

pub use params::{AntennaParams, GpsSimParams, GpsSimParamsError, IonosphereParams};
pub use system::GpsSim;

use metor_fsw_3::SystemTable;

/// Returns a [`SystemTable`] registering the `gps_sim` system.
#[must_use]
pub fn pack() -> SystemTable {
    let mut table = SystemTable::new();
    // PANIC Safety: these static record schemas are compatible.
    table
        .register("gps_sim", system::gps_sim(), GpsSim::new)
        .expect("valid records");
    table
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
