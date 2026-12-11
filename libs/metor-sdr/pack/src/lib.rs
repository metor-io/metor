//! The `radio` pack: sends blocks of samples from a software-defined radio,
//! while an operator keeps `rf_arm` running and nothing is wrong.

mod arm;
mod params;
mod system;

pub use params::RadioParams;
pub use system::Radio;

use metor_fsw_3::SystemTable;
use metor_sdr::radio::{Monitor, Transmitter};
use metor_sdr_uhd::{B200, B200Monitor, Options};

/// Returns a table of `radio`, which sends from a B200, and `rf_arm`.
pub fn pack() -> SystemTable {
    pack_with(open_b200)
}

/// As [`pack`], but sends from whichever radio `open` finds.
pub fn pack_with<T, M>(
    open: impl Fn(&RadioParams) -> Result<(T, M), String> + Clone + Send + 'static,
) -> SystemTable
where
    T: Transmitter,
    M: Monitor + 'static,
{
    let mut table = SystemTable::new();
    let make = move |params| Radio::new(params, open.clone());
    // PANIC Safety: these static record schemas are compatible.
    table
        .register("radio", system::radio(), make)
        .expect("valid records");
    table
        .register_sequence("rf_arm", arm::rf_arm(), || ())
        .expect("valid records");
    table
}

fn open_b200(params: &RadioParams) -> Result<(B200, B200Monitor), String> {
    let mut options = Options {
        serial: params.serial.clone(),
        ..Options::new(params.frequency_hz)
    };
    if let Some(library) = &params.uhd_library {
        options.library = library.into();
    }
    metor_sdr_uhd::open(&options).map_err(|error| error.to_string())
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
