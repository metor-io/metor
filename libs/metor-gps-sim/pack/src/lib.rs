//! The `gps_sim` pack: makes the GPS signals a vehicle would hear, as blocks
//! of samples for the `radio` pack to send.

mod params;
mod system;

pub use params::{Antenna, GpsSimParams, Ionosphere};
pub use system::GpsSim;

use metor_fsw_3::SystemTable;

/// Returns a table of `gps_sim`.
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
