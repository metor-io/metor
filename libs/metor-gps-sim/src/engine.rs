//! Whole-sky GPS L1 C/A baseband signal synthesizer, stepped one millisecond at a time.

use std::f64::consts::FRAC_PI_2;
use std::fmt;

use hifitime::{TimeScale, TimeUnits};

use crate::channel::{Channel, SatelliteView};
use crate::consts::SPEED_OF_LIGHT_MPS;
use crate::geodesy::Geodetic;
use crate::iq::Iq16;
use crate::lnav::{IonoPageInterval, NavMessage};
use crate::noise::{DEVIATION, Noise};
use crate::{Antenna, Broadcast, Epoch, Faults, Prn, Vec3, VehicleState};

/// Baseband output sample rate in samples per second (Hz).
pub const SAMPLE_RATE_HZ: usize = 4_000_000;
/// Number of complex samples synthesized per 1 ms [`Engine::step`].
pub const STEP_SAMPLES: usize = SAMPLE_RATE_HZ / 1_000;
/// Nominal mean baseband power relative to full scale (dBFS) with thermal noise enabled.
pub const SIGNAL_DBFS: f64 = -21.3;

const _: () = assert!(
    SAMPLE_RATE_HZ == metor_sdr::SAMPLE_RATE_HZ && STEP_SAMPLES == metor_sdr::BLOCK_SAMPLES,
    "a step must match a radio's 1 ms block"
);

/// Configuration for [`Engine::new`].
#[derive(Clone, Debug, PartialEq)]
pub struct EngineConfig {
    /// How frequently Subframe 4 Page 18 (ionosphere & UTC terms) is repeated.
    pub iono_page_interval: IonoPageInterval,
    /// Minimum elevation above Earth's limb (rad) required for a satellite to be visible.
    pub elevation_mask_rad: f64,
    /// Receiver antenna geometry and off-boresight gain pattern.
    pub antenna: Antenna,
    /// Nominal satellite $C/N_0$ at 0 dBi antenna gain (dB-Hz).
    pub nominal_cn0_db_hz: f64,
    /// Optional RNG seed for deterministic Gaussian noise (`None` disables noise).
    pub noise_seed: Option<u64>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            iono_page_interval: IonoPageInterval::default(),
            elevation_mask_rad: 5f64.to_radians(),
            antenna: Antenna::isotropic(),
            nominal_cn0_db_hz: 45.0,
            noise_seed: None,
        }
    }
}

/// Error returned by [`Engine::new`].
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum EngineError {
    /// `start` does not fall on an exact whole millisecond of GPS time.
    #[error("the start, {0}, is not on a millisecond of GPS time")]
    OffMillisecond(Epoch),
    /// `start` precedes the GPS epoch (`1980-01-06T00:00:00 GPST`).
    #[error("the start, {0}, is before the GPS epoch")]
    BeforeGpsEpoch(Epoch),
    /// `elevation_mask_rad` is non-finite or outside `[0, π/2)`.
    #[error("elevation mask must be in [0, π/2) rad, not {0}")]
    InvalidElevationMask(f64),
    /// `nominal_cn0_db_hz` is non-finite or outside `[-100, 100]` dB-Hz.
    #[error("nominal C/N0 must be in [-100, 100] dB-Hz, not {0}")]
    InvalidCn0(f64),
    /// No healthy satellite with a valid ephemeris is visible at the initial vehicle state.
    #[error("no satellite is in view with an ephemeris for the start")]
    NoSatellites,
}

/// Milliseconds in one 30-second LNAV master frame.
const FRAME_MS: i64 = 30_000;

