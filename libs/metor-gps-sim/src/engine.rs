//! The whole sky's signal, one millisecond at a time.

use hifitime::{TimeScale, TimeUnits};

use crate::channel::{Channel, SatelliteView};
use crate::consts::SPEED_OF_LIGHT;
use crate::geodesy::Geodetic;
use crate::iq::Iq16;
use crate::lnav::{IonoPageInterval, NavMessage};
use crate::noise::{DEVIATION, Noise};
use crate::{Antenna, Broadcast, Epoch, Faults, Prn, V3, VehicleState};

/// Samples a second.
pub const SAMPLE_RATE: usize = 4_000_000;
/// Samples in the millisecond each step fills.
pub const STEP_SAMPLES: usize = SAMPLE_RATE / 1_000;
/// The signal's mean power against full scale (dBFS), with noise. Without,
/// it is far less.
pub const SIGNAL_DBFS: f64 = -21.3;

const _: () = assert!(
    SAMPLE_RATE == metor_sdr::SAMPLE_RATE && STEP_SAMPLES == metor_sdr::BLOCK_SAMPLES,
    "a step must be a radio's block"
);

#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// How often the ionosphere's terms are sent.
    pub iono_page: IonoPageInterval,
    /// How far above the Earth's edge (rad) a satellite must be.
    pub elevation_mask: f64,
    pub antenna: Antenna,
    /// A satellite's C/N0 at 0 dBi (dB-Hz).
    pub cn0: f64,
    /// The noise's seed, or none for no noise.
    pub noise: Option<u64>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            iono_page: IonoPageInterval::default(),
            elevation_mask: 5f64.to_radians(),
            antenna: Antenna::isotropic(),
            cn0: 45.0,
            noise: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum EngineError {
    #[error("the start, {0}, is not on a millisecond of GPS time")]
    OffMillisecond(Epoch),
    #[error("no satellite is in view with an ephemeris for the start")]
    NoSatellites,
    #[error("a step fills {STEP_SAMPLES} samples, not {0}")]
    BufferLength(usize),
}

/// Milliseconds in a frame of the message.
const FRAME_MS: i64 = 30_000;

/// Makes the signal a receiver would hear.
pub struct Engine {
    antenna: Antenna,
    elevation_mask: f64,
    cn0: f64,
    noise: Option<Noise>,
    iono_page: IonoPageInterval,
    broadcast: Broadcast,
    /// In order of PRN, with none for a satellite that has no ephemeris.
    channels: Vec<Option<Channel>>,
    /// The end of the last step, and that in milliseconds of GPS time.
    ///
    /// An `Epoch` holds whole nanoseconds, and one is more than a cycle of the
    /// carrier, so this only ever moves by whole milliseconds.
    now: Epoch,
    millis: i64,
    i: Vec<f32>,
    q: Vec<f32>,
}

impl Engine {
    /// Starts at `start`, which the first step follows.
    pub fn new(
        config: &EngineConfig,
        broadcast: &Broadcast,
        start: Epoch,
        state: &VehicleState,
    ) -> Result<Self, EngineError> {
        let now = start.to_time_scale(TimeScale::GPST);
        let millis = whole_millis(now).ok_or(EngineError::OffMillisecond(start))?;
        let mut engine = Self {
            antenna: config.antenna.clone(),
            elevation_mask: config.elevation_mask,
            cn0: config.cn0,
            noise: config.noise.map(Noise::new),
            iono_page: config.iono_page,
            broadcast: broadcast.clone(),
            channels: vec![],
            now,
            millis,
            i: vec![0.0; STEP_SAMPLES],
            q: vec![0.0; STEP_SAMPLES],
        };
        engine.channels = Prn::all()
            .map(|prn| {
                engine
                    .broadcast
                    .nearest(prn, engine.now)
                    .map(|eph| engine.channel(eph))
            })
            .collect();
        if !engine.any_in_view(state) {
            return Err(EngineError::NoSatellites);
        }
        engine.add_satellites(state, &Faults::default(), false);
        Ok(engine)
    }

