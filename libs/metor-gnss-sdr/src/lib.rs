//! The `gnss_sdr` pack: supervises GNSS-SDR as a separate process fed IQ sample
//! blocks over a FIFO and publishes [`metor_gnss_contracts::GnssFix`] and
//! [`metor_gnss_contracts::GnssSky`] frames compatible with the u-blox driver.
//!
//! Running GNSS-SDR out-of-process keeps its GPL code outside the pack and
//! isolates receiver crashes from the host target.

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links
)]

mod order;
mod packets;
mod params;
mod runner;
mod system;

pub use params::{GnssSdrParams, GnssSdrParamsError};
pub use system::{GnssSdr, GnssSdrStatus};

use metor_fsw_3::SystemTable;

/// Returns a [`SystemTable`] containing the pack's `gnss_sdr` system.
#[must_use]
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
