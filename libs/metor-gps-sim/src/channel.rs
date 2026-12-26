//! Per-satellite GPS L1 C/A baseband signal synthesis and smooth ephemeris changeover.

use crate::atmosphere::smoothstep;
use crate::ca_code::CA_CODE_CHIPS;
use crate::consts::{L1_HZ, SPEED_OF_LIGHT_MPS};
use crate::geodesy::LookAngles;
use crate::lnav::{NavMessage, SUBFRAMES_PER_WEEK, Subframe};
use crate::observe::{Delays, Observation};
use crate::{Ephemeris, Epoch, Prn, Vec3};

/// Milliseconds per LNAV data bit (50 bps) and per 6-second subframe.
const BIT_MS: i64 = 20;
const SUBFRAME_MS: i64 = 6_000;
/// Ephemeris cross-fade duration (ms) to preserve carrier phase continuity across frames.
const FADE_MS: i64 = 10_000;
/// Vectorized inner-loop lane width.
const LANES: usize = 16;
/// Fractional fixed-point bits in the C/A chip accumulator.
const CHIP_FRAC_BITS: u32 = 32;
/// One 1023-chip C/A code period in fixed-point chip units.
const PERIOD_FIXED: u64 = (CA_CODE_CHIPS as u64) << CHIP_FRAC_BITS;

const _: () = assert!(
    (CA_CODE_CHIPS + 1).is_power_of_two(),
    "branchless `& CA_CODE_CHIPS` lookup relies on CA_CODE_CHIPS == 2^n - 1"
);

/// Received code and carrier phase of one satellite at a millisecond boundary.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Phase {
    /// Whole milliseconds of satellite GPS time (integer C/A code periods).
    pub millis: i64,
    /// Fractional part of the next C/A code period in `[0.0, 1.0)`.
    pub fraction: f64,
    /// Unwrapped L1 carrier phase in cycles.
    pub carrier: f64,
}

impl Phase {
    /// Computes the received signal phase arriving at GPS time `millis` ms.
    ///
    /// Splitting `-delays.code_delay_s() * 1e3` before adding to `millis` preserves
    /// sub-millisecond `f64` precision (since `millis` alone exceeds $10^{12}$).
    fn new(delays: &Delays, millis: i64) -> Self {
        let early = -delays.code_delay_s() * 1e3;
        Self {
            millis: millis + early.floor() as i64,
            fraction: early - early.floor(),
            carrier: -delays.carrier_delay_s() * L1_HZ,
        }
    }

    /// Number of C/A code periods elapsed from `self` to `end`.
    fn periods_to(&self, end: &Self) -> f64 {
        (end.millis - self.millis) as f64 + (end.fraction - self.fraction)
    }
}

/// Telemetry view of a satellite heard during the last simulation step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SatelliteView {
    /// Satellite PRN.
    pub prn: Prn,
    /// Topocentric look angles from the receiver (rad).
    pub look_angles: LookAngles,
    /// Vacuum geometric range from receiver to satellite (m).
    pub range_m: f64,
    /// Effective received carrier-to-noise density ratio (dB-Hz).
    pub cn0_db_hz: f64,
}

/// Stateful baseband synthesizer for a single GPS satellite.
#[derive(Debug)]
pub(crate) struct Channel {
    message: NavMessage,
    /// Previous ephemeris being faded out and the GPS millisecond when fade began.
    fading: Option<(Ephemeris, i64)>,
    /// BPSK C/A chip signs (`±1.0`), padded with one `0.0` tail slot for branchless indexing.
    code: [f32; CA_CODE_CHIPS + 1],
    /// Cached subframe and its absolute subframe count since GPS epoch.
    subframe: (i64, Subframe),
    /// Phase and telemetry from the end of the previous step, if visible.
    last: Option<(Phase, SatelliteView)>,
}

