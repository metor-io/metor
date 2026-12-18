//! The `gps_bench` pack: a stationary [`SiteParams`] reference site and a
//! `check` system that scores receiver fixes against ground truth into
//! [`GpsBench`] frames using [`Limits`] and [`Verdict`].

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links
)]

mod check;
mod score;
mod site;

pub use check::GpsBench;
pub use score::{Failure, Limits, LimitsError, Verdict};
pub use site::{SiteParams, SiteParamsError};

use metor_fsw_3::SystemTable;

/// Returns a [`SystemTable`] containing the pack's `site` and `check` systems.
#[must_use]
pub fn pack() -> SystemTable {
    let mut table = SystemTable::new();
    // PANIC Safety: these static record schemas are compatible.
    table
        .register("site", site::site(), site::Site::new)
        .expect("valid records");
    table
        .register("check", check::check(), check::Check::new)
        .expect("valid records");
    table
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
