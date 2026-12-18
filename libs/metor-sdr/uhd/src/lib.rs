//! A USRP B200 (or one of its smaller siblings) as a [`metor_sdr`] software-defined radio.
//!
//! UHD, its driver, is loaded dynamically when a radio is opened via [`B200::open`] or
//! [`B200::open_loopback`], so this crate builds without `libuhd` installed.
//! UHD is licensed under the GPL, and so is this crate.

#![warn(
    missing_debug_implementations,
    unreachable_pub,
    rustdoc::broken_intra_doc_links,
    clippy::undocumented_unsafe_blocks
)]

mod b200;
mod ffi;

pub use b200::{B200, B200Monitor, B200Options, B200Receiver};
pub use ffi::UhdError;
