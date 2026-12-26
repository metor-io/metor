//! Pass/fail scoring state machine for a GPS receiver bench run.

use std::error::Error;
use std::fmt;

use metor_fsw_3::Timestamp;
use metor_sdr_contracts::RadioState as RadioFrame;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Microseconds per second as an exact IEEE-754 integer divisor.
const MICROS_PER_SEC: f64 = 1_000_000.0;

/// Error returned by [`Limits::validate`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum LimitsError {
    /// A positive duration or distance threshold was non-finite or `<= 0`.
    NonPositive {
        /// Parameter name.
        field: &'static str,
        /// Invalid value supplied.
        value: f64,
    },
    /// `usual_error` exceeded `max_error`.
    UsualExceedsMax {
        /// Supplied `usual_error` in meters.
        usual_error: f64,
        /// Supplied `max_error` in meters.
        max_error: f64,
    },
    /// `usual_share` was outside `[0.0, 1.0]` or non-finite.
    InvalidShare(f64),
}

impl fmt::Display for LimitsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonPositive { field, value } => {
                write!(f, "`{field}` must be positive, not {value}")
            }
            Self::UsualExceedsMax {
                usual_error,
                max_error,
            } => write!(
                f,
                "`usual_error` ({usual_error}) exceeds `max_error` ({max_error})"
            ),
            Self::InvalidShare(share) => {
                write!(f, "`usual_share` must be in 0..=1, not {share}")
            }
        }
    }
}

impl Error for LimitsError {}

/// Acceptance thresholds for a bench run, measured from when RF turns on.
#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct Limits {
    /// Duration (s) the receiver must maintain fixes after the first valid fix.
    pub run_for: f64,
    /// Maximum allowed time (s) from RF enable to the first valid fix.
    pub first_fix: f64,
    /// Maximum allowed gap (s) between consecutive valid fixes.
    pub max_gap: f64,
    /// Hard upper bound (m) on any single fix's 3D position error.
    pub max_error: f64,
    /// Nominal error bound (m) that at least `usual_share` of fixes must meet.
    pub usual_error: f64,
    /// Minimum fraction of fixes in `[0.0, 1.0]` required within `usual_error`.
    pub usual_share: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            run_for: 3_600.0,
            first_fix: 120.0,
            max_gap: 1.5,
            max_error: 10.0,
            usual_error: 5.0,
            usual_share: 0.95,
        }
    }
}

impl Limits {
    /// Validates all threshold values and their cross-field invariants.
    ///
    /// # Errors
    ///
    /// Returns [`LimitsError`] if any duration or error bound is non-positive,
    /// `usual_error > max_error`, or `usual_share` is outside `[0.0, 1.0]`.
    pub fn validate(&self) -> Result<(), LimitsError> {
        let positive = [
            ("run_for", self.run_for),
            ("first_fix", self.first_fix),
            ("max_gap", self.max_gap),
            ("max_error", self.max_error),
            ("usual_error", self.usual_error),
        ];
        for (field, value) in positive {
            if !(value.is_finite() && value > 0.0) {
                return Err(LimitsError::NonPositive { field, value });
            }
        }
        if self.usual_error > self.max_error {
            return Err(LimitsError::UsualExceedsMax {
                usual_error: self.usual_error,
                max_error: self.max_error,
            });
        }
        if !(0.0..=1.0).contains(&self.usual_share) {
            return Err(LimitsError::InvalidShare(self.usual_share));
        }
        Ok(())
    }
}

/// First failure cause recorded for a bench run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Failure {
    /// No valid fix arrived within `Limits::first_fix`.
    NoFix,
    /// Time between consecutive fixes exceeded `Limits::max_gap`.
    Gap,
    /// A fix's 3D position error was NaN or exceeded `Limits::max_error`.
    FarOff,
    /// Fewer than `Limits::usual_share` of fixes were within `Limits::usual_error`.
    Spread,
    /// The transmitting radio reported an underrun or sample starvation.
    Underrun,
    /// RF output turned off before `Limits::run_for` elapsed.
    CutShort,
}

impl Failure {
    /// Wire failure code published in [`crate::GpsBench::failure`].
    #[must_use]
    pub const fn code(self) -> u64 {
        match self {
            Self::NoFix => 1,
            Self::Gap => 2,
            Self::FarOff => 3,
            Self::Spread => 4,
            Self::Underrun => 5,
            Self::CutShort => 6,
        }
    }

