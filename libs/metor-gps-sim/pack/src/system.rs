//! The `gps_sim` system.

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, FrameBytes, FrameMap, Input, Log, MakeError, Output, ParamError,
    Timestamp, system,
};
use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::signal::{STATE_AGE_NANOS, Signal};
use metor_gps_sim::{Iq16, Motion, Prn, SatelliteView, VehicleState};
use metor_gps_sim_contracts::{GpsSimStatus, GpsSky, GpsTruth, Satellite};
use metor_sdr::ahead::{Ahead, Mark};
use metor_sdr::sender::Block;
use metor_sdr::timebase::WallTime;
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock, RadioState};
use zerocopy::IntoBytes;

use crate::GpsSimParams;
use crate::params::Plan;

const _: () = assert!(BLOCK_BYTES == STEP_SAMPLES * size_of::<Iq16>());

/// The radio asks for blocks, and the vehicle's state is missing or too old.
const NO_TRUTH: AlarmSpec = AlarmSpec::warning("no_truth");
/// The engine could not be made, or failed.
const ENGINE_FAILED: AlarmSpec = AlarmSpec::critical("engine_failed");

/// How far ahead (ns) of the radio blocks are made.
const LEAD: i64 = 80_000_000;
/// How old (µs) the vehicle's state may be.
const STATE_AGE: i64 = STATE_AGE_NANOS / 1_000;
/// How long (s) one block lasts.
const BLOCK_SECONDS: f64 = metor_sdr::BLOCK_NANOS as f64 * 1e-9;
/// How often (µs) the status and sky are written.
const REPORT_PERIOD: i64 = 100_000;

/// Where the engine is in its life.
enum Maker {
    /// Waiting for the vehicle, as the engine starts from where it is.
    Waiting(Box<Plan>),
    Making(Box<Signal>),
    Failed(String),
}

pub struct GpsSim {
    maker: Maker,
    ahead: Ahead,
    /// When the vehicle's state was last heard.
    heard: Option<Timestamp>,
    /// Whether the radio asked for blocks on the last cycle.
    asked: bool,
    /// Blocks made, and of them those that were not valid.
    made: u64,
    stale: u64,
    /// Scratch buffer for reporting the sky without allocating per cycle.
    views: Vec<SatelliteView>,
    reported: Option<Timestamp>,
    no_truth: AlarmCell,
    engine_failed: AlarmCell,
}

impl GpsSim {
    pub(crate) fn new(params: GpsSimParams) -> Result<Self, MakeError> {
        let plan = params.plan().map_err(ParamError::Decode)?;
        Ok(Self {
            maker: Maker::Waiting(Box::new(plan)),
            ahead: Ahead::new(LEAD),
            heard: None,
            asked: false,
            made: 0,
            stale: 0,
            views: Vec::with_capacity(Prn::COUNT),
            reported: None,
            no_truth: AlarmCell::default(),
            engine_failed: AlarmCell::default(),
        })
    }

    /// Takes the vehicle's newest state, and starts the engine from the first.
    fn follow(&mut self, truth: &GpsTruth, log: &mut Log) {
        let motion = motion(truth);
        if !motion.is_finite() {
            return;
        }
        self.heard = Some(truth.timestamp);
        match &mut self.maker {
            Maker::Making(signal) => signal.apply(motion),
            Maker::Waiting(plan) => match plan.engine(&motion.state) {
                Ok(engine) => self.maker = Maker::Making(Box::new(Signal::new(engine, motion))),
                Err(why) => self.fail(why, log),
            },
            Maker::Failed(_) => {}
        }
    }

    fn fail(&mut self, why: String, log: &mut Log) {
        log.fault("engine_failed", why.clone());
        self.maker = Maker::Failed(why);
    }

    /// Makes the blocks the radio is owed.
    fn make(
        &mut self,
        state: &RadioState,
        now: Timestamp,
        out: &mut Output<IqBlock>,
        log: &mut Log,
    ) {
        let mark = Mark {
            run: state.run,
            sample: state.mark,
            leaves: WallTime(state.leaves.0.saturating_mul(1_000)),
        };
        self.asked = mark.run != 0;
        let Maker::Making(signal) = &mut self.maker else {
            return;
        };
        let wall = WallTime(now.0.saturating_mul(1_000));
        while let Some(next) = self.ahead.next(&mark, wall) {
            let block = match signal.make(wall, &next) {
                Ok(block) => block,
                Err(error) => return self.fail(error.to_string(), log),
            };
            self.made += 1;
            self.stale += u64::from(!block.valid);
            if let Err(error) = out.write(&frame(&block, now)) {
                log.warn(format!("dropped IQ block: {error}"));
                break;
            }
        }
    }

