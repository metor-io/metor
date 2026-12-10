//! What can be wrong with the signal.

use crate::Prn;

/// Every fault at one time. The default is none.
#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// Added to every range (m), as a receiver's clock error is.
    pub clock: f64,
    /// Send nothing at all.
    pub mute: bool,
    satellites: [SatelliteFault; Prn::COUNT],
}

/// What is wrong with one satellite.
#[derive(Clone, Copy, Debug, Default)]
pub struct SatelliteFault {
    pub silent: bool,
    /// Added to its C/N0 (dB).
    pub cn0: f64,
    /// Added to its range (m).
    pub range: f64,
}

impl Faults {
    pub fn satellite(&self, prn: Prn) -> &SatelliteFault {
        &self.satellites[prn.index()]
    }

    pub fn satellite_mut(&mut self, prn: Prn) -> &mut SatelliteFault {
        &mut self.satellites[prn.index()]
    }
}