    /// The satellites heard at the end of the last step.
    pub fn sky(&self) -> impl Iterator<Item = SatelliteView> {
        self.channels.iter().flatten().filter_map(Channel::view)
    }

    /// Fills the next millisecond, which ends with the vehicle at `end`.
    pub fn step(
        &mut self,
        end: &VehicleState,
        faults: &Faults,
        iq: &mut [Iq16],
    ) -> Result<(), EngineError> {
        if iq.len() != STEP_SAMPLES {
            return Err(EngineError::BufferLength(iq.len()));
        }
        self.now += 1.milliseconds();
        self.millis += 1;
        if self.millis % FRAME_MS == 0 {
            self.update_ephemerides();
        }
        if faults.mute {
            self.add_satellites(end, faults, false);
            iq.fill(Iq16::default());
            return Ok(());
        }
        self.fill_background();
        self.add_satellites(end, faults, true);
        for ((out, &i), &q) in iq.iter_mut().zip(&self.i).zip(&self.q) {
            *out = Iq16 {
                i: to_sample(i),
                q: to_sample(q),
            };
        }
        Ok(())
    }

    /// Advances each satellite to `end`, synthesizing IQ when `synthesize` is true.
    fn add_satellites(&mut self, end: &VehicleState, faults: &Faults, synthesize: bool) {
        let pose = self.antenna.pose(end);
        let lowest = self.lowest_elevation(&pose.pos);
        for channel in self.channels.iter_mut().flatten() {
            let fault = faults.satellite(channel.prn());
            let mut seen = channel.observe(&pose.pos, self.now, self.millis);
            seen.delays.error = (faults.clock + fault.range) / SPEED_OF_LIGHT;
            let in_view = seen.look.elevation >= lowest;
            let gain = self
                .antenna
                .gain(&pose, &seen.line)
                .filter(|_| in_view && !fault.silent);
            let cn0 = gain.map(|gain| self.cn0 + gain + fault.cn0);
            if let (Some(phases), Some(cn0)) = (channel.advance(&seen, cn0, self.millis), cn0)
                && synthesize
            {
                channel.add(phases, amplitude(cn0), &mut self.i, &mut self.q);
            }
        }
    }

    fn any_in_view(&self, state: &VehicleState) -> bool {
        let pos = self.antenna.pose(state).pos;
        let lowest = self.lowest_elevation(&pos);
        let elevation = |channel: &Channel| {
            let seen = channel.observe(&pos, self.now, self.millis);
            seen.look.elevation
        };
        let mut channels = self.channels.iter().flatten();
        channels.any(|channel| elevation(channel) >= lowest)
    }

    /// A channel for `ephemeris`.
    fn channel(&self, ephemeris: &crate::Ephemeris) -> Channel {
        let message = NavMessage {
            ephemeris: ephemeris.clone(),
            klobuchar: self.broadcast.klobuchar,
            utc: self.broadcast.utc,
            iono_page: self.iono_page,
        };
        Channel::new(message, self.millis)
    }

    /// Gives each satellite the ephemeris for the frame that starts now.
    fn update_ephemerides(&mut self) {
        for prn in Prn::all() {
            let ephemeris = self.broadcast.nearest(prn, self.now);
            let next = match (ephemeris, &mut self.channels[prn.index()]) {
                (Some(ephemeris), Some(channel)) => {
                    channel.update(ephemeris, self.millis);
                    continue;
                }
                (Some(ephemeris), None) => Some(self.channel(ephemeris)),
                (None, _) => None,
            };
            self.channels[prn.index()] = next;
        }
    }

    /// The elevation (rad) that a satellite must reach to be in view.
    fn lowest_elevation(&self, pos: &V3) -> f64 {
        Geodetic::from_ecef(pos).earths_edge() + self.elevation_mask
    }

