//! One satellite's signal.

use crate::atmosphere::smooth;
use crate::ca_code::{CHIPS, ca_code};
use crate::consts::{L1_HZ, SPEED_OF_LIGHT};
use crate::geodesy::LookAngles;
use crate::lnav::{NavMessage, SUBFRAMES_PER_WEEK, Subframe};
use crate::observe::{Delays, Observation, observe};
use crate::{Ephemeris, Epoch, Prn, V3};

/// Milliseconds in a data bit, and in a subframe.
const BIT_MS: i64 = 20;
const SUBFRAME_MS: i64 = 6_000;
/// How long a signal takes to move onto a new ephemeris.
const FADE_MS: i64 = 10_000;
/// Samples worked on together, so that the compiler can vectorize.
const LANES: usize = 16;
/// Fraction bits of a chip count.
const CHIP_BITS: u32 = 32;
/// A code period, as a chip count.
const PERIOD: u64 = (CHIPS as u64) << CHIP_BITS;

/// Where a satellite's signal is, as received at one time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Phase {
    /// Milliseconds of the satellite's GPS time, which are code periods.
    pub millis: i64,
    /// The part of the next period passed, from 0 to 1.
    pub fraction: f64,
    /// Carrier cycles.
    pub carrier: f64,
}

impl Phase {
    /// The signal that arrives at `millis` of GPS time.
    ///
    /// The delay is split before it meets the milliseconds, which are too
    /// large to keep its fraction in one `f64`.
    fn new(delays: &Delays, millis: i64) -> Self {
        let early = -delays.code() * 1e3;
        Self {
            millis: millis + early.floor() as i64,
            fraction: early - early.floor(),
            carrier: -delays.carrier() * L1_HZ,
        }
    }

    /// Code periods from `self` to `end`.
    fn periods_to(&self, end: &Self) -> f64 {
        (end.millis - self.millis) as f64 + (end.fraction - self.fraction)
    }
}

/// A satellite as the antenna last heard it.
#[derive(Clone, Copy, Debug)]
pub struct SatelliteView {
    pub prn: Prn,
    pub look: LookAngles,
    /// The distance to it (m).
    pub range: f64,
    /// dB-Hz.
    pub cn0: f64,
}

/// A satellite and what it sends.
pub(crate) struct Channel {
    message: NavMessage,
    /// The ephemeris being left, and the millisecond of GPS time that began.
    fading: Option<(Ephemeris, i64)>,
    /// The code as signs, padded so that an index needs no bounds check.
    code: [f32; CHIPS + 1],
    /// The subframe being sent, and which one since GPS time began.
    subframe: (i64, Subframe),
    /// The signal at the end of the last step, if it was heard then.
    last: Option<(Phase, SatelliteView)>,
}

impl Channel {
    /// A satellite that has not been heard yet, at `millis` of GPS time.
    pub fn new(message: NavMessage, millis: i64) -> Self {
        let chips = ca_code(message.ephemeris.prn);
        let sign = |i| chips.get(i).map_or(0.0, |&chip| sign(chip));
        let count = millis.div_euclid(SUBFRAME_MS);
        Self {
            code: std::array::from_fn(sign),
            subframe: (count, subframe(&message, count)),
            last: None,
            fading: None,
            message,
        }
    }

    pub fn prn(&self) -> Prn {
        self.message.ephemeris.prn
    }

    /// Takes a new ephemeris at `millis` of GPS time, the start of a frame.
    ///
    /// The satellite is then still sending the last subframe of the frame
    /// before, which is cached, so its message changes as its frame does.
    pub fn update(&mut self, ephemeris: &Ephemeris, millis: i64) {
        if *ephemeris != self.message.ephemeris {
            let old = std::mem::replace(&mut self.message.ephemeris, ephemeris.clone());
            self.fading = Some((old, millis));
        }
    }

    pub fn view(&self) -> Option<SatelliteView> {
        self.last.map(|(_, view)| view)
    }

    /// The signal that arrives at `pos` at `t`, which is `millis` of GPS time.
    pub fn observe(&self, pos: &V3, t: Epoch, millis: i64) -> Observation {
        let from = |eph| observe(eph, &self.message.klobuchar, pos, t);
        let new = from(&self.message.ephemeris);
        match &self.fading {
            Some((old, start)) if millis < start + FADE_MS => {
                let part = smooth((millis - start) as f64 / FADE_MS as f64);
                let delays = from(old).delays.toward(&new.delays, part);
                Observation { delays, ..new }
            }
            _ => new,
        }
    }

