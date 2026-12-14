//! Writes the signal at a fixed place to a file of 16-bit samples.
//!
//! cargo run --release -p metor-gps-sim --example static_site -- \
//!     <rinex> <start> <latitude> <longitude> <altitude> <seconds> <out>

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::str::FromStr;
use std::time::{Duration, Instant};

use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::iq::write_iq;
use metor_gps_sim::{Broadcast, Engine, EngineConfig, Epoch, Faults, Iq16, Quat, VehicleState};

const USAGE: &str = "static_site <rinex> <start> <latitude> <longitude> <altitude> <seconds> <out>";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [rinex, start, latitude, longitude, altitude, seconds, out] = &args[..] else {
        return Err(USAGE.into());
    };
    let site = Geodetic::from_degrees(
        f64::from_str(latitude)?,
        f64::from_str(longitude)?,
        altitude.parse()?,
    );
    let seconds: u32 = seconds.parse()?;
    if seconds == 0 {
        return Err("seconds must be positive".into());
    }
    let steps = u64::from(seconds) * 1_000;
    let broadcast = Broadcast::from_rinex(&fs::read_to_string(rinex)?)?;
    let state = VehicleState {
        pos_ecef: site.to_ecef(),
        body_to_ecef: Quat::identity(),
    };
    let config = EngineConfig::default();
    let mut engine = Engine::new(&config, &broadcast, Epoch::from_str(start)?, &state)?;

    let mut out = BufWriter::new(File::create(out)?);
    let faults = Faults::default();
    let mut iq = vec![Iq16::default(); STEP_SAMPLES];
    let mut busy = Duration::ZERO;
    for _ in 0..steps {
        let began = Instant::now();
        engine.step(&state, &faults, &mut iq)?;
        busy += began.elapsed();
        write_iq(&mut out, &iq)?;
    }
    out.flush()?;
    let load = 100.0 * busy.as_secs_f64() / f64::from(seconds);
    println!("{} satellites, {load:.1}% of a core", engine.sky().count());
    Ok(())
}