/// Synthesizes the composite GPS L1 C/A baseband signal heard by a moving receiver.
pub struct Engine {
    antenna: Antenna,
    elevation_mask_rad: f64,
    nominal_cn0_db_hz: f64,
    noise: Option<Noise>,
    iono_page_interval: IonoPageInterval,
    broadcast: Broadcast,
    /// Indexed by `prn.index()`, `None` when a satellite has no active healthy ephemeris.
    channels: Vec<Option<Channel>>,
    /// Exact GPS epoch at the end of the last step, and its integer millisecond count.
    ///
    /// `Epoch` stores whole nanoseconds (~1.575 L1 carrier cycles per ns), so `now` always
    /// advances in exact whole milliseconds while sub-millisecond delays stay in `f64` seconds.
    now: Epoch,
    millis: i64,
    i: Vec<f32>,
    q: Vec<f32>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("now", &self.now)
            .field("millis", &self.millis)
            .field("elevation_mask_rad", &self.elevation_mask_rad)
            .field("nominal_cn0_db_hz", &self.nominal_cn0_db_hz)
            .field("has_noise", &self.noise.is_some())
            .field("active_channels", &self.channels.iter().flatten().count())
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Constructs a new [`Engine`] anchored at `start` (which must be on a whole millisecond
    /// of GPS time at or after the GPS epoch) and initial vehicle pose `state`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError`] if `config` has out-of-range fields, `start` is before the GPS
    /// epoch or not aligned to a whole millisecond of GPST, or no satellites are visible at
    /// `state`.
    pub fn new(
        config: EngineConfig,
        broadcast: Broadcast,
        start: Epoch,
        state: &VehicleState,
    ) -> Result<Self, EngineError> {
        if !(config.elevation_mask_rad.is_finite()
            && (0.0..FRAC_PI_2).contains(&config.elevation_mask_rad))
        {
            return Err(EngineError::InvalidElevationMask(config.elevation_mask_rad));
        }
        if !(config.nominal_cn0_db_hz.is_finite()
            && (-100.0..=100.0).contains(&config.nominal_cn0_db_hz))
        {
            return Err(EngineError::InvalidCn0(config.nominal_cn0_db_hz));
        }
        let now = start.to_time_scale(TimeScale::GPST);
        let millis = whole_gpst_millis(now, start)?;
        let mut engine = Self {
            antenna: config.antenna,
            elevation_mask_rad: config.elevation_mask_rad,
            nominal_cn0_db_hz: config.nominal_cn0_db_hz,
            noise: config.noise_seed.map(Noise::new),
            iono_page_interval: config.iono_page_interval,
            broadcast,
            channels: Vec::with_capacity(Prn::COUNT),
            now,
            millis,
            i: vec![0.0; STEP_SAMPLES],
            q: vec![0.0; STEP_SAMPLES],
        };
        engine.channels = Prn::all()
            .map(|prn| {
                engine
                    .broadcast
                    .nearest_ephemeris(prn, engine.now)
                    .map(|eph| engine.make_channel(eph))
            })
            .collect();
        if !engine.any_in_view(state) {
            return Err(EngineError::NoSatellites);
        }
        engine.add_satellites(state, &Faults::default(), false);
        Ok(engine)
    }

    /// Returns the GPS epoch at the end of the most recent step (or initial `start`).
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.now
    }

