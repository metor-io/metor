//! Writes the simulated GPS L1 C/A signal at a fixed site to a binary file of 16-bit IQ samples.
//!
//! ```text
//! cargo run --release -p metor-gps-sim --example static_site -- \
//!     <rinex> <start> <latitude> <longitude> <altitude> <seconds> <out>
//! ```

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::str::FromStr;
use std::time::{Duration, Instant};

use metor_gps_sim::{
    Broadcast, Engine, EngineConfig, Epoch, Geodetic, Iq16, STEP_SAMPLES, VehicleState,
};

const USAGE: &str = "static_site <rinex> <start> <latitude> <longitude> <altitude> <seconds> <out>";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [rinex, start, latitude, longitude, altitude, seconds, out] = &args[..] else {
        return Err(USAGE.into());
    };
    let site = Geodetic::from_degrees(latitude.parse()?, longitude.parse()?, altitude.parse()?);
    let seconds: u32 = seconds.parse()?;
    if seconds == 0 {
        return Err("seconds must be positive".into());
    }
    let steps = u64::from(seconds) * 1_000;
    let broadcast = Broadcast::from_rinex(&fs::read_to_string(rinex)?)?;
    let state = VehicleState::stationary(site.to_ecef());
    let mut engine = Engine::new(
        EngineConfig::default(),
        broadcast,
        Epoch::from_str(start)?,
        &state,
    )?;

    let mut out = BufWriter::new(File::create(out)?);
    let mut iq = Box::new([Iq16::ZERO; STEP_SAMPLES]);
    let mut busy = Duration::ZERO;
    for _ in 0..steps {
        let began = Instant::now();
        engine.step(&state, &mut iq);
        busy += began.elapsed();
        Iq16::write_slice_ne(&*iq, &mut out)?;
    }
    out.flush()?;
    let load = 100.0 * busy.as_secs_f64() / f64::from(seconds);
    println!("{} satellites, {load:.1}% of a core", engine.sky().count());
    Ok(())
}
