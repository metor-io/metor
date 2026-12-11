//! The `gps_sim` pack: makes the GPS signals a vehicle would hear, and sends
//! them to a receiver over a cable.

mod arm;
mod params;
mod system;

pub use params::{Antenna, GpsSimParams, Ionosphere};
pub use system::GpsSim;

use metor_fsw_3::SystemTable;
use metor_gps_sim::consts::L1_HZ;
use metor_sdr::radio::{Monitor, Transmitter};
use metor_sdr_uhd::{B200, B200Monitor, Options};

/// Returns a table of `gps_sim`, which sends to a B200, and `gps_arm`.
pub fn pack() -> SystemTable {
    pack_with(open_b200)
}

/// As [`pack`], but sends to whichever radio `open` finds.
pub fn pack_with<T, M>(
    open: impl Fn(&GpsSimParams) -> Result<(T, M), String> + Clone + Send + 'static,
) -> SystemTable
where
    T: Transmitter,
    M: Monitor + 'static,
{
    let mut table = SystemTable::new();
    let make = move |params| GpsSim::new(params, open.clone());
    // PANIC Safety: these static record schemas are compatible.
    table
        .register("gps_sim", system::gps_sim(), make)
        .expect("valid records");
    table
        .register_sequence("gps_arm", arm::gps_arm(), || ())
        .expect("valid records");
    table
}

fn open_b200(params: &GpsSimParams) -> Result<(B200, B200Monitor), String> {
    let mut options = Options {
        serial: params.serial.clone(),
        ..Options::new(L1_HZ)
    };
    if let Some(library) = &params.uhd_library {
        options.library = library.into();
    }
    metor_sdr_uhd::open(&options).map_err(|error| error.to_string())
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