impl Channel {
    /// Creates a silent channel initialized at `millis` ms of GPS time.
    pub(crate) fn new(message: NavMessage, millis: i64) -> Self {
        let chips = message.ephemeris.prn.ca_code();
        let sign = |i| chips.get(i).map_or(0.0, |&chip| bit_sign(chip));
        let count = millis.div_euclid(SUBFRAME_MS);
        Self {
            code: std::array::from_fn(sign),
            subframe: (count, subframe_at(&message, count)),
            last: None,
            fading: None,
            message,
        }
    }

    pub(crate) fn prn(&self) -> Prn {
        self.message.ephemeris.prn
    }

    /// Transitions to a new broadcast ephemeris at a frame boundary (`millis` ms of GPS time).
    pub(crate) fn update(&mut self, ephemeris: &Ephemeris, millis: i64) {
        if *ephemeris != self.message.ephemeris {
            let old = std::mem::replace(&mut self.message.ephemeris, ephemeris.clone());
            self.fading = Some((old, millis));
        }
    }

    pub(crate) fn view(&self) -> Option<SatelliteView> {
        self.last.map(|(_, view)| view)
    }

    /// Evaluates the satellite observation at `position_ecef`, `epoch`, and `millis` ms of GPST,
    /// smoothly blending delays across ephemeris changeovers.
    pub(crate) fn observe(&self, position_ecef: Vec3, epoch: Epoch, millis: i64) -> Observation {
        let eval = |eph: &Ephemeris| eph.observe(&self.message.klobuchar, position_ecef, epoch);
        let new = eval(&self.message.ephemeris);
        match &self.fading {
            Some((old, start)) if millis < start + FADE_MS => {
                let t = smoothstep((millis - start) as f64 / FADE_MS as f64);
                let delays = eval(old).delays.lerp(&new.delays, t);
                Observation { delays, ..new }
            }
            _ => new,
        }
    }

    /// Advances channel state to `millis` ms of GPST, returning the `[start, end]` phase
    /// interval to synthesize when the satellite was visible at both endpoints.
    pub(crate) fn advance(
        &mut self,
        seen: &Observation,
        cn0_db_hz: Option<f64>,
        millis: i64,
    ) -> Option<[Phase; 2]> {
        let next = cn0_db_hz.map(|cn0_db_hz| {
            let view = SatelliteView {
                prn: self.prn(),
                look_angles: seen.look_angles,
                range_m: seen.delays.travel_s * SPEED_OF_LIGHT_MPS,
                cn0_db_hz,
            };
            (Phase::new(&seen.delays, millis), view)
        });
        let last = std::mem::replace(&mut self.last, next);
        Some([last?.0, next?.0])
    }

    /// Accumulates baseband I/Q samples across `[start, end]` into `i` and `q`.
    pub(crate) fn add(
        &mut self,
        [start, end]: [Phase; 2],
        amplitude: f32,
        i: &mut [f32],
        q: &mut [f32],
    ) {
        debug_assert_eq!(i.len(), q.len());
        let samples = i.len() as f64;
        let periods = start.periods_to(&end);
        let code_step = periods_to_fixed_chips(periods / samples);
        // A non-finite or large positive range jump can stall or reverse the code; skip
        // this step rather than dividing by zero in `div_ceil`.
        if !periods.is_finite() || !amplitude.is_finite() || code_step == 0 {
            return;
        }
        let mut tone = Tone {
            code: periods_to_fixed_chips(start.fraction),
            code_step,
            carrier: cycles_to_turns(start.carrier),
            carrier_step: cycles_to_turns((end.carrier - start.carrier) / samples),
        };
        let mut period = start.millis;
        let mut at = 0;
        while at < i.len() {
            let run = tone.samples_to_wrap().min(i.len() - at);
            let amplitude = amplitude * bit_sign(self.data_bit(period));
            let (i_slice, q_slice) = (&mut i[at..at + run], &mut q[at..at + run]);
            tone.add(&self.code, amplitude, i_slice, q_slice);
            at += run;
            period += i64::from(tone.advance(run));
        }
    }

