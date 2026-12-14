//! How a run is judged.

use schemars::JsonSchema;
use serde::Deserialize;

/// What a run must keep to. It begins when the RF comes on.
#[derive(Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct Limits {
    /// How long (s) to run after the first fix.
    pub run_for: f64,
    /// How soon (s) the first fix must come.
    pub first_fix: f64,
    /// The longest time (s) between fixes.
    pub max_gap: f64,
    /// How far off (m) no fix may be.
    pub max_error: f64,
    /// How far off (m) most fixes must be within.
    pub usual_error: f64,
    /// How many of them that is, from 0 to 1.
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
    pub fn check(&self) -> Result<(), String> {
        let positive = [
            ("run_for", self.run_for),
            ("first_fix", self.first_fix),
            ("max_gap", self.max_gap),
            ("max_error", self.max_error),
            ("usual_error", self.usual_error),
        ];
        for (name, value) in positive {
            if !(value.is_finite() && value > 0.0) {
                return Err(format!("`{name}` is {value}"));
            }
        }
        if self.usual_error > self.max_error {
            return Err(format!(
                "`usual_error` ({}) exceeds `max_error` ({})",
                self.usual_error, self.max_error
            ));
        }
        if !(0.0..=1.0).contains(&self.usual_share) {
            return Err(format!("`usual_share` is {}", self.usual_share));
        }
        Ok(())
    }
}

/// Why a run failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    NoFix,
    Gap,
    FarOff,
    /// Too many fixes are further off than usual.
    Spread,
    Underrun,
    /// The RF went off before the end.
    CutShort,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing has run.
    Idle,
    Running,
    Passed,
    Failed(Failure),
}

/// What the radio is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioState {
    pub on: bool,
    /// How many times it has run out of signal.
    pub underruns: u64,
}

/// A run's totals. Times are in seconds.
#[derive(Clone, Copy, Debug)]
pub struct Score {
    limits: Limits,
    verdict: Verdict,
    radio: RadioState,
    /// When the RF came on.
    began: f64,
    /// When the first and the last valid fixes were.
    first: Option<f64>,
    last: Option<f64>,
    pub fixes: u64,
    /// How many were within the usual error.
    pub usual: u64,
    /// The furthest off (m).
    pub worst: f64,
    /// The underruns in this run.
    pub underruns: u64,
}

