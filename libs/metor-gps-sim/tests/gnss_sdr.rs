//! Decodes the simulated signal with GNSS-SDR. Run with `just gps-check`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::Command;

use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::iq::write_iq;
use metor_gps_sim::{Broadcast, Engine, EngineConfig, Epoch, Faults, Iq16, Quat, VehicleState};

const RINEX: &str = include_str!("data/brdc0010.22n");
const CONFIG: &str = include_str!("data/gnss-sdr.conf");
/// The start of a frame, half an hour into 2022.
const WEEK: u32 = 2190;
const SECOND: u64 = 520_200;
/// Enough for GNSS-SDR's first fix and 30 s more.
const SECONDS: u32 = 75;
const MIN_FIXES: usize = 15;
/// The largest error allowed (m).
const TOLERANCE: f64 = 5.0;

/// Fixes by the time GNSS-SDR prints, as it prints some twice.
type Fixes = BTreeMap<String, Geodetic>;

fn site(latitude: f64, longitude: f64, altitude: f64) -> Geodetic {
    Geodetic {
        latitude: latitude.to_radians(),
        longitude: longitude.to_radians(),
        altitude,
    }
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_tokyo() {
    check_site("tokyo", site(35.681298, 139.766247, 10.0));
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_santiago() {
    check_site("santiago", site(-33.448900, -70.669300, 570.0));
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_tromso() {
    check_site("tromso", site(69.649200, 18.955300, 50.0));
}

#[test]
fn test_fixes_are_read_from_colored_text() {
    let line = "\u{1b}[34mPosition at 2022-Jan-01 00:30:55.000000 UTC using 9 observations is \
                Lat = -35.5 [deg], Long = 139.25 [deg], Height = -3.5 [m]\u{1b}[0m";
    let fixes = read_fixes(&format!(
        "noise\n{line}\n{line}\nCurrent receiver time: 55 s\n"
    ));
    let found: Vec<_> = fixes.into_values().collect();
    assert_eq!(found, [site(-35.5, 139.25, -3.5)]);
}

fn check_site(name: &str, site: Geodetic) {
    let dir = Scratch::new(name);
    write_signal(&dir.0.join("signal.bin"), site);
    let fixes = read_fixes(&decode(&dir.0));
    if let Err(error) = compare(&fixes, site) {
        panic!("{name}: {error}");
    }

    let wrong = Geodetic {
        altitude: site.altitude + 20.0,
        ..site
    };
    assert!(
        compare(&fixes, wrong).is_err(),
        "{name}: a wrong site passed"
    );
}

/// A directory that is deleted when done, as a signal is over a gigabyte.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("gnss-sdr-{name}"));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_signal(path: &Path, site: Geodetic) {
    let state = VehicleState {
        pos_ecef: site.to_ecef(),
        body_to_ecef: Quat::identity(),
    };
    let start = Epoch::from_gpst_seconds(f64::from(WEEK) * 604_800.0 + SECOND as f64);
    let broadcast = Broadcast::from_rinex(RINEX).unwrap();
    let mut engine = Engine::new(&EngineConfig::default(), &broadcast, start, &state).unwrap();
    let mut out = BufWriter::new(File::create(path).unwrap());
    let faults = Faults::default();
    let mut iq = vec![Iq16::default(); STEP_SAMPLES];
    for _ in 0..SECONDS * 1_000 {
        engine.step(&state, &faults, &mut iq).unwrap();
        write_iq(&mut out, &iq).unwrap();
    }
    out.into_inner().unwrap();
}

/// Runs GNSS-SDR on `signal.bin` in `dir`, and returns what it prints.
fn decode(dir: &Path) -> String {
    fs::write(dir.join("gnss-sdr.conf"), CONFIG).unwrap();
    let output = Command::new("gnss-sdr")
        .args(["--config_file=gnss-sdr.conf", "--log_dir=."])
        .current_dir(dir)
        .output()
        .expect("GNSS-SDR should run; `just gps-check` provides it");
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{}: {printed}", output.status);
    printed
}

fn read_fixes(printed: &str) -> Fixes {
    printed.lines().filter_map(read_fix).collect()
}

fn read_fix(line: &str) -> Option<(String, Geodetic)> {
    let (_, line) = line.split_once("Position at ")?;
    let (time, _) = line.split_once(" UTC")?;
    let value = |name: &str| {
        let (_, rest) = line.split_once(name)?;
        rest.split_whitespace().next()?.parse::<f64>().ok()
    };
    let fix = site(value("Lat = ")?, value("Long = ")?, value("Height = ")?);
    Some((time.to_owned(), fix))
}

/// Whether there are enough fixes, all close to `site`.
fn compare(fixes: &Fixes, site: Geodetic) -> Result<(), String> {
    if fixes.len() < MIN_FIXES {
        return Err(format!("only {} fixes", fixes.len()));
    }
    let truth = site.to_ecef();
    let mut worst = 0.0;
    for (time, fix) in fixes {
        let error: f64 = (fix.to_ecef() - truth).norm().into_buf();
        worst = f64::max(worst, error);
        if error > TOLERANCE {
            return Err(format!("{error:.1} m off at {time}"));
        }
    }
    println!("{} fixes, the worst {worst:.1} m off", fixes.len());
    Ok(())
}