    /// Returns the LNAV navigation bit (`0` or `1`) transmitted during `period` ms of GPST.
    fn data_bit(&mut self, period: i64) -> u8 {
        let count = period.div_euclid(SUBFRAME_MS);
        if self.subframe.0 != count {
            self.subframe = (count, subframe_at(&self.message, count));
        }
        let index = period.rem_euclid(SUBFRAME_MS) / BIT_MS;
        self.subframe.1.bit(index as usize)
    }
}

/// Encodes the subframe at absolute index `count` (6 s intervals since GPS epoch).
fn subframe_at(message: &NavMessage, count: i64) -> Subframe {
    let per_week = i64::from(SUBFRAMES_PER_WEEK);
    let week = u32::try_from(count.div_euclid(per_week)).unwrap_or(0);
    let subframe_of_week = u32::try_from(count.rem_euclid(per_week)).expect("non-negative rem");
    message.subframe(week, subframe_of_week)
}

/// Maps binary `0`/`1` to BPSK sign `+1.0`/`-1.0`.
fn bit_sign(bit: u8) -> f32 {
    1.0 - 2.0 * f32::from(bit)
}

/// Converts C/A code periods to fixed-point chip counts.
fn periods_to_fixed_chips(periods: f64) -> u64 {
    (periods * PERIOD_FIXED as f64).round() as u64
}

/// Wraps carrier cycles into fractional turns scaled by $2^{32}$.
fn cycles_to_turns(cycles: f64) -> u32 {
    (cycles.rem_euclid(1.0) * f64::powi(2.0, 32)).round() as u64 as u32
}

/// Scalar phase and per-sample increments for code and carrier NCOs.
struct Tone {
    code: u64,
    code_step: u64,
    carrier: u32,
    carrier_step: u32,
}

impl Tone {
    fn samples_to_wrap(&self) -> usize {
        usize::try_from(
            PERIOD_FIXED
                .saturating_sub(self.code)
                .div_ceil(self.code_step),
        )
        .unwrap_or(usize::MAX)
    }

    /// Advances by `samples` and returns `true` if the C/A code period wrapped.
    fn advance(&mut self, samples: usize) -> bool {
        self.code += self.code_step * samples as u64;
        self.carrier = self
            .carrier
            .wrapping_add(self.carrier_step.wrapping_mul(samples as u32));
        let wrapped = self.code >= PERIOD_FIXED;
        if wrapped {
            self.code -= PERIOD_FIXED;
        }
        wrapped
    }

    /// Accumulates samples that do not cross a C/A code period boundary.
    fn add(&self, code: &[f32; CA_CODE_CHIPS + 1], amplitude: f32, i: &mut [f32], q: &mut [f32]) {
        let mut block = SimdTone::new(self);
        let (i_chunks, i_rest) = i.as_chunks_mut();
        let (q_chunks, q_rest) = q.as_chunks_mut();
        for (i_chunk, q_chunk) in i_chunks.iter_mut().zip(q_chunks) {
            block.add(code, amplitude, i_chunk, q_chunk);
        }
        let (mut i_last, mut q_last) = ([0.0; LANES], [0.0; LANES]);
        block.add(code, amplitude, &mut i_last, &mut q_last);
        for (out, last) in i_rest.iter_mut().zip(i_last) {
            *out += last;
        }
        for (out, last) in q_rest.iter_mut().zip(q_last) {
            *out += last;
        }
    }
}

/// Auto-vectorizable `LANES`-wide NCO state.
struct SimdTone {
    code: [u64; LANES],
    code_step: u64,
    carrier: [u32; LANES],
    carrier_step: u32,
}

impl SimdTone {
    fn new(tone: &Tone) -> Self {
        Self {
            code: std::array::from_fn(|lane| tone.code + tone.code_step * lane as u64),
            code_step: tone.code_step * LANES as u64,
            carrier: std::array::from_fn(|lane| {
                let turned = tone.carrier_step.wrapping_mul(lane as u32);
                tone.carrier.wrapping_add(turned)
            }),
            carrier_step: tone.carrier_step.wrapping_mul(LANES as u32),
        }
    }