impl Score {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            verdict: Verdict::Idle,
            radio: RadioState {
                on: false,
                underruns: 0,
            },
            began: 0.0,
            first: None,
            last: None,
            fixes: 0,
            usual: 0,
            worst: 0.0,
            underruns: 0,
        }
    }

    pub fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// How long the run has gone on since its first fix.
    pub fn fixed_for(&self) -> f64 {
        match (self.first, self.last) {
            (Some(first), Some(last)) => last - first,
            _ => 0.0,
        }
    }

    /// The RF coming on begins a run.
    pub fn radio(&mut self, radio: RadioState, now: f64) {
        let before = std::mem::replace(&mut self.radio, radio);
        if radio.on && !before.on {
            *self = Self {
                radio,
                verdict: Verdict::Running,
                began: now,
                ..Self::new(self.limits)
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
        if !radio.on {
            self.fail(Failure::CutShort);
        }
    }

    /// Takes a fix that is this far off (m).
    pub fn fix(&mut self, error: f64, now: f64) {
        self.tick(now);
        if self.verdict != Verdict::Running {
            return;
        }
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.fixes += 1;
        self.usual += u64::from(error <= self.limits.usual_error);
        self.worst = if error.is_nan() {
            f64::NAN
        } else {
            self.worst.max(error)
        };
        if error.is_nan() || error > self.limits.max_error {
            self.fail(Failure::FarOff);
        }
        if self.fixed_for() >= self.limits.run_for {
            self.finish();
        }
    }

    /// Judges what has not come.
    pub fn tick(&mut self, now: f64) {
        match self.last {
            None if now - self.began > self.limits.first_fix => self.fail(Failure::NoFix),
            Some(last) if now - last > self.limits.max_gap => self.fail(Failure::Gap),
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

    /// The first failure counts.
    fn fail(&mut self, why: Failure) {
        if self.verdict == Verdict::Running {
            self.verdict = Verdict::Failed(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: RadioState = RadioState {
        on: true,
        underruns: 0,
    };
    const OFF: RadioState = RadioState {
        on: false,
        underruns: 0,
    };

    fn limits() -> Limits {
        Limits {
            run_for: 100.0,
            ..Limits::default()
        }
    }

    /// A run whose first fix, at 30 s, is perfect.
    fn begun() -> Score {
        let mut score = Score::new(limits());
        score.radio(ON, 0.0);
        score.fix(0.0, 30.0);
        score
    }

    /// Fixes each second from 31 s, each as far off as `error` says.
    fn run(score: &mut Score, error: impl Fn(usize) -> f64) -> Verdict {
        for n in 1..=100 {
            score.fix(error(n), 30.0 + n as f64);
        }
        score.verdict()
    }

    #[test]
    fn test_a_good_run_passes() {
        let mut score = begun();
        assert_eq!(run(&mut score, |_| 2.0), Verdict::Passed);
        assert_eq!((score.fixes, score.usual), (101, 101));
        assert_eq!((score.worst, score.fixed_for()), (2.0, 100.0));
    }

    #[test]
    fn test_nothing_is_judged_before_the_rf_is_on() {
        let mut score = Score::new(limits());
        score.tick(1e6);
        score.fix(1e6, 1e6);
        score.radio(OFF, 1e6);
        assert_eq!(score.verdict(), Verdict::Idle);
        assert_eq!(score.fixes, 0);
    }

    #[test]
    fn test_one_fix_far_off_fails() {
        for error in [10.1, 20.0, f64::NAN] {
            let mut score = begun();
            score.fix(error, 31.0);
            assert_eq!(score.verdict(), Verdict::Failed(Failure::FarOff));
            if error.is_nan() {
                assert!(score.worst.is_nan());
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
        score.tick(31.4);
        assert_eq!(score.verdict(), Verdict::Running);
        score.tick(31.6);
        assert_eq!(score.verdict(), gap);

        let mut score = begun();
        score.fix(0.0, 32.0);
        assert_eq!(score.verdict(), gap);
    }

    #[test]
    fn test_a_late_first_fix_fails() {
        let mut score = Score::new(limits());
        score.radio(ON, 50.0);
        score.tick(169.0);
        assert_eq!(score.verdict(), Verdict::Running);
        score.tick(171.0);
        assert_eq!(score.verdict(), Verdict::Failed(Failure::NoFix));
    }

    /// The radio goes off as it runs out, so that must not hide why.
    #[test]
    fn test_an_underrun_fails() {
        let mut score = begun();
        let out = RadioState {
            on: false,
            underruns: 1,
        };
        score.radio(out, 31.0);
        assert_eq!(score.verdict(), Verdict::Failed(Failure::Underrun));
        assert_eq!(score.underruns, 1);
    }

    #[test]
    fn test_underruns_before_the_run_do_not_count() {
        let mut score = Score::new(limits());
        let ran_out = |on| RadioState { on, underruns: 3 };
        score.radio(ran_out(false), 0.0);
        score.radio(ran_out(true), 1.0);
        score.radio(ran_out(true), 2.0);
        assert_eq!(score.verdict(), Verdict::Running);
        assert_eq!(score.underruns, 0);
    }

    #[test]
    fn test_stopping_early_fails_but_not_after_the_end() {
        let mut score = begun();
        score.radio(OFF, 31.0);
        assert_eq!(score.verdict(), Verdict::Failed(Failure::CutShort));

        let mut score = begun();
        run(&mut score, |_| 0.0);
        score.radio(OFF, 200.0);
        score.tick(1e6);
        assert_eq!(score.verdict(), Verdict::Passed);
    }

    #[test]
    fn test_arming_again_starts_over() {
        let mut score = begun();
        score.fix(20.0, 31.0);
        score.radio(OFF, 32.0);
        score.radio(ON, 1_000.0);
        assert_eq!(score.verdict(), Verdict::Running);
        assert_eq!((score.fixes, score.worst), (0, 0.0));
        score.fix(0.0, 1_030.0);
        assert_eq!(score.verdict(), Verdict::Running);
    }

    #[test]
    fn test_bad_limits_are_refused() {
        assert!(Limits::default().check().is_ok());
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
            assert!(bad.check().is_err());
        }
    }
}
