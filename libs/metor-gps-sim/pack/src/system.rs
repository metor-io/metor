//! The `gps_sim` cyclic fsw3 system.

use std::time::Duration;

use metor_fsw_3::{
    AlarmCell, AlarmSpec, Alarms, FrameBytes, FrameMap, Input, Log, MakeError, Output, ParamError,
    Timestamp, system,
};
use metor_gps_sim::signal::MAX_STATE_AGE_NANOS;
use metor_gps_sim::{Iq16, Motion, Prn, STEP_SAMPLES, SatelliteView, Signal, VehicleState};
use metor_gps_sim_contracts::{GpsSimStatus, GpsSky, GpsTruth, Satellite};
use metor_sdr::ahead::{BlockScheduler, Mark};
use metor_sdr::sender::{Block, RunId};
use metor_sdr::timebase::WallTime;
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock, RadioState};
use zerocopy::IntoBytes;

use crate::GpsSimParams;
use crate::params::EnginePlan;

const _: () = assert!(BLOCK_BYTES == STEP_SAMPLES * size_of::<Iq16>());

/// The radio requested blocks while the vehicle's truth state was missing or stale.
const NO_TRUTH: AlarmSpec = AlarmSpec::warning("no_truth");
/// The GPS signal engine failed to initialize.
const ENGINE_FAILED: AlarmSpec = AlarmSpec::critical("engine_failed");

/// How far ahead of the radio's departure clock blocks are synthesized.
const LEAD_DURATION: Duration = Duration::from_millis(80);
/// Maximum vehicle truth age (µs).
const MAX_STATE_AGE_US: i64 = MAX_STATE_AGE_NANOS / 1_000;
/// Duration of one synthesized IQ block (s).
const BLOCK_SECONDS: f64 = metor_sdr::BLOCK_DURATION.as_secs_f64();
/// Minimum period (µs) between status and sky telemetry publications.
const REPORT_PERIOD_US: i64 = 100_000;

/// Lifecycle state of the GPS signal synthesizer.
#[derive(Debug)]
enum EngineState {
    /// Waiting for the first valid `GpsTruth` frame to anchor the initial sky.
    Waiting(Box<EnginePlan>),
    /// Active signal synthesizer producing 1 ms blocks.
    Active(Box<Signal>),
    /// Engine initialization failed permanently with the recorded reason.
    Failed(String),
}

/// Opaque state for the `gps_sim` fsw3 system registered by [`crate::pack`].
#[derive(Debug)]
pub struct GpsSim {
    engine: EngineState,
    scheduler: BlockScheduler,
    /// Timestamp of the last valid `GpsTruth` received.
    last_truth_at: Option<Timestamp>,
    /// Whether the radio was actively requesting blocks on the last cycle.
    radio_active: bool,
    /// Total blocks synthesized, and how many were marked stale/invalid.
    blocks_made: u64,
    blocks_stale: u64,
    /// Pre-allocated scratch buffer for publishing sky telemetry without per-cycle allocations.
    views: Vec<SatelliteView>,
    last_reported_at: Option<Timestamp>,
    no_truth: AlarmCell,
    engine_failed: AlarmCell,
}

impl GpsSim {
    pub(crate) fn new(params: GpsSimParams) -> Result<Self, MakeError> {
        let plan = params
            .plan()
            .map_err(|error| ParamError::Decode(error.to_string()))?;
        Ok(Self {
            engine: EngineState::Waiting(Box::new(plan)),
            scheduler: BlockScheduler::new(LEAD_DURATION),
            last_truth_at: None,
            radio_active: false,
            blocks_made: 0,
            blocks_stale: 0,
            views: Vec::with_capacity(Prn::COUNT),
            last_reported_at: None,
            no_truth: AlarmCell::default(),
            engine_failed: AlarmCell::default(),
        })
    }

    /// Updates vehicle motion from the latest truth frame, initializing the engine on the first.
    fn update_truth(&mut self, truth: &GpsTruth, log: &mut Log) {
        let motion = motion_from_truth(truth);
        if !motion.is_valid() {
            return;
        }
        self.last_truth_at = Some(truth.timestamp);
        match &mut self.engine {
            EngineState::Active(signal) => {
                signal.update_motion(motion);
            }
            EngineState::Waiting(plan) => match plan.build_engine(&motion.state) {
                Ok(engine) => {
                    self.engine = EngineState::Active(Box::new(Signal::new(engine, motion)));
                }
                Err(error) => self.fail_engine(error.to_string(), log),
            },
            EngineState::Failed(_) => {}
        }
    }

    fn fail_engine(&mut self, why: String, log: &mut Log) {
        log.fault("engine_failed", why.clone());
        self.engine = EngineState::Failed(why);
    }

