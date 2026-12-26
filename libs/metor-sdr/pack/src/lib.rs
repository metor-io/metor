//! The `radio` pack: streams IQ blocks from a software-defined radio while an
//! operator keeps `rf_arm` running and no safety fault is latched.
//!
//! Exposes [`pack`] (backed by a USRP [`B200`]), [`pack_with`] (backed by any
//! custom [`Transmitter`]/[`Monitor`]/[`Receiver`]), [`RadioParams`], [`RadioParamsError`],
//! [`OpenedRadio`], and [`Radio`].

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links,
    clippy::undocumented_unsafe_blocks
)]

mod arm;
mod params;
mod system;

use std::fmt::Display;

pub use params::{RadioParams, RadioParamsError};
pub use system::Radio;

use metor_fsw_3::SystemTable;
use metor_sdr::radio::{Monitor, Receiver, Transmitter};
use metor_sdr_uhd::{B200, B200Monitor, B200Options, B200Receiver, UhdError};

/// Opened radio halves returned by a custom radio opener passed to [`pack_with`].
#[derive(Debug)]
pub struct OpenedRadio<T, M, R> {
    /// Transmit half driven by the background RF thread.
    pub transmitter: T,
    /// Monitoring half driven by the background watch thread.
    pub monitor: M,
    /// Optional loopback/RX half driven by the background receive thread.
    pub receiver: Option<R>,
}

/// Returns a [`SystemTable`] registering `radio` (using a USRP B200) and `rf_arm`.
#[must_use]
pub fn pack() -> SystemTable {
    pack_with(open_b200)
}

/// As [`pack`], but opens whichever radio `open` constructs.
#[must_use]
pub fn pack_with<T, M, R, E>(
    open: impl Fn(&RadioParams) -> Result<OpenedRadio<T, M, R>, E> + Clone + Send + 'static,
) -> SystemTable
where
    T: Transmitter,
    M: Monitor + 'static,
    R: Receiver + 'static,
    E: Display,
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

fn open_b200(
    params: &RadioParams,
) -> Result<OpenedRadio<B200, B200Monitor, B200Receiver>, UhdError> {
    let mut options = B200Options::new(params.frequency_hz);
    if let Some(serial) = &params.serial {
        options = options.with_serial(serial.clone());
    }
    if let Some(library) = &params.uhd_library {
        options = options.with_library(library);
    }
    if params.receive {
        let (transmitter, monitor, receiver) =
            B200::open_loopback(&options, params.receive_gain_db)?;
        Ok(OpenedRadio {
            transmitter,
            monitor,
            receiver: Some(receiver),
        })
    } else {
        let (transmitter, monitor) = B200::open(&options)?;
        Ok(OpenedRadio {
            transmitter,
            monitor,
            receiver: None,
        })
    }
}

#[cfg(feature = "export")]
metor_fsw_3::export_pack!(pack);