    /// Fills the samples with what is heard when no satellite is.
    fn fill_background(&mut self) {
        for samples in [&mut self.i, &mut self.q] {
            match &mut self.noise {
                Some(noise) => noise.fill(samples),
                None => samples.fill(0.0),
            }
        }
    }
}

/// The amplitude that stands out from the noise by `cn0` (dB-Hz).
fn amplitude(cn0: f64) -> f32 {
    let ratio = f64::powf(10.0, cn0 / 10.0) * 2.0 / SAMPLE_RATE as f64;
    DEVIATION * ratio.sqrt() as f32
}

/// Rounds to the nearest sample, or the largest of its sign.
fn to_sample(value: f32) -> i16 {
    (value + 0.5f32.copysign(value)) as i16
}

/// Milliseconds since GPS time began, if `t` is a whole one.
fn whole_millis(t: Epoch) -> Option<i64> {
    let nanos = t.to_gpst_duration().total_nanoseconds();
    let whole = nanos % 1_000_000 == 0;
    whole.then(|| i64::try_from(nanos / 1_000_000).ok())?
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;
    use crate::antenna::GainPattern;
    use crate::ca_code::{CHIPS, ca_code};
    use crate::consts::L1_HZ;
    use crate::observe::observe;
    use crate::{Quat, reference};

    const STILL: [f64; 3] = [0.0; 3];
    const ORBITAL: [f64; 3] = [5_000.0, -4_000.0, 4_000.0];
    /// The sum of a whole step's samples, perfectly despread.
    fn full() -> f64 {
        STEP_SAMPLES as f64 * f64::from(amplitude(45.0))
    }

    fn state(pos_ecef: V3) -> VehicleState {
        VehicleState {
            pos_ecef,
            body_to_ecef: Quat::identity(),
        }
    }

    fn engine(start: Epoch) -> Result<Engine, EngineError> {
        let state = state(reference::load().site);
        Engine::new(
            &EngineConfig::default(),
            &reference::broadcast(),
            start,
            &state,
        )
    }

    /// A receiver on a straight line, hearing one satellite.
    struct Run {
        engine: Engine,
        message: NavMessage,
        start: Epoch,
        site: V3,
        velocity: V3,
        attitude: Quat,
        faults: Faults,
        /// The delay (s) that faults add, after each step.
        errors: Vec<f64>,
        steps: usize,
    }

    impl Run {
        fn new(velocity: [f64; 3]) -> Self {
            Self::with(velocity, EngineConfig::default())
        }

        fn with(velocity: [f64; 3], config: EngineConfig) -> Self {
            let mut broadcast = reference::broadcast();
            broadcast.ephemerides.retain(|eph| eph.prn.get() == 24);
            let reference::Reference { time, site, .. } = reference::load();
            Self {
                engine: Engine::new(&config, &broadcast, time, &state(site)).unwrap(),
                message: NavMessage {
                    ephemeris: broadcast.ephemerides[0].clone(),
                    klobuchar: broadcast.klobuchar,
                    utc: broadcast.utc,
                    iono_page: config.iono_page,
                },
                start: time,
                site,
                velocity: V3::from_buf(velocity),
                attitude: Quat::identity(),
                faults: Faults::default(),
                errors: vec![0.0],
                steps: 0,
            }
        }

        fn position(&self, step: usize) -> V3 {
            self.site + self.velocity * (step as f64 * 1e-3)
        }

        fn step(&mut self) -> Vec<Iq16> {
            self.steps += 1;
            let fault = self.faults.satellite(self.message.ephemeris.prn);
            self.errors
                .push((self.faults.clock + fault.range) / SPEED_OF_LIGHT);
            let mut iq = vec![Iq16::default(); STEP_SAMPLES];
            let end = VehicleState {
                body_to_ecef: self.attitude,
                ..state(self.position(self.steps))
            };
            self.engine.step(&end, &self.faults, &mut iq).unwrap();
            iq
        }

        /// The code's and carrier's delays (s) after some steps.
        fn delays(&self, step: usize) -> [f64; 2] {
            let t = self.start + (step as i64).milliseconds();
            let NavMessage {
                ephemeris,
                klobuchar,
                ..
            } = &self.message;
            let delays = observe(ephemeris, klobuchar, &self.position(step), t).delays;
            let error = self.errors[step];
            [delays.code(), delays.carrier()].map(|delay| delay + error)
        }

        /// The last step's samples despread by a receiver that knows the
        /// delays, with its code `late` chips: the sums before and after the
        /// code wraps.
        fn despread(&self, iq: &[Iq16], late: f64) -> [Sum; 2] {
            let [code, carrier] = self.delays(self.steps - 1);
            let [code_end, carrier_end] = self.delays(self.steps);
            let replica = ca_code(self.message.ephemeris.prn);
            let mut sums = [Sum::default(); 2];
            for (n, sample) in iq.iter().enumerate() {
                let part = n as f64 / iq.len() as f64;
                let periods = part - 1e3 * (code + (code_end - code) * part);
                let wrapped = periods.floor() > (-1e3 * code).floor();
                let chip = (periods * CHIPS as f64 - late).rem_euclid(CHIPS as f64);
                let turns = L1_HZ * (carrier + (carrier_end - carrier) * part);
                sums[usize::from(wrapped)].add(sample, replica[chip as usize], turns);
            }
            sums
        }

        /// The data bits on either side of the last step's wrap.
        fn bits(&self) -> [u8; 2] {
            let [code, _] = self.delays(self.steps - 1);
            let start = whole_millis(self.start).unwrap() + self.steps as i64 - 1;
            let period = start + (-1e3 * code).floor() as i64;
            [period, period + 1].map(|period| {
                let (week, millis) = (period / 604_800_000, period % 604_800_000);
                let subframe = self.message.subframe(week as u32, (millis / 6_000) as u32);
                subframe.bit((millis % 6_000 / 20) as usize)
            })
        }
    }

    #[derive(Clone, Copy, Debug, Default)]
    struct Sum {
        samples: usize,
        re: f64,
        im: f64,
    }

    impl Sum {
        /// Adds a sample with its chip and its carrier, in `turns`, removed.
        fn add(&mut self, sample: &Iq16, chip: u8, turns: f64) {
            let sign = 1.0 - 2.0 * f64::from(chip);
            let (sin, cos) = (turns * TAU).sin_cos();
            let (i, q) = (f64::from(sample.i), f64::from(sample.q));
            self.samples += 1;
            self.re += sign * (i * cos - q * sin);
            self.im += sign * (i * sin + q * cos);
        }
    }

    #[test]
    fn test_code_peaks_only_where_it_should() {
        for velocity in [STILL, ORBITAL] {
            let mut run = Run::new(velocity);
            let iq = run.step();
            let power = |late: usize| {
                let [a, b] = run.despread(&iq, late as f64);
                a.re.hypot(a.im) + b.re.hypot(b.im)
            };
            assert!(power(0) > 0.98 * full(), "{}", power(0) / full());
            for late in (2..CHIPS - 1).step_by(7) {
                assert!(
                    power(late) < 0.2 * full(),
                    "{late}: {}",
                    power(late) / full()
                );
            }
        }
    }

    /// The carrier and code stay where the delays put them, so they are
    /// continuous, and what is left is the message.
    #[test]
    fn test_signal_carries_the_message() {
        for velocity in [STILL, ORBITAL] {
            let mut run = Run::new(velocity);
            let mut seen = [0; 2];
            for _ in 0..500 {
                let iq = run.step();
                let sums = run.despread(&iq, 0.0);
                for (sum, bit) in sums.into_iter().zip(run.bits()) {
                    let full = sum.samples as f64 * f64::from(amplitude(45.0));
                    let expected = full * (1.0 - 2.0 * f64::from(bit));
                    let slack = 0.02 * full + 10.0 * f64::from(amplitude(45.0));
                    assert!((sum.re - expected).abs() < slack, "{sum:?}");
                    assert!(sum.im.abs() < slack, "{sum:?}");
                    seen[usize::from(bit)] += 1;
                }
            }
            assert!(seen[0] > 100 && seen[1] > 100, "{seen:?}");
        }
    }

    #[test]
    fn test_cn0_is_the_target() {
        for cn0 in [35.0, 45.0, 55.0] {
            let config = EngineConfig {
                cn0,
                noise: Some(1),
                ..Default::default()
            };
            let mut run = Run::with(STILL, config);
            let (mut signal, mut noise, mut samples) = (0.0, 0.0, 0.0);
            for _ in 0..1000 {
                let iq = run.step();
                for (sum, bit) in run.despread(&iq, 0.0).into_iter().zip(run.bits()) {
                    signal += sum.re * (1.0 - 2.0 * f64::from(bit));
                    noise += sum.im * sum.im;
                    samples += sum.samples as f64;
                }
            }
            let ratio = (signal / samples).powi(2) / (2.0 * noise / samples);
            let found = 10.0 * (ratio * SAMPLE_RATE as f64).log10();
            assert!((found - cn0).abs() < 0.5, "{found} for {cn0}");
        }
    }

    #[test]
    fn test_gain_adds_to_cn0() {
        let change = f64::from(amplitude(51.0) / amplitude(45.0));
        assert!((change - 1.995).abs() < 1e-3, "{change}");
    }

    #[test]
    fn test_samples_saturate() {
        assert_eq!([1.6, -1.6, 0.4].map(to_sample), [2, -2, 0]);
        assert_eq!([1e6, -1e6].map(to_sample), [i16::MAX, i16::MIN]);
    }

    #[test]
    fn test_a_satellite_resumes_where_it_should() {
        let hemisphere = GainPattern::new(vec![(0.0, 0.0), (TAU / 4.0, 0.0)]).unwrap();
        let up = reference::load().site;
        let config = EngineConfig {
            antenna: Antenna::new(V3::from_buf([0.0; 3]), up, hemisphere).unwrap(),
            ..Default::default()
        };
        let mut run = Run::with(ORBITAL, config);
        let [x, y, _] = up.into_buf();
        run.attitude = Quat::from_axis_angle(V3::from_buf([-y, x, 0.0]), TAU / 2.0);
        for _ in 0..50 {
            run.step();
        }
        run.attitude = Quat::identity();
        let silent = run.step();
        assert!(silent.iter().all(|sample| *sample == Iq16::default()));
        let iq = run.step();
        for (sum, bit) in run.despread(&iq, 0.0).into_iter().zip(run.bits()) {
            let full = sum.samples as f64 * f64::from(amplitude(45.0));
            assert!(
                sum.re * (1.0 - 2.0 * f64::from(bit)) > 0.97 * full,
                "{sum:?}"
            );
        }
    }

    #[test]
    fn test_orbit_hears_all_that_clears_the_earth() {
        let reference = reference::load();
        let mut site = Geodetic::from_ecef(&reference.site);
        site.altitude = 400e3;
        let pos = site.to_ecef();
        let (config, broadcast) = (EngineConfig::default(), reference::broadcast());
        let engine = Engine::new(&config, &broadcast, reference.time, &state(pos)).unwrap();
        let heard: Vec<SatelliteView> = engine.sky().collect();
        assert!(heard.iter().any(|view| view.look.elevation < 0.0));

        for prn in Prn::all() {
            let Some(eph) = broadcast.nearest(prn, reference.time) else {
                continue;
            };
            let seen = observe(eph, &broadcast.klobuchar, &pos, reference.time);
            // How near the path comes to the Earth's center.
            let radius: f64 = pos.norm().into_buf();
            let nearest = radius * seen.look.elevation.cos();
            let blocked = seen.look.elevation < 0.0 && nearest < 6_371e3;
            let is_heard = heard.iter().any(|view| view.prn == prn);
            assert!(!(blocked && is_heard), "{prn:?} is through the Earth");
            assert!(seen.look.elevation < 0.0 || is_heard, "{prn:?} is missing");
        }
    }

    #[test]
    fn test_a_satellite_without_an_ephemeris_falls_silent() {
        let mut broadcast = reference::broadcast();
        // PRN 24's last is two hours old a millisecond after the start.
        let toe = broadcast.ephemerides[0].toe;
        broadcast
            .ephemerides
            .retain(|eph| eph.prn.get() != 24 || eph.toe == toe);
        let site = state(reference::load().site);
        let start = toe + 2.hours();
        let mut engine = Engine::new(&EngineConfig::default(), &broadcast, start, &site).unwrap();
        assert!(engine.channels[23].is_some());
        let mut iq = vec![Iq16::default(); STEP_SAMPLES];
        engine.millis += FRAME_MS - 1;
        engine.now += (FRAME_MS - 1).milliseconds();
        engine.step(&site, &Faults::default(), &mut iq).unwrap();
        assert!(engine.channels[23].is_none());
    }

    /// A millisecond of the whole sky, after nine more.
    fn with_faults(noise: Option<u64>, faults: &Faults) -> Vec<Iq16> {
        let reference = reference::load();
        let site = state(reference.site);
        let config = EngineConfig {
            noise,
            ..Default::default()
        };
        let broadcast = reference::broadcast();
        let mut engine = Engine::new(&config, &broadcast, reference.time, &site).unwrap();
        let mut iq = vec![Iq16::default(); STEP_SAMPLES];
        for _ in 0..10 {
            engine.step(&site, faults, &mut iq).unwrap();
        }
        iq
    }

    #[test]
    fn test_a_silent_satellite_leaves_the_rest() {
        let prn = Prn::new(24).unwrap();
        let mut silent = Faults::default();
        silent.satellite_mut(prn).silent = true;
        let mut alone = Run::new(STILL);
        for _ in 0..9 {
            alone.step();
        }
        let sums = with_faults(None, &silent).into_iter().zip(alone.step());
        for (all, (rest, one)) in with_faults(None, &Faults::default()).into_iter().zip(sums) {
            // Each was rounded on its own.
            assert!((all.i - rest.i - one.i).abs() <= 2);
            assert!((all.q - rest.q - one.q).abs() <= 2);
        }
    }

    #[test]
    fn test_muting_silences_noise_too() {
        let mut faults = Faults::default();
        let is_silent = |iq: Vec<Iq16>| iq.iter().all(|sample| *sample == Iq16::default());
        assert!(!is_silent(with_faults(Some(1), &faults)));
        faults.mute = true;
        assert!(is_silent(with_faults(Some(1), &faults)));
    }

    #[test]
    fn test_a_weak_satellite_is_weaker() {
        let mut run = Run::new(STILL);
        run.faults.satellite_mut(Prn::new(24).unwrap()).cn0 = -6.0;
        let iq = run.step();
        let [a, b] = run.despread(&iq, 0.0);
        let ratio = (a.re.abs() + b.re.abs()) / full();
        assert!((ratio - 0.501).abs() < 0.02, "{ratio}");
        assert!((run.engine.sky().next().unwrap().cn0 - 39.0).abs() < 1e-9);
    }

    /// Ramps up an error by 100 m/s, from the satellite or from all.
    #[test]
    fn test_range_errors_ramp_smoothly() {
        for from_clock in [true, false] {
            let mut run = Run::new(ORBITAL);
            for n in 1..=100 {
                let error = f64::from(n) * 0.1;
                match from_clock {
                    true => run.faults.clock = error,
                    false => run.faults.satellite_mut(Prn::new(24).unwrap()).range = error,
                }
                let iq = run.step();
                for (sum, bit) in run.despread(&iq, 0.0).into_iter().zip(run.bits()) {
                    let full = sum.samples as f64 * f64::from(amplitude(45.0));
                    let found = sum.re * (1.0 - 2.0 * f64::from(bit));
                    let slack = 10.0 * f64::from(amplitude(45.0));
                    assert!(found > 0.97 * full - slack, "{sum:?} at {error} m");
                }
            }
        }
    }

    #[test]
    fn test_turning_over_silences_the_sky() {
        let reference = reference::load();
        let [x, y, _] = reference.site.into_buf();
        let up = reference.site;
        let hemisphere = GainPattern::new(vec![(0.0, 0.0), (TAU / 4.0, 0.0)]).unwrap();
        let config = EngineConfig {
            antenna: Antenna::new(V3::from_buf([0.0; 3]), up, hemisphere).unwrap(),
            ..Default::default()
        };
        let upright = state(reference.site);
        let start = reference.time;
        let mut engine = Engine::new(&config, &reference::broadcast(), start, &upright).unwrap();
        let mut iq = vec![Iq16::default(); STEP_SAMPLES];

        engine.step(&upright, &Faults::default(), &mut iq).unwrap();
        assert!(iq.iter().any(|sample| *sample != Iq16::default()));
        let over = VehicleState {
            body_to_ecef: Quat::from_axis_angle(V3::from_buf([-y, x, 0.0]), TAU / 2.0),
            ..upright
        };
        engine.step(&over, &Faults::default(), &mut iq).unwrap();
        assert!(iq.iter().all(|sample| *sample == Iq16::default()));
    }

    #[test]
    fn test_every_satellite_in_view_is_heard() {
        let reference = reference::load();
        let engine = engine(reference.time).unwrap();
        let heard: Vec<u8> = engine.sky().map(|view| view.prn.get()).collect();
        // All those gps-sdr-sim sees but the unhealthy 28.
        assert_eq!(heard, [5, 10, 12, 13, 14, 15, 18, 23, 24]);
    }

    #[test]
    fn test_runs_repeat() {
        let run = || {
            let reference = reference::load();
            let mut engine = engine(reference.time).unwrap();
            let mut iq = vec![Iq16::default(); STEP_SAMPLES];
            for _ in 0..20 {
                engine
                    .step(&state(reference.site), &Faults::default(), &mut iq)
                    .unwrap();
            }
            iq
        };
        let samples = run();
        assert!(samples == run());
        assert!(samples.iter().any(|sample| *sample != Iq16::default()));
    }

    #[test]
    fn test_bad_inputs_are_errors() {
        let reference = reference::load();
        let off = reference.time + 1.microseconds();
        assert_eq!(engine(off).err(), Some(EngineError::OffMillisecond(off)));
        let stale = reference.time + 1.days();
        assert_eq!(engine(stale).err(), Some(EngineError::NoSatellites));

        let mut engine = engine(reference.time).unwrap();
        let mut short = vec![Iq16::default(); 10];
        let error = engine.step(&state(reference.site), &Faults::default(), &mut short);
        assert_eq!(error, Err(EngineError::BufferLength(10)));
    }

    #[test]
    fn test_the_signal_is_at_its_stated_level() {
        let amplitude = f64::from(DEVIATION) * 2f64.sqrt();
        let against_full_scale = 20.0 * (amplitude / 32_768.0).log10();
        approx::assert_abs_diff_eq!(SIGNAL_DBFS, against_full_scale, epsilon = 0.05);

        let config = EngineConfig {
            noise: Some(1),
            ..Default::default()
        };
        let reference::Reference { time, site, .. } = reference::load();
        let state = VehicleState {
            pos_ecef: site,
            body_to_ecef: Quat::identity(),
        };
        let mut engine = Engine::new(&config, &reference::broadcast(), time, &state).unwrap();
        let mut iq = vec![Iq16::default(); STEP_SAMPLES];
        engine.step(&state, &Faults::default(), &mut iq).unwrap();
        // The satellites add a little to the noise.
        let level = metor_sdr::power::dbfs(&iq);
        approx::assert_abs_diff_eq!(level, SIGNAL_DBFS, epsilon = 0.5);
    }
}