    fn report(
        &mut self,
        now: Timestamp,
        status: &mut Output<GpsSimStatus>,
        sky: &mut Output<GpsSky>,
    ) {
        if self
            .reported
            .is_some_and(|at| now.0 >= at.0 && now.0.saturating_sub(at.0) < REPORT_PERIOD)
        {
            return;
        }
        self.reported = Some(now);
        self.views.clear();
        if let Maker::Making(signal) = &self.maker {
            self.views.extend(signal.sky());
        }
        let _ = status.write(&GpsSimStatus {
            timestamp: now,
            made: self.made as f64 * BLOCK_SECONDS,
            stale: self.stale as f64 * BLOCK_SECONDS,
            satellites: self.views.len() as u64,
        });
        write_sky(&self.views, now, sky);
    }

    fn check(&mut self, now: Timestamp, alarms: &mut Alarms) {
        let fresh = self
            .heard
            .is_some_and(|at| now.0.abs_diff(at.0) <= STATE_AGE as u64);
        alarms.check(&mut self.no_truth, &NO_TRUTH, self.asked && !fresh);
        let failed = match &self.maker {
            Maker::Failed(why) => Some(why.as_str()),
            Maker::Waiting(_) | Maker::Making(_) => None,
        };
        alarms.check_with(
            &mut self.engine_failed,
            &ENGINE_FAILED,
            failed.is_some(),
            |m| write!(m, "{}", failed.unwrap_or_default()),
        );
    }
}

#[system]
/// Makes the GPS signals the vehicle would hear, for the radio whose state it
/// reads, a cycle late, and keeps 80 ms ahead of it. It needs a wall clock,
/// or one the radio's state keeps to.
#[allow(clippy::too_many_arguments)]
pub fn gps_sim(
    #[state] s: &mut GpsSim,
    now: Timestamp,
    truth: &mut Input<GpsTruth>,
    radio_state: &mut Input<RadioState>,
    blocks: &mut Output<IqBlock>,
    sim_status: &mut Output<GpsSimStatus>,
    sky: &mut Output<GpsSky>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    // Only what is new counts: `latest` would give an old state forever.
    if let Some(truth) = truth.drain().flatten().last() {
        s.follow(truth, log);
    }
    match radio_state.drain().flatten().last() {
        Some(state) => s.make(state, now, blocks, log),
        None => s.asked = false,
    }
    s.report(now, sim_status, sky);
    s.check(now, alarms);
}

fn motion(truth: &GpsTruth) -> Motion {
    Motion {
        time: WallTime(truth.timestamp.0.saturating_mul(1_000)),
        state: VehicleState {
            pos_ecef: truth.pos_ecef,
            body_to_ecef: truth.q_ecef_b,
        },
        vel_ecef: truth.vel_ecef,
        rate_body: truth.omega_b,
    }
}

fn frame(block: &Block<'_>, now: Timestamp) -> IqBlock {
    let mut samples = FrameBytes([0; BLOCK_BYTES]);
    // PANIC Safety: the engine fills a step, which is a block's size.
    samples.0.copy_from_slice(block.samples.as_bytes());
    IqBlock {
        timestamp: now,
        run: block.run,
        first: block.first,
        valid: block.valid.into(),
        samples,
    }
}

fn write_sky(views: &[SatelliteView], now: Timestamp, out: &mut Output<GpsSky>) {
    let fixed = GpsSky {
        timestamp: now,
        satellites: FrameMap::EMPTY,
    };
    let _ = out.write_with(&fixed, |w| {
        w.map(
            |f| &f.satellites,
            views.len(),
            |m| {
                for view in views {
                    m.insert(view.prn.get(), &satellite(view))?;
                }
                Ok(())
            },
        )
    });
}

fn satellite(view: &SatelliteView) -> Satellite {
    Satellite {
        azimuth: view.look.azimuth.to_degrees(),
        elevation: view.look.elevation.to_degrees(),
        cn0: view.cn0,
        range: view.range,
    }
}