    /// Decodes a wire failure code from [`crate::GpsBench::failure`].
    #[must_use]
    pub const fn from_code(code: u64) -> Option<Self> {
        match code {
            1 => Some(Self::NoFix),
            2 => Some(Self::Gap),
            3 => Some(Self::FarOff),
            4 => Some(Self::Spread),
            5 => Some(Self::Underrun),
            6 => Some(Self::CutShort),
            _ => None,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoFix => "the first fix came too late",
            Self::Gap => "the fixes had a gap",
            Self::FarOff => "a fix was too far off",
            Self::Spread => "too many fixes were off",
            Self::Underrun => "the radio ran out of signal",
            Self::CutShort => "the RF went off before the end",
        })
    }
}

/// Overall state or outcome of a bench run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Verdict {
    /// No run has started yet (waiting for RF enable).
    #[default]
    Idle,
    /// RF is enabled and fixes are being evaluated.
    Running,
    /// Run completed `Limits::run_for` with all checks passing.
    Passed,
    /// Run failed with the first observed [`Failure`].
    Failed(Failure),
}

impl Verdict {
    /// Encodes this verdict into the `(verdict, failure)` wire pair used by
    /// [`crate::GpsBench`].
    #[must_use]
    pub const fn to_codes(self) -> (u64, u64) {
        match self {
            Self::Idle => (0, 0),
            Self::Running => (1, 0),
            Self::Passed => (2, 0),
            Self::Failed(failure) => (3, failure.code()),
        }
    }

    /// Decodes a `(verdict, failure)` wire pair from [`crate::GpsBench`].
    #[must_use]
    pub const fn from_codes(verdict: u64, failure: u64) -> Option<Self> {
        match (verdict, failure) {
            (0, 0) => Some(Self::Idle),
            (1, 0) => Some(Self::Running),
            (2, 0) => Some(Self::Passed),
            (3, code) => match Failure::from_code(code) {
                Some(reason) => Some(Self::Failed(reason)),
                None => None,
            },
            _ => None,
        }
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("idle"),
            Self::Running => f.write_str("running"),
            Self::Passed => f.write_str("passed"),
            Self::Failed(failure) => write!(f, "failed: {failure}"),
        }
    }
}

/// Relevant radio health snapshot consumed by [`Score`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RadioStatus {
    pub(crate) rf_on: bool,
    /// Cumulative underrun + starvation count reported by the radio.
    pub(crate) underruns: u64,
}

impl From<&RadioFrame> for RadioStatus {
    fn from(frame: &RadioFrame) -> Self {
        Self {
            rf_on: frame.is_rf_on(),
            underruns: frame.underruns.saturating_add(frame.starved),
        }
    }
}

/// Computes elapsed seconds between two integer-microsecond timestamps without
/// floating-point cancellation from large epoch offsets.
fn elapsed_seconds(since: Timestamp, now: Timestamp) -> f64 {
    now.0.saturating_sub(since.0) as f64 / MICROS_PER_SEC
}

/// Running totals and verdict state machine for one bench run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Score {
    limits: Limits,
    verdict: Verdict,
    radio: RadioStatus,
    /// Host timestamp when RF turned on.
    began: Timestamp,
    /// Host timestamps of the first and most recent valid fixes.
    first_fix: Option<Timestamp>,
    last_fix: Option<Timestamp>,
    fixes: u64,
    usual: u64,
    worst_error_m: f64,
    underruns: u64,
}

impl Score {
    pub(crate) fn try_new(limits: Limits) -> Result<Self, LimitsError> {
        limits.validate()?;
        Ok(Self::from_validated(limits))
    }

    fn from_validated(limits: Limits) -> Self {
        Self {
            limits,
            verdict: Verdict::Idle,
            radio: RadioStatus::default(),
            began: Timestamp(0),
            first_fix: None,
            last_fix: None,
            fixes: 0,
            usual: 0,
            worst_error_m: 0.0,
            underruns: 0,
        }
    }

    #[must_use]
    pub(crate) const fn verdict(&self) -> Verdict {
        self.verdict
    }

    #[must_use]
    pub(crate) const fn fixes(&self) -> u64 {
        self.fixes
    }

    #[must_use]
    pub(crate) const fn usual(&self) -> u64 {
        self.usual
    }

    #[must_use]
    pub(crate) const fn worst_error_m(&self) -> f64 {
        self.worst_error_m
    }

    #[must_use]
    pub(crate) const fn underruns(&self) -> u64 {
        self.underruns
    }

    /// Elapsed duration (s) from the first valid fix to the most recent valid fix.
    #[must_use]
    pub(crate) fn fixed_for_s(&self) -> f64 {
        match (self.first_fix, self.last_fix) {
            (Some(first), Some(last)) => elapsed_seconds(first, last),
            _ => 0.0,
        }
    }