    /// Iterates over the satellites visible at the end of the last step.
    pub fn sky(&self) -> impl Iterator<Item = SatelliteView> + '_ {
        self.channels.iter().flatten().filter_map(Channel::view)
    }

    /// Synthesizes the next 1 ms of IQ samples ending with the vehicle at `end`, with no faults.
    ///
    /// Performs zero heap allocations.
    pub fn step(&mut self, end: &VehicleState, iq: &mut [Iq16; STEP_SAMPLES]) {
        self.step_with_faults(end, &Faults::default(), iq);
    }

    /// Synthesizes the next 1 ms of IQ samples ending with the vehicle at `end`, applying
    /// `faults`.
    ///
    /// Performs zero heap allocations.
    pub fn step_with_faults(
        &mut self,
        end: &VehicleState,
        faults: &Faults,
        iq: &mut [Iq16; STEP_SAMPLES],
    ) {
        self.now += 1.milliseconds();
        self.millis += 1;
        if self.millis % FRAME_MS == 0 {
            self.update_ephemerides();
        }
        if faults.mute {
            self.add_satellites(end, faults, false);
            iq.fill(Iq16::ZERO);
            return;
        }
        self.fill_background();
        self.add_satellites(end, faults, true);
        for ((out, &i), &q) in iq.iter_mut().zip(&self.i).zip(&self.q) {
            *out = Iq16::new(to_sample(i), to_sample(q));
        }
    }

    /// Advances every active channel to `end`, synthesizing baseband IQ when `synthesize` is true.
    fn add_satellites(&mut self, end: &VehicleState, faults: &Faults, synthesize: bool) {
        let pose = self.antenna.pose(end);
        let lowest = self.lowest_elevation_rad(pose.position_ecef);
        for channel in self.channels.iter_mut().flatten() {
            let fault = faults.satellite(channel.prn());
            let mut seen = channel.observe(pose.position_ecef, self.now, self.millis);
            seen.delays.error_s = (faults.clock_bias_m + fault.range_error_m) / SPEED_OF_LIGHT_MPS;
            let in_view = seen.look_angles.elevation_rad >= lowest;
            let gain = self
                .antenna
                .gain_along(&pose, seen.line_of_sight_ecef)
                .filter(|_| in_view && !fault.silent);
            let cn0_db_hz = gain.map(|g| self.nominal_cn0_db_hz + g + fault.cn0_offset_db);
            if let (Some(phases), Some(cn0)) =
                (channel.advance(&seen, cn0_db_hz, self.millis), cn0_db_hz)
                && synthesize
            {
                channel.add(phases, amplitude(cn0), &mut self.i, &mut self.q);
            }
        }
    }

    fn any_in_view(&self, state: &VehicleState) -> bool {
        let pos = self.antenna.pose(state).position_ecef;
        let lowest = self.lowest_elevation_rad(pos);
        self.channels.iter().flatten().any(|channel| {
            channel
                .observe(pos, self.now, self.millis)
                .look_angles
                .elevation_rad
                >= lowest
        })
    }

    fn make_channel(&self, ephemeris: &crate::Ephemeris) -> Channel {
        let message = NavMessage {
            ephemeris: ephemeris.clone(),
            klobuchar: self.broadcast.klobuchar,
            utc: self.broadcast.utc,
            iono_page_interval: self.iono_page_interval,
        };
        Channel::new(message, self.millis)
    }

    /// Refreshes each satellite's ephemeris at a 30-second master frame boundary.
    fn update_ephemerides(&mut self) {
        for prn in Prn::all() {
            let ephemeris = self.broadcast.nearest_ephemeris(prn, self.now);
            let next = match (ephemeris, &mut self.channels[prn.index()]) {
                (Some(ephemeris), Some(channel)) => {
                    channel.update(ephemeris, self.millis);
                    continue;
                }
                (Some(ephemeris), None) => Some(self.make_channel(ephemeris)),
                (None, _) => None,
            };
            self.channels[prn.index()] = next;
        }
    }

    /// Minimum elevation angle (rad) for a satellite to clear Earth's limb plus mask.
    fn lowest_elevation_rad(&self, pos: Vec3) -> f64 {
        Geodetic::from_ecef(pos).horizon_elevation_rad() + self.elevation_mask_rad
    }

    fn fill_background(&mut self) {
        for samples in [&mut self.i, &mut self.q] {
            match &mut self.noise {
                Some(noise) => noise.fill(samples),
                None => samples.fill(0.0),
            }
        }
    }
}

/// Signal amplitude (sample units) achieving `cn0_db_hz` above thermal noise [`DEVIATION`].
fn amplitude(cn0_db_hz: f64) -> f32 {
    let ratio = f64::powf(10.0, cn0_db_hz / 10.0) * 2.0 / SAMPLE_RATE_HZ as f64;
    DEVIATION * ratio.sqrt() as f32
}

/// Branchless round-half-away-from-zero with Rust's saturating `f32 as i16` cast.
/// Avoids libm `roundf` calls so the quantization loop vectorizes cleanly.
fn to_sample(value: f32) -> i16 {
    (value + 0.5f32.copysign(value)) as i16
}

