//! A USRP B200, or one of its smaller siblings, as a software-defined radio.
//!
//! UHD, its driver, is loaded when a radio is opened, so this builds without
//! it. UHD is under the GPL, and so is this crate.

mod b200;
mod ffi;

pub use b200::{B200, B200Monitor, B200Receiver, Options, ReceiveError, open, open_loopback};
pub use ffi::UhdError;