    /// Updates radio state; a rising edge on `rf_on` starts a fresh run.
    pub(crate) fn update_radio(&mut self, radio: RadioStatus, now: Timestamp) {
        let before = std::mem::replace(&mut self.radio, radio);
        if radio.rf_on && !before.rf_on {
            *self = Self {
                radio,
                verdict: Verdict::Running,
                began: now,
                ..Self::from_validated(self.limits)
            };
            return;
        }
        if self.verdict != Verdict::Running {
            return;
        }
        self.underruns += radio.underruns.saturating_sub(before.underruns);
        if self.underruns > 0 {
            self.fail(Failure::Underrun);
        }
        if !radio.rf_on {
            self.fail(Failure::CutShort);
        }
    }

    /// Records a valid fix with 3D position error `error_m` (m) at `now`.
    pub(crate) fn record_fix(&mut self, error_m: f64, now: Timestamp) {
        self.tick(now);
        if self.verdict != Verdict::Running {
            return;
        }
        self.first_fix.get_or_insert(now);
        self.last_fix = Some(now);
        self.fixes += 1;
        self.usual += u64::from(error_m <= self.limits.usual_error);
        self.worst_error_m = if error_m.is_nan() {
            f64::NAN
        } else {
            self.worst_error_m.max(error_m)
        };
        if error_m.is_nan() || error_m > self.limits.max_error {
            self.fail(Failure::FarOff);
        }
        if self.fixed_for_s() >= self.limits.run_for {
            self.finish();
        }
    }

    /// Evaluates timeout conditions (`first_fix` and `max_gap`) at `now`.
    pub(crate) fn tick(&mut self, now: Timestamp) {
        if self.verdict != Verdict::Running {
            return;
        }
        match self.last_fix {
            None if elapsed_seconds(self.began, now) > self.limits.first_fix => {
                self.fail(Failure::NoFix);
            }
            Some(last) if elapsed_seconds(last, now) > self.limits.max_gap => {
                self.fail(Failure::Gap);
            }
            _ => {}
        }
    }

    fn finish(&mut self) {
        if (self.usual as f64) < self.limits.usual_share * self.fixes as f64 {
            self.fail(Failure::Spread);
        }
        if self.verdict == Verdict::Running {
            self.verdict = Verdict::Passed;
        }
    }

