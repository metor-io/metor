//! The `check` FSW system and its [`GpsBench`] scoring frame.

use metor_fsw_3::{Frame, Input, Log, MakeError, Output, ParamError, Timestamp, system};
use metor_gnss_contracts::{GnssFix, GnssSky};
use metor_gps_sim::{Geodetic, Vec3};
use metor_gps_sim_contracts::{GpsSky, GpsTruth};
use metor_sdr_contracts::RadioState as RadioFrame;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::score::{Limits, RadioStatus, Score, Verdict};

/// Telemetry summary of an in-progress or completed GPS bench run.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[frame(name = "gps_bench")]
pub struct GpsBench {
    /// Host timestamp when this frame was recorded.
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// Verdict code: `0` idle, `1` running, `2` passed, `3` failed.
    pub verdict: u64,
    /// Failure code: `0` none, `1` no first fix, `2` gap, `3` fix far off,
    /// `4` too many off, `5` underrun, `6` cut short.
    pub failure: u64,
    /// Elapsed time since the first valid fix in seconds.
    #[fsw(unit = "s")]
    pub fixed_for: f64,
    /// Position error from ground truth to the last valid fix in local East,
    /// North, and Up coordinates (m).
    #[fsw(unit = "m")]
    pub error_enu: [f64; 3],
    /// 3D position error norm of the last valid fix in meters.
    #[fsw(unit = "m")]
    pub error: f64,
    /// Maximum 3D position error observed during this run in meters.
    #[fsw(unit = "m")]
    pub worst: f64,
    /// Total valid fixes evaluated during this run.
    pub fixes: u64,
    /// Number of fixes within [`Limits::usual_error`].
    pub usual: u64,
    /// Radio underrun + starvation events recorded during this run.
    pub underruns: u64,
    /// Mean difference between received and simulated GPS $C/N_0$ in dB, or
    /// `NaN` when no matched satellites are tracked.
    #[fsw(unit = "dB")]
    pub cn0_error: f64,
    /// Number of tracked satellites that were not part of the simulated sky.
    pub strangers: u64,
}

impl GpsBench {
    /// Decodes `(verdict, failure)` into a typed [`Verdict`], returning `None`
    /// if the wire codes are unrecognized.
    #[must_use]
    pub const fn verdict(&self) -> Option<Verdict> {
        Verdict::from_codes(self.verdict, self.failure)
    }
}

#[derive(Clone, Copy, Debug)]
struct SatelliteSignal {
    prn: u8,
    cn0_db_hz: f64,
}

#[derive(Debug)]
pub(crate) struct Check {
    score: Score,
    truth_ecef: Option<Vec3>,
    simulated_sky: Vec<SatelliteSignal>,
    error_enu: Vec3,
    cn0_error: f64,
    strangers: u64,
}

impl Check {
    pub(crate) fn new(limits: Limits) -> Result<Self, MakeError> {
        let score =
            Score::try_new(limits).map_err(|error| ParamError::Decode(error.to_string()))?;
        Ok(Self {
            score,
            truth_ecef: None,
            simulated_sky: Vec::with_capacity(32),
            error_enu: Vec3::zeros(),
            cn0_error: f64::NAN,
            strangers: 0,
        })
    }

    fn update_radio(&mut self, radio: RadioStatus, now: Timestamp) {
        let was_running = self.score.verdict() == Verdict::Running;
        self.score.update_radio(radio, now);
        if !was_running && self.score.verdict() == Verdict::Running {
            self.error_enu = Vec3::zeros();
        }
    }

