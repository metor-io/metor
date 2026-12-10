//! The vehicle that carries the antenna.

use crate::{Quat, V3};

/// The vehicle at one time.
#[derive(Clone, Copy, Debug)]
pub struct VehicleState {
    /// Earth-fixed position (m).
    pub pos_ecef: V3,
    pub body_to_ecef: Quat,
}
