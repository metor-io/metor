//! The `gnss_sdr` pack: GNSS-SDR as a receiver of what a radio hears. It runs
//! as a program of its own, so its GPL stays out of the pack, and its crash
//! is not the target's. It writes the frames the u-blox driver writes.

mod order;
mod packets;
mod params;
mod runner;
mod system;

pub use params::GnssSdrParams;
pub use system::{GnssSdr, GnssSdrStatus};

use metor_fsw_3::SystemTable;

/// Returns a table of the pack's one system, `gnss_sdr`.
pub fn pack() -> SystemTable {
    let mut table = SystemTable::new();
    // PANIC Safety: these static record schemas are compatible.
    table
        .register("gnss_sdr", system::gnss_sdr(), GnssSdr::new)
        .expect("valid records");
    table
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
