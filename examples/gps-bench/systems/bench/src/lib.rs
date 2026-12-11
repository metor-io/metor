//! The `gps_bench` pack: a site that does not move, and a check of what a
//! receiver makes of the signals sent for it.

mod check;
mod score;
mod site;

pub use check::GpsBench;
pub use score::{Failure, Limits, Verdict};
pub use site::SiteParams;

use metor_fsw_3::SystemTable;

/// Returns a table of the pack's systems, `site` and `check`.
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
