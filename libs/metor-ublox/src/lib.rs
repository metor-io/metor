//! The `ublox` pack: a driver for u-blox 9th-generation GNSS receivers over the
//! UBX binary protocol on a serial port.
//!
//! Exports [`pack`] along with UBX framing ([`ubx`]), navigation decoders
//! ([`nav`]), configuration types ([`UbloxParams`], [`DynamicModel`],
//! [`SettingsError`]), and the shared GNSS frames ([`GnssFix`], [`GnssSky`],
//! [`GnssSatellite`]).

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links
)]

mod driver;
pub mod nav;
mod settings;
pub mod ubx;

pub use metor_gnss_contracts::{GnssFix, GnssSatellite, GnssSky};
pub use settings::{DynamicModel, SettingsError, UbloxParams};

use metor_fsw_3::SystemTable;

/// Returns a [`SystemTable`] containing the pack's `ublox` sequence.
#[must_use]
pub fn pack() -> SystemTable {
    let mut table = SystemTable::new();
    // PANIC Safety: these static record schemas are compatible.
    table
        .register_sequence("ublox", driver::ublox(), driver::Ublox::new)
        .expect("valid records");
    table
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