    /// Records the first failure; subsequent failures do not overwrite it.
    fn fail(&mut self, reason: Failure) {
        if self.verdict == Verdict::Running {
            self.verdict = Verdict::Failed(reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: RadioStatus = RadioStatus {
        rf_on: true,
        underruns: 0,
    };
    const OFF: RadioStatus = RadioStatus {
        rf_on: false,
        underruns: 0,
    };

    fn secs(seconds: f64) -> Timestamp {
        Timestamp((seconds * MICROS_PER_SEC).round() as i64)
    }

    fn limits() -> Limits {
        Limits {
            run_for: 100.0,
            ..Limits::default()
        }
    }

    /// A run whose first fix, at 30 s, is perfect.
    fn begun() -> Score {
        let mut score = Score::try_new(limits()).unwrap();
        score.update_radio(ON, secs(0.0));
        score.record_fix(0.0, secs(30.0));
        score
    }

    /// Fixes each second from 31 s, each as far off as `error` says.
    fn run(score: &mut Score, error: impl Fn(usize) -> f64) -> Verdict {
        for n in 1..=100 {
            score.record_fix(error(n), secs(30.0 + n as f64));
        }
        score.verdict()
    }

    #[test]
    fn test_a_good_run_passes() {
        let mut score = begun();
        assert_eq!(run(&mut score, |_| 2.0), Verdict::Passed);
        assert_eq!((score.fixes(), score.usual()), (101, 101));
        assert_eq!((score.worst_error_m(), score.fixed_for_s()), (2.0, 100.0));
    }

    #[test]
    fn test_nothing_is_judged_before_the_rf_is_on() {
        let mut score = Score::try_new(limits()).unwrap();
        score.tick(secs(1e6));
        score.record_fix(1e6, secs(1e6));
        score.update_radio(OFF, secs(1e6));
        assert_eq!(score.verdict(), Verdict::Idle);
        assert_eq!(score.fixes(), 0);
    }

    #[test]
    fn test_one_fix_far_off_fails() {
        for error in [10.1, 20.0, f64::NAN] {
            let mut score = begun();
            score.record_fix(error, secs(31.0));
            assert_eq!(score.verdict(), Verdict::Failed(Failure::FarOff));
            if error.is_nan() {
                assert!(score.worst_error_m().is_nan());
            }
        }
    }

    #[test]
    fn test_some_may_be_off_but_not_many() {
        let off = |every: usize| move |n: usize| if n.is_multiple_of(every) { 9.0 } else { 1.0 };
        assert_eq!(run(&mut begun(), off(25)), Verdict::Passed);
        let spread = Verdict::Failed(Failure::Spread);
        assert_eq!(run(&mut begun(), off(10)), spread);
    }

    #[test]
    fn test_a_gap_fails() {
        let gap = Verdict::Failed(Failure::Gap);
        let mut score = begun();
        score.tick(secs(31.4));
        assert_eq!(score.verdict(), Verdict::Running);
        score.tick(secs(31.6));
        assert_eq!(score.verdict(), gap);

        let mut score = begun();
        score.record_fix(0.0, secs(32.0));
        assert_eq!(score.verdict(), gap);
    }

    #[test]
    fn test_a_late_first_fix_fails() {
        let mut score = Score::try_new(limits()).unwrap();
        score.update_radio(ON, secs(50.0));
        score.tick(secs(169.0));
        assert_eq!(score.verdict(), Verdict::Running);
        score.tick(secs(171.0));
        assert_eq!(score.verdict(), Verdict::Failed(Failure::NoFix));
    }

    /// The radio goes off as it runs out, so that must not hide why.
    #[test]
    fn test_an_underrun_fails() {
        let mut score = begun();
        let out = RadioStatus {
            rf_on: false,
            underruns: 1,
        };
        score.update_radio(out, secs(31.0));
        assert_eq!(score.verdict(), Verdict::Failed(Failure::Underrun));
        assert_eq!(score.underruns(), 1);
    }

    #[test]
    fn test_underruns_before_the_run_do_not_count() {
        let mut score = Score::try_new(limits()).unwrap();
        let ran_out = |rf_on| RadioStatus {
            rf_on,
            underruns: 3,
        };
        score.update_radio(ran_out(false), secs(0.0));
        score.update_radio(ran_out(true), secs(1.0));
        score.update_radio(ran_out(true), secs(2.0));
        assert_eq!(score.verdict(), Verdict::Running);
        assert_eq!(score.underruns(), 0);
    }

    #[test]
    fn test_stopping_early_fails_but_not_after_the_end() {
        let mut score = begun();
        score.update_radio(OFF, secs(31.0));
        assert_eq!(score.verdict(), Verdict::Failed(Failure::CutShort));

        let mut score = begun();
        run(&mut score, |_| 0.0);
        score.update_radio(OFF, secs(200.0));
        score.tick(secs(1e6));
        assert_eq!(score.verdict(), Verdict::Passed);
    }

    #[test]
    fn test_arming_again_starts_over() {
        let mut score = begun();
        score.record_fix(20.0, secs(31.0));
        score.update_radio(OFF, secs(32.0));
        score.update_radio(ON, secs(1_000.0));
        assert_eq!(score.verdict(), Verdict::Running);
        assert_eq!((score.fixes(), score.worst_error_m()), (0, 0.0));
        score.record_fix(0.0, secs(1_030.0));
        assert_eq!(score.verdict(), Verdict::Running);
    }

    #[test]
    fn test_epoch_timestamps_do_not_lose_microsecond_precision() {
        // Year ~2026 Unix timestamp in microseconds (~1.77e15 µs).
        let epoch_us: i64 = 1_770_000_000_000_000;
        let mut score = Score::try_new(Limits {
            run_for: 10.0,
            max_gap: 1.5,
            ..Limits::default()
        })
        .unwrap();
        score.update_radio(ON, Timestamp(epoch_us));
        score.record_fix(0.5, Timestamp(epoch_us + 1_000_000));
        score.tick(Timestamp(epoch_us + 2_500_000));
        assert_eq!(score.verdict(), Verdict::Running);
        score.tick(Timestamp(epoch_us + 2_500_001));
        assert_eq!(score.verdict(), Verdict::Failed(Failure::Gap));
    }

    #[test]
    fn test_verdict_wire_codes_roundtrip() {
        for verdict in [
            Verdict::Idle,
            Verdict::Running,
            Verdict::Passed,
            Verdict::Failed(Failure::NoFix),
            Verdict::Failed(Failure::Gap),
            Verdict::Failed(Failure::FarOff),
            Verdict::Failed(Failure::Spread),
            Verdict::Failed(Failure::Underrun),
            Verdict::Failed(Failure::CutShort),
        ] {
            let (v, f) = verdict.to_codes();
            assert_eq!(Verdict::from_codes(v, f), Some(verdict));
        }
        assert_eq!(Verdict::from_codes(9, 0), None);
        assert_eq!(Verdict::from_codes(3, 0), None);
    }

    #[test]
    fn test_bad_limits_are_refused() {
        assert!(Limits::default().validate().is_ok());
        for bad in [
            Limits {
                run_for: 0.0,
                ..limits()
            },
            Limits {
                max_gap: f64::NAN,
                ..limits()
            },
            Limits {
                usual_share: 95.0,
                ..limits()
            },
            Limits {
                usual_error: 15.0,
                max_error: 10.0,
                ..limits()
            },
        ] {
            assert!(bad.validate().is_err());
        }
    }
}