    #[inline(always)]
    fn add(
        &mut self,
        code: &[f32; CA_CODE_CHIPS + 1],
        amplitude: f32,
        i: &mut [f32; LANES],
        q: &mut [f32; LANES],
    ) {
        let mut chips = [0.0; LANES];
        for (chip, phase) in chips.iter_mut().zip(&mut self.code) {
            // Valid lanes stay below `CA_CODE_CHIPS`; unused tail lanes mask into the
            // zero-padded slot at `code[CA_CODE_CHIPS]`, avoiding a bounds check.
            *chip = code[(*phase >> CHIP_FRAC_BITS) as usize & CA_CODE_CHIPS];
            *phase = phase.wrapping_add(self.code_step);
        }
        for lane in 0..LANES {
            let (sin, cos) = sin_cos_turns(self.carrier[lane]);
            let chip = amplitude * chips[lane];
            i[lane] += chip * cos;
            q[lane] += chip * sin;
            self.carrier[lane] = self.carrier[lane].wrapping_add(self.carrier_step);
        }
    }
}

/// Branchless sine and cosine of an angle in units of $2^{-32}$ turns (accuracy ~`1e-4`).
#[inline(always)]
fn sin_cos_turns(turns: u32) -> (f32, f32) {
    const TO_RADIANS: f32 = std::f32::consts::PI / 2_147_483_648.0;
    let quadrant = turns.wrapping_add(1 << 29) >> 30;
    let x = turns.wrapping_sub(quadrant << 30) as i32 as f32 * TO_RADIANS;
    let x2 = x * x;
    let sin = (x * (1.0 + x2 * (-1.0 / 6.0 + x2 * (1.0 / 120.0)))).to_bits();
    let cos = (1.0 + x2 * (-0.5 + x2 * (1.0 / 24.0 - x2 * (1.0 / 720.0)))).to_bits();
    let swap = (sin ^ cos) & (quadrant & 1).wrapping_neg();
    let sin_sign = (quadrant & 2) << 30;
    let cos_sign = ((quadrant + 1) & 2) << 30;
    (
        f32::from_bits(sin ^ swap ^ sin_sign),
        f32::from_bits(cos ^ swap ^ cos_sign),
    )
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;
    use hifitime::TimeUnits;

    use super::*;
    use crate::reference;

    #[test]
    fn test_sin_cos() {
        for turns in (0..=u32::MAX).step_by(1_000_003) {
            let (sin, cos) = sin_cos_turns(turns);
            let angle = f64::from(turns) / f64::powi(2.0, 32) * std::f64::consts::TAU;
            assert_abs_diff_eq!(f64::from(sin), angle.sin(), epsilon = 1e-4);
            assert_abs_diff_eq!(f64::from(cos), angle.cos(), epsilon = 1e-4);
        }
    }

    fn before_changeover() -> (Channel, Ephemeris) {
        let broadcast = reference::broadcast();
        let mut ephemerides = broadcast.ephemerides.into_iter();
        let mut next = || ephemerides.find(|eph| eph.prn.get() == 24).unwrap();
        let message = NavMessage {
            ephemeris: next(),
            klobuchar: broadcast.klobuchar,
            utc: broadcast.utc,
            iono_page_interval: Default::default(),
        };
        (Channel::new(message, CHANGEOVER), next())
    }

    /// 01:00 on 2022-01-01, in milliseconds of GPS time.
    const CHANGEOVER: i64 = (2190 * 604_800 + 518_400 + 3_600) * 1_000;

    #[test]
    fn test_changeover_is_smooth() {
        let (mut channel, next) = before_changeover();
        let site = reference::load().site;
        let epoch =
            |millis: i64| Epoch::from_gpst_seconds(CHANGEOVER as f64 / 1e3) + millis.milliseconds();
        let delays = |channel: &Channel, millis| {
            let seen = channel.observe(site, epoch(millis), CHANGEOVER + millis);
            [seen.delays.code_delay_s(), seen.delays.carrier_delay_s()]
                .map(|delay| delay * SPEED_OF_LIGHT_MPS)
        };
        let before = [-2, -1, 0].map(|millis| delays(&channel, millis));
        channel.update(&next, CHANGEOVER);
        assert_eq!(delays(&channel, 0), before[2]);

        let mut seen = before.to_vec();
        seen.extend((1..10_100).map(|millis| delays(&channel, millis)));
        for window in seen.windows(3) {
            let [a, b, c] = [window[0], window[1], window[2]];
            let bends = [a[0] - 2.0 * b[0] + c[0], a[1] - 2.0 * b[1] + c[1]];
            assert!(bends.iter().all(|bend| bend.abs() < 1e-5), "{bends:?} m");
        }
        let direct = next
            .observe(&channel.message.klobuchar, site, epoch(10_000))
            .delays;
        assert_eq!(
            delays(&channel, 10_000)[0],
            direct.code_delay_s() * SPEED_OF_LIGHT_MPS
        );
    }

    #[test]
    fn test_message_changes_with_the_frame() {
        let (mut channel, next) = before_changeover();
        let last = channel.data_bit(CHANGEOVER - 70);
        let old = channel.message.clone();
        channel.update(&next, CHANGEOVER);
        let new = channel.message.clone();
        assert_ne!(old.ephemeris.iode, new.ephemeris.iode);
        assert_eq!(channel.data_bit(CHANGEOVER - 70), last);

        let count = CHANGEOVER / SUBFRAME_MS;
        for n in 0..3 {
            channel.data_bit(CHANGEOVER + n * SUBFRAME_MS);
            assert_eq!(channel.subframe.1, subframe_at(&new, count + n));
            assert_ne!(channel.subframe.1, subframe_at(&old, count + n));
        }
    }

    #[test]
    fn test_phase_splits_a_delay() {
        let delays = Delays {
            travel_s: 0.070_25,
            ..Default::default()
        };
        let phase = Phase::new(&delays, 1_000_000_000_000);
        assert_eq!(phase.millis, 999_999_999_929);
        assert_abs_diff_eq!(phase.fraction, 0.75, epsilon = 1e-12);
        assert_abs_diff_eq!(phase.carrier, -0.070_25 * L1_HZ, epsilon = 1e-6);
    }

    #[test]
    fn test_turns_wrap() {
        assert_eq!(cycles_to_turns(0.25), 1 << 30);
        assert_eq!(cycles_to_turns(-0.25), 3 << 30);
        assert_eq!(cycles_to_turns(12.5), 1 << 31);
        assert_eq!(cycles_to_turns(-1e-18), 0);
    }

    #[test]
    fn test_a_tone_wraps_once_a_period() {
        let mut tone = Tone {
            code: PERIOD_FIXED - 10,
            code_step: 4,
            carrier: 0,
            carrier_step: 0,
        };
        assert_eq!(tone.samples_to_wrap(), 3);
        assert!(!tone.advance(2));
        assert!(tone.advance(1));
        assert_eq!(tone.code, 2);
        tone.code = PERIOD_FIXED;
        assert_eq!(tone.samples_to_wrap(), 0);
        assert!(tone.advance(0));
    }

    #[test]
    fn test_huge_or_nan_delay_jump_does_not_panic() {
        let (mut channel, _) = before_changeover();
        let start = Phase {
            millis: CHANGEOVER,
            fraction: 0.25,
            carrier: 0.0,
        };
        for end in [
            Phase {
                millis: CHANGEOVER - 1,
                ..start
            },
            Phase {
                fraction: f64::NAN,
                ..start
            },
        ] {
            let (mut i, mut q) = ([0.0; 64], [0.0; 64]);
            channel.add([start, end], 100.0, &mut i, &mut q);
            assert_eq!(i, [0.0; 64]);
            assert_eq!(q, [0.0; 64]);
        }
    }
}
