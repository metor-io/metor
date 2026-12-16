//! The `check` system.

use metor_fsw_3::{Frame, Input, Log, MakeError, Output, ParamError, Timestamp, system};
use metor_gps_sim::V3;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim_contracts::{GpsSky, GpsTruth};
use metor_sdr_contracts::RadioState as RadioFrame;
use metor_gnss_contracts::{GnssFix, GnssSky};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::score::{Failure, Limits, RadioState, Score, Verdict};

/// How the run is going.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
#[frame(name = "gps_bench")]
pub struct GpsBench {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `0` nothing has run, `1` running, `2` passed, `3` failed.
    pub verdict: u64,
    /// Why it failed: `0` it has not, `1` no first fix, `2` a gap, `3` a fix
    /// far off, `4` too many off, `5` an underrun, `6` cut short.
    pub failure: u64,
    /// How long it has gone on since its first fix.
    #[fsw(unit = "s")]
    pub fixed_for: f64,
    /// East, north, and up, from the truth to the last fix.
    #[fsw(unit = "m")]
    pub error_enu: [f64; 3],
    /// How far off the last fix was.
    #[fsw(unit = "m")]
    pub error: f64,
    /// The furthest off in this run.
    #[fsw(unit = "m")]
    pub worst: f64,
    /// The fixes in this run, and how many were within the usual error.
    pub fixes: u64,
    pub usual: u64,
    pub underruns: u64,
    /// The mean of how far C/N0 is above what was sent.
    #[fsw(unit = "dB")]
    pub cn0_error: f64,
    /// How many satellites are heard that were not sent.
    pub strangers: u64,
}

pub struct Check {
    score: Score,
    truth: Option<V3>,
    /// Each satellite sent, and its C/N0.
    sent: Vec<(u8, f64)>,
    error_enu: V3,
    cn0_error: f64,
    strangers: u64,
}

impl Check {
    pub(crate) fn new(limits: Limits) -> Result<Self, MakeError> {
        limits.check().map_err(ParamError::Decode)?;
        Ok(Self {
            score: Score::new(limits),
            truth: None,
            sent: Vec::with_capacity(32),
            error_enu: V3::zeros(),
            cn0_error: f64::NAN,
            strangers: 0,
        })
    }

    fn radio(&mut self, radio: RadioState, now: f64) {
        let was_running = self.score.verdict() == Verdict::Running;
        self.score.radio(radio, now);
        if !was_running && self.score.verdict() == Verdict::Running {
            self.error_enu = V3::zeros();
        }
    }

    fn fix(&mut self, fix: &GnssFix, now: f64) {
        let Some(truth) = self.truth.filter(|_| fix.valid != 0) else {
            return;
        };
        let valid_coords = (-90.0..=90.0).contains(&fix.latitude)
            && (-180.0..=180.0).contains(&fix.longitude)
            && fix.height.is_finite();
        if !valid_coords {
            self.error_enu = V3::from_buf([f64::NAN; 3]);
            self.score.fix(f64::NAN, now);
            return;
        }
        let place = Geodetic::from_degrees(fix.latitude, fix.longitude, fix.height);
        let from_truth = place.to_ecef() - truth;
        let to_enu = Geodetic::from_ecef(&truth).enu_to_ecef().inverse();
        self.error_enu = to_enu * from_truth;
        self.score.fix(self.error_enu.norm().into_buf(), now);
    }

    /// Compares what is heard with what was sent.
    fn hear(&mut self, sky: &GnssSky, heard: impl Iterator<Item = (u8, f64)>) {
        let (mut matched, mut total) = (0, 0.0);
        self.strangers = sky.others;
        for (prn, cn0) in heard {
            match self.sent.iter().find(|(sent, _)| *sent == prn) {
                Some((_, sent)) => {
                    matched += 1;
                    total += cn0 - sent;
                }
                None => self.strangers += 1,
            }
        }
        self.cn0_error = if matched > 0 {
            total / f64::from(matched)
        } else {
            f64::NAN
        };
    }

    fn report(&self, now: Timestamp) -> GpsBench {
        let (verdict, failure) = codes(self.score.verdict());
        GpsBench {
            timestamp: now,
            verdict,
            failure,
            fixed_for: self.score.fixed_for(),
            error_enu: self.error_enu.into_buf(),
            error: self.error_enu.norm().into_buf(),
            worst: self.score.worst,
            fixes: self.score.fixes,
            usual: self.score.usual,
            underruns: self.score.underruns,
            cn0_error: self.cn0_error,
            strangers: self.strangers,
        }
    }
}

fn codes(verdict: Verdict) -> (u64, u64) {
    match verdict {
        Verdict::Idle => (0, 0),
        Verdict::Running => (1, 0),
        Verdict::Passed => (2, 0),
        Verdict::Failed(why) => {
            let why = match why {
                Failure::NoFix => 1,
                Failure::Gap => 2,
                Failure::FarOff => 3,
                Failure::Spread => 4,
                Failure::Underrun => 5,
                Failure::CutShort => 6,
            };
            (3, why)
        }
    }
}

#[system]
/// Judges a receiver's fixes against the truth, from when the RF comes on.
#[allow(clippy::too_many_arguments)]
pub fn check(
    #[state] s: &mut Check,
    now: Timestamp,
    truth: &mut Input<GpsTruth>,
    radio_state: &mut Input<RadioFrame>,
    sim_sky: &mut Input<GpsSky>,
    gnss_fix: &mut Input<GnssFix>,
    gnss_sky: &mut Input<GnssSky>,
    bench: &mut Output<GpsBench>,
    log: &mut Log,
) {
    let seconds = now.0 as f64 * 1e-6;
    let before = s.score.verdict();
    if let Some(truth) = truth.drain().flatten().last() {
        s.truth = Some(truth.pos_ecef);
    }
    if let Some(sky) = sim_sky.drain().flatten().last() {
        let satellites = sky.map(|sky| &sky.satellites);
        s.sent.clear();
        s.sent
            .extend(satellites.iter().map(|(prn, sat)| (prn, sat.cn0)));
    }
    for state in radio_state.drain().flatten() {
        let radio = RadioState {
            on: state.rf_on != 0,
            underruns: state.underruns.saturating_add(state.starved),
        };
        s.radio(radio, seconds);
    }
    for fix in gnss_fix.drain().flatten() {
        s.fix(fix, seconds);
    }
    if let Some(sky) = gnss_sky.drain().flatten().last() {
        let gps = sky.map(|sky| &sky.gps);
        s.hear(&sky, gps.iter().map(|(prn, sat)| (prn, sat.cn0)));
    }
    s.score.tick(seconds);
    let after = s.score.verdict();
    if after != before {
        announce(after, log);
    }
    let _ = bench.write(&s.report(now));
}

fn announce(verdict: Verdict, log: &mut Log) {
    match verdict {
        Verdict::Idle => {}
        Verdict::Running => log.info("the run has begun"),
        Verdict::Passed => log.info("the run passed"),
        Verdict::Failed(why) => log.fault("bench", format!("the run failed: {why}")),
    }
}