    /// Moves on to `millis` of GPS time, when the signal is as `seen` and
    /// `cn0`, if it is heard. Returns the phases to send between, if it was
    /// heard before too.
    pub fn advance(
        &mut self,
        seen: &Observation,
        cn0: Option<f64>,
        millis: i64,
    ) -> Option<[Phase; 2]> {
        let next = cn0.map(|cn0| {
            let view = SatelliteView {
                prn: self.prn(),
                look: seen.look,
                range: seen.delays.travel * SPEED_OF_LIGHT,
                cn0,
            };
            (Phase::new(&seen.delays, millis), view)
        });
        let last = std::mem::replace(&mut self.last, next);
        Some([last?.0, next?.0])
    }

    /// Adds the signal from one phase to another.
    pub fn add(&mut self, [start, end]: [Phase; 2], amplitude: f32, i: &mut [f32], q: &mut [f32]) {
        let samples = i.len() as f64;
        let periods = start.periods_to(&end);
        let code_step = to_chips(periods / samples);
        // A non-finite or huge positive range jump can stall or reverse the
        // code; skip this step rather than dividing by zero in `div_ceil`.
        if !periods.is_finite() || !amplitude.is_finite() || code_step == 0 {
            return;
        }
        let mut tone = Tone {
            code: to_chips(start.fraction),
            code_step,
            carrier: to_turns(start.carrier),
            carrier_step: to_turns((end.carrier - start.carrier) / samples),
        };
        let mut period = start.millis;
        let mut at = 0;
        while at < i.len() {
            let run = tone.samples_to_wrap().min(i.len() - at);
            let amplitude = amplitude * sign(self.bit(period));
            let (i, q) = (&mut i[at..at + run], &mut q[at..at + run]);
            tone.add(&self.code, amplitude, i, q);
            at += run;
            period += i64::from(tone.advance(run));
        }
    }

    /// The data bit sent during a code period.
    fn bit(&mut self, period: i64) -> u8 {
        let count = period.div_euclid(SUBFRAME_MS);
        if self.subframe.0 != count {
            self.subframe = (count, subframe(&self.message, count));
        }
        let index = period.rem_euclid(SUBFRAME_MS) / BIT_MS;
        self.subframe.1.bit(index as usize)
    }
}

/// The subframe that is `count` after GPS time began.
fn subframe(message: &NavMessage, count: i64) -> Subframe {
    let per_week = i64::from(SUBFRAMES_PER_WEEK);
    let week = count.div_euclid(per_week) as u32;
    message.subframe(week, count.rem_euclid(per_week) as u32)
}

/// The sign that sends a bit or a chip.
fn sign(bit: u8) -> f32 {
    1.0 - 2.0 * f32::from(bit)
}

/// Code periods as a chip count.
fn to_chips(periods: f64) -> u64 {
    (periods * PERIOD as f64).round() as u64
}

/// Cycles as a fraction of a turn, in units of 2⁻³² turns.
fn to_turns(cycles: f64) -> u32 {
    (cycles.rem_euclid(1.0) * f64::powi(2.0, 32)).round() as u64 as u32
}

/// A code and carrier, and how far each advances in a sample.
struct Tone {
    code: u64,
    code_step: u64,
    carrier: u32,
    carrier_step: u32,
}

impl Tone {
    fn samples_to_wrap(&self) -> usize {
        PERIOD.saturating_sub(self.code).div_ceil(self.code_step) as usize
    }

    /// Moves on by `samples`, and returns whether the code wrapped.
    fn advance(&mut self, samples: usize) -> bool {
        self.code += self.code_step * samples as u64;
        self.carrier = self
            .carrier
            .wrapping_add(self.carrier_step.wrapping_mul(samples as u32));
        let wrapped = self.code >= PERIOD;
        if wrapped {
            self.code -= PERIOD;
        }
        wrapped
    }