    /// Synthesizes all 1 ms IQ blocks owed to the radio to maintain [`LEAD_DURATION`] lookahead.
    fn produce_blocks(
        &mut self,
        state: &RadioState,
        now: Timestamp,
        out: &mut Output<IqBlock>,
        log: &mut Log,
    ) {
        let Some(run) = RunId::new(state.run) else {
            self.radio_active = false;
            return;
        };
        let mark = Mark {
            run,
            sample: state.mark,
            leaves_at: WallTime::from_nanos(state.leaves.0.saturating_mul(1_000)),
        };
        self.radio_active = true;
        let EngineState::Active(signal) = &mut self.engine else {
            return;
        };
        let wall = WallTime::from_nanos(now.0.saturating_mul(1_000));
        while let Some(next) = self.scheduler.next_block(mark, wall) {
            let block = signal.next_block(wall, &next);
            self.blocks_made += 1;
            self.blocks_stale += u64::from(!block.valid);
            if let Err(error) = out.write(&iq_block_from_block(&block, now)) {
                log.warn(format!("dropped IQ block: {error}"));
                break;
            }
        }
    }

    fn publish_telemetry(
        &mut self,
        now: Timestamp,
        status: &mut Output<GpsSimStatus>,
        sky: &mut Output<GpsSky>,
    ) {
        if self
            .last_reported_at
            .is_some_and(|at| now.0 >= at.0 && now.0.saturating_sub(at.0) < REPORT_PERIOD_US)
        {
            return;
        }
        self.last_reported_at = Some(now);
        self.views.clear();
        if let EngineState::Active(signal) = &self.engine {
            self.views.extend(signal.sky());
        }
        // Output write errors are tracked and logged by the fsw3 runtime.
        let _ = status.write(&GpsSimStatus {
            timestamp: now,
            made: self.blocks_made as f64 * BLOCK_SECONDS,
            stale: self.blocks_stale as f64 * BLOCK_SECONDS,
            satellites: self.views.len() as u64,
        });
        write_sky_frame(&self.views, now, sky);
    }

    fn update_alarms(&mut self, now: Timestamp, alarms: &mut Alarms) {
        let fresh = self
            .last_truth_at
            .is_some_and(|at| now.0.abs_diff(at.0) <= MAX_STATE_AGE_US as u64);
        alarms.check(&mut self.no_truth, &NO_TRUTH, self.radio_active && !fresh);
        let failed = match &self.engine {
            EngineState::Failed(why) => Some(why.as_str()),
            EngineState::Waiting(_) | EngineState::Active(_) => None,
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
/// Synthesizes GPS L1 C/A IQ blocks for the `radio` system, staying 80 ms ahead of the radio's
/// departure clock (`radio_state` is read one cycle late). Requires a wall-clock time source.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gps_sim(
    #[state] sim: &mut GpsSim,
    now: Timestamp,
    truth: &mut Input<GpsTruth>,
    radio_state: &mut Input<RadioState>,
    blocks: &mut Output<IqBlock>,
    sim_status: &mut Output<GpsSimStatus>,
    sky: &mut Output<GpsSky>,
    alarms: &mut Alarms,
    log: &mut Log,
) {
    // Only newly arrived frames count: `latest` would keep replaying a stale state forever.
    if let Some(truth) = truth.drain().flatten().last() {
        sim.update_truth(truth, log);
    }
    match radio_state.drain().flatten().last() {
        Some(state) => sim.produce_blocks(state, now, blocks, log),
        None => sim.radio_active = false,
    }
    sim.publish_telemetry(now, sim_status, sky);
    sim.update_alarms(now, alarms);
}

fn motion_from_truth(truth: &GpsTruth) -> Motion {
    Motion {
        time: WallTime::from_nanos(truth.timestamp.0.saturating_mul(1_000)),
        state: VehicleState::new(truth.pos_ecef, truth.q_ecef_b),
        vel_ecef: truth.vel_ecef,
        rate_body: truth.omega_b,
    }
}

fn iq_block_from_block(block: &Block<'_>, now: Timestamp) -> IqBlock {
    let mut samples = FrameBytes([0; BLOCK_BYTES]);
    // PANIC Safety: `Signal::next_block` always yields `STEP_SAMPLES` (`BLOCK_BYTES` bytes).
    samples.0.copy_from_slice(block.samples.as_bytes());
    IqBlock {
        timestamp: now,
        run: block.run.get(),
        first: block.first_sample,
        valid: u64::from(block.valid),
        samples,
    }
}

fn write_sky_frame(views: &[SatelliteView], now: Timestamp, out: &mut Output<GpsSky>) {
    let fixed = GpsSky {
        timestamp: now,
        satellites: FrameMap::EMPTY,
    };
    // Output write errors are tracked and logged by the fsw3 runtime.
    let _ = out.write_with(&fixed, |w| {
        w.map(
            |f| &f.satellites,
            views.len(),
            |m| {
                for view in views {
                    m.insert(view.prn.get(), &satellite_from_view(view))?;
                }
                Ok(())
            },
        )
    });
}

fn satellite_from_view(view: &SatelliteView) -> Satellite {
    Satellite {
        azimuth: view.look_angles.azimuth_rad.to_degrees(),
        elevation: view.look_angles.elevation_rad.to_degrees(),
        cn0: view.cn0_db_hz,
        range: view.range_m,
    }
}
