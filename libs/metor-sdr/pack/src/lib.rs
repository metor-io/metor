//! The `radio` pack: sends blocks of samples from a software-defined radio,
//! while an operator keeps `rf_arm` running and nothing is wrong.

mod arm;
mod params;
mod system;

pub use params::RadioParams;
pub use system::Radio;

use metor_fsw_3::SystemTable;
use metor_sdr::radio::{Monitor, Receiver, Transmitter};
use metor_sdr_uhd::{B200, B200Monitor, B200Receiver, Options};

/// A radio found, and what hears its `RX2` port if `receive` asked for it.
pub type Opened<T, M, R> = (T, M, Option<R>);

/// Returns a table of `radio`, which sends from a B200, and `rf_arm`.
pub fn pack() -> SystemTable {
    pack_with(open_b200)
}

/// As [`pack`], but sends from whichever radio `open` finds.
pub fn pack_with<T, M, R>(
    open: impl Fn(&RadioParams) -> Result<Opened<T, M, R>, String> + Clone + Send + 'static,
) -> SystemTable
where
    T: Transmitter,
    M: Monitor + 'static,
    R: Receiver + 'static,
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

fn open_b200(params: &RadioParams) -> Result<Opened<B200, B200Monitor, B200Receiver>, String> {
    let mut options = Options {
        serial: params.serial.clone(),
        ..Options::new(params.frequency_hz)
    };
    if let Some(library) = &params.uhd_library {
        options.library = library.into();
    }
    let opened = match params.receive {
        true => metor_sdr_uhd::open_loopback(&options, params.receive_gain_db)
            .map(|(radio, monitor, receiver)| (radio, monitor, Some(receiver))),
        false => metor_sdr_uhd::open(&options).map(|(radio, monitor)| (radio, monitor, None)),
    };
    opened.map_err(|error| error.to_string())
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