    fn record_fix(&mut self, fix: &GnssFix, now: Timestamp) {
        let Some(truth_ecef) = self.truth_ecef.filter(|_| fix.is_valid()) else {
            return;
        };
        let valid_coords = (-90.0..=90.0).contains(&fix.latitude)
            && (-180.0..=180.0).contains(&fix.longitude)
            && fix.height.is_finite();
        if !valid_coords {
            self.error_enu = Vec3::from_buf([f64::NAN; 3]);
            self.score.record_fix(f64::NAN, now);
            return;
        }
        let place = Geodetic::from_degrees(fix.latitude, fix.longitude, fix.height);
        let delta_ecef = place.to_ecef() - truth_ecef;
        let to_enu = Geodetic::from_ecef(truth_ecef).enu_to_ecef().inverse();
        self.error_enu = to_enu * delta_ecef;
        self.score.record_fix(self.error_enu.norm().into_buf(), now);
    }

    /// Compares received satellites against the simulated sky.
    fn update_sky(&mut self, sky: &GnssSky, heard: impl Iterator<Item = SatelliteSignal>) {
        let (mut matched, mut total_error_db) = (0u32, 0.0);
        self.strangers = sky.others;
        for received in heard {
            match self
                .simulated_sky
                .iter()
                .find(|sim| sim.prn == received.prn)
            {
                Some(sim) => {
                    matched += 1;
                    total_error_db += received.cn0_db_hz - sim.cn0_db_hz;
                }
                None => self.strangers += 1,
            }
        }
        self.cn0_error = if matched > 0 {
            total_error_db / f64::from(matched)
        } else {
            f64::NAN
        };
    }

    fn report(&self, now: Timestamp) -> GpsBench {
        let (verdict, failure) = self.score.verdict().to_codes();
        GpsBench {
            timestamp: now,
            verdict,
            failure,
            fixed_for: self.score.fixed_for_s(),
            error_enu: self.error_enu.into_buf(),
            error: self.error_enu.norm().into_buf(),
            worst: self.score.worst_error_m(),
            fixes: self.score.fixes(),
            usual: self.score.usual(),
            underruns: self.score.underruns(),
            cn0_error: self.cn0_error,
            strangers: self.strangers,
        }
    }
}

#[system]
/// Scores a receiver's fixes against ground truth starting when RF turns on.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check(
    #[state] state: &mut Check,
    now: Timestamp,
    truth: &mut Input<GpsTruth>,
    radio_state: &mut Input<RadioFrame>,
    sim_sky: &mut Input<GpsSky>,
    gnss_fix: &mut Input<GnssFix>,
    gnss_sky: &mut Input<GnssSky>,
    bench: &mut Output<GpsBench>,
    log: &mut Log,
) {
    let before = state.score.verdict();
    if let Some(truth) = truth.drain().flatten().last() {
        state.truth_ecef = Some(truth.pos_ecef);
    }
    if let Some(sky) = sim_sky.drain().flatten().last() {
        let satellites = sky.map(|sky| &sky.satellites);
        state.simulated_sky.clear();
        state
            .simulated_sky
            .extend(satellites.iter().map(|(prn, sat)| SatelliteSignal {
                prn,
                cn0_db_hz: sat.cn0,
            }));
    }
    for frame in radio_state.drain().flatten() {
        state.update_radio(RadioStatus::from(frame), now);
    }
    for fix in gnss_fix.drain().flatten() {
        state.record_fix(fix, now);
    }
    if let Some(sky) = gnss_sky.drain().flatten().last() {
        let gps = sky.map(|sky| &sky.gps);
        state.update_sky(
            &sky,
            gps.iter().map(|(prn, sat)| SatelliteSignal {
                prn,
                cn0_db_hz: sat.cn0,
            }),
        );
    }
    state.score.tick(now);
    let after = state.score.verdict();
    if after != before {
        announce(after, log);
    }
    let _ = bench.write(&state.report(now));
}

fn announce(verdict: Verdict, log: &mut Log) {
    match verdict {
        Verdict::Idle => {}
        Verdict::Running => log.info("the run has begun"),
        Verdict::Passed => log.info("the run passed"),
        Verdict::Failed(reason) => log.fault("bench", format!("the run failed: {reason}")),
    }
}
