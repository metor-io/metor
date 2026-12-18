//! Signal fault-injection controls (muting, common clock bias, and per-satellite offsets).

use std::ops::{Index, IndexMut};

use crate::Prn;

/// All signal faults active during a simulation step. Defaults to no faults.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Faults {
    /// Common range bias added to every satellite (m), equivalent to a receiver clock error.
    pub clock_bias_m: f64,
    /// When `true`, outputs all-zero samples (including background noise).
    pub mute: bool,
    satellites: [SatelliteFault; Prn::COUNT],
}

/// Fault overrides applied to a single GPS satellite.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SatelliteFault {
    /// When `true`, suppresses this satellite's signal completely.
    pub silent: bool,
    /// Delta added to this satellite's nominal $C/N_0$ (dB).
    pub cn0_offset_db: f64,
    /// Additional range error injected onto this satellite's code and carrier delays (m).
    pub range_error_m: f64,
}

impl Faults {
    /// Returns the [`SatelliteFault`] configured for `prn`.
    #[must_use]
    pub fn satellite(&self, prn: Prn) -> &SatelliteFault {
        &self.satellites[prn.index()]
    }

    /// Returns a mutable reference to the [`SatelliteFault`] for `prn`.
    pub fn satellite_mut(&mut self, prn: Prn) -> &mut SatelliteFault {
        &mut self.satellites[prn.index()]
    }
}

impl Index<Prn> for Faults {
    type Output = SatelliteFault;

    fn index(&self, prn: Prn) -> &Self::Output {
        self.satellite(prn)
    }
}

impl IndexMut<Prn> for Faults {
    fn index_mut(&mut self, prn: Prn) -> &mut Self::Output {
        self.satellite_mut(prn)
    }
}