    /// Adds samples that do not reach the code's end.
    fn add(&self, code: &[f32; CHIPS + 1], amplitude: f32, i: &mut [f32], q: &mut [f32]) {
        let mut block = Block::new(self);
        let (i, i_rest) = i.as_chunks_mut();
        let (q, q_rest) = q.as_chunks_mut();
        for (i, q) in i.iter_mut().zip(q) {
            block.add(code, amplitude, i, q);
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

/// A tone at each of the next samples.
struct Block {
    code: [u64; LANES],
    code_step: u64,
    carrier: [u32; LANES],
    carrier_step: u32,
}

impl Block {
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

    /// Adds these samples, and moves on to the next.
    #[inline(always)]
    fn add(
        &mut self,
        code: &[f32; CHIPS + 1],
        amplitude: f32,
        i: &mut [f32; LANES],
        q: &mut [f32; LANES],
    ) {
        let mut chips = [0.0; LANES];
        for (chip, phase) in chips.iter_mut().zip(&mut self.code) {
            // Valid lanes stay below `CHIPS`; unused tail lanes wrap into the
            // zero-padded slot at `code[CHIPS]`, avoiding a bounds check.
            *chip = code[(*phase >> CHIP_BITS) as usize & CHIPS];
            *phase = phase.wrapping_add(self.code_step);
        }
        for lane in 0..LANES {
            let (sin, cos) = sin_cos(self.carrier[lane]);
            let chip = amplitude * chips[lane];
            i[lane] += chip * cos;
            q[lane] += chip * sin;
            self.carrier[lane] = self.carrier[lane].wrapping_add(self.carrier_step);
        }
    }
}

/// The sine and cosine of an angle in units of 2⁻³² turns, to about 1e-4.
///
/// It has no branches, so that it vectorizes.
#[inline(always)]
fn sin_cos(turns: u32) -> (f32, f32) {
    const TO_RADIANS: f32 = std::f32::consts::PI / 2_147_483_648.0;
    let quadrant = turns.wrapping_add(1 << 29) >> 30;
    let x = turns.wrapping_sub(quadrant << 30) as i32 as f32 * TO_RADIANS;
    let x2 = x * x;
    let sin = (x * (1.0 + x2 * (-1.0 / 6.0 + x2 * (1.0 / 120.0)))).to_bits();
    let cos = (1.0 + x2 * (-0.5 + x2 * (1.0 / 24.0 - x2 * (1.0 / 720.0)))).to_bits();
    // Odd quadrants swap the two, and the sign bits follow the quadrant.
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
            let (sin, cos) = sin_cos(turns);
            let angle = f64::from(turns) / f64::powi(2.0, 32) * std::f64::consts::TAU;
            assert_abs_diff_eq!(f64::from(sin), angle.sin(), epsilon = 1e-4);
            assert_abs_diff_eq!(f64::from(cos), angle.cos(), epsilon = 1e-4);
        }
    }

    /// PRN 24's channel just before its second ephemeris, and that ephemeris.
    fn before_changeover() -> (Channel, Ephemeris) {
        let broadcast = reference::broadcast();
        let mut ephemerides = broadcast.ephemerides.into_iter();
        let mut next = || ephemerides.find(|eph| eph.prn.get() == 24).unwrap();
        let message = NavMessage {
            ephemeris: next(),
            klobuchar: broadcast.klobuchar,
            utc: broadcast.utc,
            iono_page: Default::default(),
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
            let seen = channel.observe(&site, epoch(millis), CHANGEOVER + millis);
            [seen.delays.code(), seen.delays.carrier()].map(|delay| delay * SPEED_OF_LIGHT)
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
        let direct = observe(&next, &channel.message.klobuchar, &site, epoch(10_000)).delays;
        assert_eq!(delays(&channel, 10_000)[0], direct.code() * SPEED_OF_LIGHT);
    }

    #[test]
    fn test_message_changes_with_the_frame() {
        let (mut channel, next) = before_changeover();
        // The last of the old frame is on its way when the new one starts.
        let last = channel.bit(CHANGEOVER - 70);
        let old = channel.message.clone();
        channel.update(&next, CHANGEOVER);
        let new = channel.message.clone();
        assert_ne!(old.ephemeris.iode, new.ephemeris.iode);
        assert_eq!(channel.bit(CHANGEOVER - 70), last);

        let count = CHANGEOVER / SUBFRAME_MS;
        for n in 0..3 {
            channel.bit(CHANGEOVER + n * SUBFRAME_MS);
            assert_eq!(channel.subframe.1, subframe(&new, count + n));
            assert_ne!(channel.subframe.1, subframe(&old, count + n));
        }
    }

    #[test]
    fn test_phase_splits_a_delay() {
        let delays = Delays {
            travel: 0.070_25,
            clock: 0.0,
            troposphere: 0.0,
            ionosphere: 0.0,
            error: 0.0,
        };
        let phase = Phase::new(&delays, 1_000_000_000_000);
        assert_eq!(phase.millis, 999_999_999_929);
        assert_abs_diff_eq!(phase.fraction, 0.75, epsilon = 1e-12);
        assert_abs_diff_eq!(phase.carrier, -0.070_25 * L1_HZ, epsilon = 1e-6);
    }

    #[test]
    fn test_turns_wrap() {
        assert_eq!(to_turns(0.25), 1 << 30);
        assert_eq!(to_turns(-0.25), 3 << 30);
        assert_eq!(to_turns(12.5), 1 << 31);
        assert_eq!(to_turns(-1e-18), 0);
    }

    #[test]
    fn test_a_tone_wraps_once_a_period() {
        let mut tone = Tone {
            code: PERIOD - 10,
            code_step: 4,
            carrier: 0,
            carrier_step: 0,
        };
        assert_eq!(tone.samples_to_wrap(), 3);
        assert!(!tone.advance(2));
        assert!(tone.advance(1));
        assert_eq!(tone.code, 2);
        tone.code = PERIOD;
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
