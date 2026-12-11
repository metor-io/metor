//! The `ublox` pack: a driver for u-blox GNSS receivers of the ninth
//! generation, over UBX on a serial port.

mod driver;
mod frames;
pub mod nav;
mod settings;
pub mod ubx;

pub use metor_gnss_contracts::{GnssFix, GnssSatellite, GnssSky};
pub use settings::{DynamicModel, UbloxParams};

use metor_fsw_3::SystemTable;

/// Returns a table of the pack's one sequence, `ublox`.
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