/// Returns integer milliseconds since the GPS epoch if `gpst` is >= 0 and aligned to 1 ms.
fn whole_gpst_millis(gpst: Epoch, original: Epoch) -> Result<i64, EngineError> {
    let nanos = gpst.to_gpst_duration().total_nanoseconds();
    if nanos < 0 {
        return Err(EngineError::BeforeGpsEpoch(original));
    }
    if nanos % 1_000_000 != 0 {
        return Err(EngineError::OffMillisecond(original));
    }
    i64::try_from(nanos / 1_000_000).map_err(|_| EngineError::OffMillisecond(original))
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;
    use crate::antenna::{GainPattern, GainPoint};
    use crate::ca_code::CA_CODE_CHIPS;
    use crate::consts::L1_HZ;
    use crate::{Quaternion, reference};

    const STILL: [f64; 3] = [0.0; 3];
    const ORBITAL: [f64; 3] = [5_000.0, -4_000.0, 4_000.0];

    fn full() -> f64 {
        STEP_SAMPLES as f64 * f64::from(amplitude(45.0))
    }

    fn state(pos_ecef: Vec3) -> VehicleState {
        VehicleState::stationary(pos_ecef)
    }

    fn engine(start: Epoch) -> Result<Engine, EngineError> {
        let state = state(reference::load().site);
        Engine::new(
            EngineConfig::default(),
            reference::broadcast(),
            start,
            &state,
        )
    }

    /// A receiver on a straight line, hearing one satellite.
    struct Run {
        engine: Engine,
        message: NavMessage,
        start: Epoch,
        site: Vec3,
        velocity: Vec3,
        attitude: Quaternion,
        faults: Faults,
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
            let message = NavMessage {
                ephemeris: broadcast.ephemerides[0].clone(),
                klobuchar: broadcast.klobuchar,
                utc: broadcast.utc,
                iono_page_interval: config.iono_page_interval,
            };
            Self {
                engine: Engine::new(config, broadcast, time, &state(site)).unwrap(),
                message,
                start: time,
                site,
                velocity: Vec3::from_buf(velocity),
                attitude: Quaternion::identity(),
                faults: Faults::default(),
                errors: vec![0.0],
                steps: 0,
            }
        }

        fn position(&self, step: usize) -> Vec3 {
            self.site + self.velocity * (step as f64 * 1e-3)
        }

        fn step(&mut self) -> Box<[Iq16; STEP_SAMPLES]> {
            self.steps += 1;
            let fault = self.faults[self.message.ephemeris.prn];
            self.errors
                .push((self.faults.clock_bias_m + fault.range_error_m) / SPEED_OF_LIGHT_MPS);
            let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
            let end = VehicleState::new(self.position(self.steps), self.attitude);
            self.engine.step_with_faults(&end, &self.faults, &mut iq);
            iq
        }

        fn delays(&self, step: usize) -> [f64; 2] {
            let t = self.start + (step as i64).milliseconds();
            let NavMessage {
                ephemeris,
                klobuchar,
                ..
            } = &self.message;
            let delays = ephemeris.observe(klobuchar, self.position(step), t).delays;
            let error = self.errors[step];
            [delays.code_delay_s(), delays.carrier_delay_s()].map(|delay| delay + error)
        }

        fn despread(&self, iq: &[Iq16], late: f64) -> [Sum; 2] {
            let [code, carrier] = self.delays(self.steps - 1);
            let [code_end, carrier_end] = self.delays(self.steps);
            let replica = self.message.ephemeris.prn.ca_code();
            let mut sums = [Sum::default(); 2];
            for (n, sample) in iq.iter().enumerate() {
                let part = n as f64 / iq.len() as f64;
                let periods = part - 1e3 * (code + (code_end - code) * part);
                let wrapped = periods.floor() > (-1e3 * code).floor();
                let chip = (periods * CA_CODE_CHIPS as f64 - late).rem_euclid(CA_CODE_CHIPS as f64);
                let turns = L1_HZ * (carrier + (carrier_end - carrier) * part);
                sums[usize::from(wrapped)].add(sample, replica[chip as usize], turns);
            }
            sums
        }

        fn bits(&self) -> [u8; 2] {
            let [code, _] = self.delays(self.steps - 1);
            let start = whole_gpst_millis(self.start, self.start).unwrap() + self.steps as i64 - 1;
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
                let [a, b] = run.despread(&*iq, late as f64);
                a.re.hypot(a.im) + b.re.hypot(b.im)
            };
            assert!(power(0) > 0.98 * full(), "{}", power(0) / full());
            for late in (2..CA_CODE_CHIPS - 1).step_by(7) {
                assert!(
                    power(late) < 0.2 * full(),
                    "{late}: {}",
                    power(late) / full()
                );
            }
        }
    }

    #[test]
    fn test_signal_carries_the_message() {
        for velocity in [STILL, ORBITAL] {
            let mut run = Run::new(velocity);
            let mut seen = [0; 2];
            for _ in 0..500 {
                let iq = run.step();
                let sums = run.despread(&*iq, 0.0);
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
        for nominal_cn0_db_hz in [35.0, 45.0, 55.0] {
            let config = EngineConfig {
                nominal_cn0_db_hz,
                noise_seed: Some(1),
                ..Default::default()
            };
            let mut run = Run::with(STILL, config);
            let (mut signal, mut noise, mut samples) = (0.0, 0.0, 0.0);
            for _ in 0..1000 {
                let iq = run.step();
                for (sum, bit) in run.despread(&*iq, 0.0).into_iter().zip(run.bits()) {
                    signal += sum.re * (1.0 - 2.0 * f64::from(bit));
                    noise += sum.im * sum.im;
                    samples += sum.samples as f64;
                }
            }
            let ratio = (signal / samples).powi(2) / (2.0 * noise / samples);
            let found = 10.0 * (ratio * SAMPLE_RATE_HZ as f64).log10();
            assert!(
                (found - nominal_cn0_db_hz).abs() < 0.5,
                "{found} for {nominal_cn0_db_hz}"
            );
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
        let hemisphere =
            GainPattern::new([GainPoint::new(0.0, 0.0), GainPoint::new(TAU / 4.0, 0.0)]).unwrap();
        let up = reference::load().site;
        let config = EngineConfig {
            antenna: Antenna::new(Vec3::from_buf([0.0; 3]), up, hemisphere).unwrap(),
            ..Default::default()
        };
        let mut run = Run::with(ORBITAL, config);
        let [x, y, _] = up.into_buf();
        run.attitude = Quaternion::from_axis_angle(Vec3::from_buf([-y, x, 0.0]), TAU / 2.0);
        for _ in 0..50 {
            run.step();
        }
        run.attitude = Quaternion::identity();
        let silent = run.step();
        assert!(silent.iter().all(|sample| *sample == Iq16::ZERO));
        let iq = run.step();
        for (sum, bit) in run.despread(&*iq, 0.0).into_iter().zip(run.bits()) {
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
        let mut site = Geodetic::from_ecef(reference.site);
        site.altitude_m = 400e3;
        let pos = site.to_ecef();
        let broadcast = reference::broadcast();
        let engine = Engine::new(
            EngineConfig::default(),
            broadcast.clone(),
            reference.time,
            &state(pos),
        )
        .unwrap();
        let heard: Vec<SatelliteView> = engine.sky().collect();
        assert!(
            heard
                .iter()
                .any(|view| view.look_angles.elevation_rad < 0.0)
        );

        for prn in Prn::all() {
            let Some(eph) = broadcast.nearest_ephemeris(prn, reference.time) else {
                continue;
            };
            let seen = eph.observe(&broadcast.klobuchar, pos, reference.time);
            let radius: f64 = pos.norm().into_buf();
            let nearest = radius * seen.look_angles.elevation_rad.cos();
            let blocked = seen.look_angles.elevation_rad < 0.0 && nearest < 6_371e3;
            let is_heard = heard.iter().any(|view| view.prn == prn);
            assert!(!(blocked && is_heard), "{prn:?} is through the Earth");
            assert!(
                seen.look_angles.elevation_rad < 0.0 || is_heard,
                "{prn:?} is missing"
            );
        }
    }

    #[test]
    fn test_a_satellite_without_an_ephemeris_falls_silent() {
        let mut broadcast = reference::broadcast();
        let toe = broadcast.ephemerides[0].toe;
        broadcast
            .ephemerides
            .retain(|eph| eph.prn.get() != 24 || eph.toe == toe);
        let site = state(reference::load().site);
        let start = toe + 2.hours();
        let mut engine = Engine::new(EngineConfig::default(), broadcast, start, &site).unwrap();
        assert!(engine.channels[23].is_some());
        let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
        engine.millis += FRAME_MS - 1;
        engine.now += (FRAME_MS - 1).milliseconds();
        engine.step(&site, &mut iq);
        assert!(engine.channels[23].is_none());
    }

    fn with_faults(noise_seed: Option<u64>, faults: &Faults) -> Box<[Iq16; STEP_SAMPLES]> {
        let reference = reference::load();
        let site = state(reference.site);
        let config = EngineConfig {
            noise_seed,
            ..Default::default()
        };
        let mut engine =
            Engine::new(config, reference::broadcast(), reference.time, &site).unwrap();
        let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
        for _ in 0..10 {
            engine.step_with_faults(&site, faults, &mut iq);
        }
        iq
    }

    #[test]
    fn test_a_silent_satellite_leaves_the_rest() {
        let prn = Prn::new(24).unwrap();
        let mut silent = Faults::default();
        silent[prn].silent = true;
        let mut alone = Run::new(STILL);
        for _ in 0..9 {
            alone.step();
        }
        let sums = with_faults(None, &silent).into_iter().zip(*alone.step());
        for (all, (rest, one)) in with_faults(None, &Faults::default()).into_iter().zip(sums) {
            assert!((all.i - rest.i - one.i).abs() <= 2);
            assert!((all.q - rest.q - one.q).abs() <= 2);
        }
    }

    #[test]
    fn test_muting_silences_noise_too() {
        let mut faults = Faults::default();
        let is_silent = |iq: Box<[Iq16; STEP_SAMPLES]>| iq.iter().all(|s| *s == Iq16::ZERO);
        assert!(!is_silent(with_faults(Some(1), &faults)));
        faults.mute = true;
        assert!(is_silent(with_faults(Some(1), &faults)));
    }

    #[test]
    fn test_a_weak_satellite_is_weaker() {
        let mut run = Run::new(STILL);
        run.faults[Prn::new(24).unwrap()].cn0_offset_db = -6.0;
        let iq = run.step();
        let [a, b] = run.despread(&*iq, 0.0);
        let ratio = (a.re.abs() + b.re.abs()) / full();
        assert!((ratio - 0.501).abs() < 0.02, "{ratio}");
        assert!((run.engine.sky().next().unwrap().cn0_db_hz - 39.0).abs() < 1e-9);
    }

    #[test]
    fn test_range_errors_ramp_smoothly() {
        for from_clock in [true, false] {
            let mut run = Run::new(ORBITAL);
            for n in 1..=100 {
                let error = f64::from(n) * 0.1;
                match from_clock {
                    true => run.faults.clock_bias_m = error,
                    false => run.faults[Prn::new(24).unwrap()].range_error_m = error,
                }
                let iq = run.step();
                for (sum, bit) in run.despread(&*iq, 0.0).into_iter().zip(run.bits()) {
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
        let hemisphere =
            GainPattern::new([GainPoint::new(0.0, 0.0), GainPoint::new(TAU / 4.0, 0.0)]).unwrap();
        let config = EngineConfig {
            antenna: Antenna::new(Vec3::from_buf([0.0; 3]), up, hemisphere).unwrap(),
            ..Default::default()
        };
        let upright = state(reference.site);
        let start = reference.time;
        let mut engine = Engine::new(config, reference::broadcast(), start, &upright).unwrap();
        let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);

        engine.step(&upright, &mut iq);
        assert!(iq.iter().any(|sample| *sample != Iq16::ZERO));
        let over = VehicleState::new(
            upright.pos_ecef,
            Quaternion::from_axis_angle(Vec3::from_buf([-y, x, 0.0]), TAU / 2.0),
        );
        engine.step(&over, &mut iq);
        assert!(iq.iter().all(|sample| *sample == Iq16::ZERO));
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
            let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
            for _ in 0..20 {
                engine.step(&state(reference.site), &mut iq);
            }
            iq
        };
        let samples = run();
        assert!(samples == run());
        assert!(samples.iter().any(|sample| *sample != Iq16::ZERO));
    }

    #[test]
    fn test_bad_inputs_are_errors() {
        let reference = reference::load();
        let off = reference.time + 1.microseconds();
        assert_eq!(engine(off).err(), Some(EngineError::OffMillisecond(off)));
        let stale = reference.time + 1.days();
        assert_eq!(engine(stale).err(), Some(EngineError::NoSatellites));
        let before = Epoch::from_gpst_seconds(-1.0);
        assert_eq!(
            engine(before).err(),
            Some(EngineError::BeforeGpsEpoch(before))
        );
        let bad_mask = EngineConfig {
            elevation_mask_rad: f64::NAN,
            ..Default::default()
        };
        assert!(matches!(
            Engine::new(
                bad_mask,
                reference::broadcast(),
                reference.time,
                &state(reference.site)
            ),
            Err(EngineError::InvalidElevationMask(_))
        ));
    }

    #[test]
    fn test_the_signal_is_at_its_stated_level() {
        let amplitude = f64::from(DEVIATION) * 2f64.sqrt();
        let against_full_scale = 20.0 * (amplitude / 32_768.0).log10();
        approx::assert_abs_diff_eq!(SIGNAL_DBFS, against_full_scale, epsilon = 0.05);

        let config = EngineConfig {
            noise_seed: Some(1),
            ..Default::default()
        };
        let reference::Reference { time, site, .. } = reference::load();
        let state = VehicleState::stationary(site);
        let mut engine = Engine::new(config, reference::broadcast(), time, &state).unwrap();
        let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
        engine.step(&state, &mut iq);
        let level = Iq16::mean_power_dbfs(&*iq);
        approx::assert_abs_diff_eq!(level, SIGNAL_DBFS, epsilon = 0.5);
    }
}
