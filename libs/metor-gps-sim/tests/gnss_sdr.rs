//! Decodes the simulated signal with GNSS-SDR. Run with `just gps-check`.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_2;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::Command;

use metor_gps_sim::broadcast::Klobuchar;
use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::iq::write_iq;
use metor_gps_sim::{
    Antenna, Broadcast, Engine, EngineConfig, Epoch, Faults, GainPattern, Iq16, Prn, Quat, V3,
    VehicleState,
};

const RINEX: &str = include_str!("data/brdc0010.22n");
const CONFIG: &str = include_str!("data/gnss-sdr.conf");
/// The start of a frame, half an hour into 2022.
const WEEK: u32 = 2190;
const SECOND: u32 = 520_200;
const DAY: f64 = 86_400.0;
/// Enough for GNSS-SDR's first fix and 30 s more.
const SECONDS: u32 = 75;
const MIN_FIXES: usize = 15;
/// The Doppler (Hz) that GNSS-SDR searches for a slow vehicle, and in orbit.
const SLOW: u32 = 5_000;
const ORBITAL: u32 = 50_000;
/// With noise, GNSS-SDR sometimes loses a satellite and strays for a fix.
const NOISY_SHARE: f64 = 0.9;
/// The largest error allowed in C/N0 (dB).
const CN0_TOLERANCE: f64 = 2.0;

const TOKYO: [f64; 3] = [35.681298, 139.766247, 10.0];

/// Something to simulate and decode.
struct Scenario {
    name: &'static str,
    broadcast: Broadcast,
    config: EngineConfig,
    /// The vehicle, so many seconds after the start.
    motion: Box<dyn Fn(f64) -> VehicleState>,
    /// Where the antenna is when the vehicle is at a state.
    antenna: fn(&VehicleState) -> V3,
    doppler: u32,
    /// The largest error allowed in a fix (m).
    tolerance: f64,
    /// The share of fixes that must be within it.
    share: f64,
}

/// Fixes by the second of the UTC day.
type Fixes = BTreeMap<u32, V3>;
/// Each satellite's C/N0, by the second since the start.
type Strengths = BTreeMap<(Prn, u32), f64>;

fn site([latitude, longitude, altitude]: [f64; 3]) -> Geodetic {
    Geodetic {
        latitude: latitude.to_radians(),
        longitude: longitude.to_radians(),
        altitude,
    }
}

fn rinex() -> Broadcast {
    Broadcast::from_rinex(RINEX).unwrap()
}

fn start() -> Epoch {
    Epoch::from_gpst_seconds(f64::from(WEEK) * 604_800.0 + f64::from(SECOND))
}

fn fixed(name: &'static str, place: [f64; 3]) -> Scenario {
    let site = site(place);
    let state = VehicleState {
        pos_ecef: site.to_ecef(),
        body_to_ecef: site.enu_to_ecef(),
    };
    Scenario {
        name,
        broadcast: rinex(),
        config: EngineConfig::default(),
        motion: Box::new(move |_| state),
        antenna: |state| state.pos_ecef,
        doppler: SLOW,
        tolerance: 5.0,
        share: 1.0,
    }
}

/// A noisy signal to a patch antenna on top of the vehicle.
fn noisy(lever_arm: V3) -> EngineConfig {
    let gain = [(0.0, 0.0), (60.0, -4.0), (90.0, -6.0), (120.0, -10.0)];
    let gain = gain.map(|(angle, gain): (f64, f64)| (angle.to_radians(), gain));
    let gain = GainPattern::new(gain.to_vec()).unwrap();
    EngineConfig {
        antenna: Antenna::new(lever_arm, V3::from_buf([0.0, 0.0, 1.0]), gain).unwrap(),
        noise: Some(1),
        ..Default::default()
    }
}

/// From the aircraft's origin, forward, left, and up (m).
const LEVER_ARM: [f64; 3] = [2.0, 0.0, 0.5];

/// An aircraft that circles to the left.
fn circling(seconds: f64) -> VehicleState {
    const SPEED: f64 = 60.0;
    const RADIUS: f64 = 600.0;
    const BANK: f64 = 31.0;
    let center = Geodetic {
        altitude: 500.0,
        ..site(TOKYO)
    };
    let angle = SPEED / RADIUS * seconds;
    let (sin, cos) = angle.sin_cos();
    let enu = V3::from_buf([RADIUS * cos, RADIUS * sin, 0.0]);
    let heading = Quat::from_axis_angle(V3::from_buf([0.0, 0.0, 1.0]), angle + FRAC_PI_2);
    let bank = Quat::from_axis_angle(V3::from_buf([1.0, 0.0, 0.0]), -BANK.to_radians());
    VehicleState {
        pos_ecef: center.to_ecef() + center.enu_to_ecef() * enu,
        body_to_ecef: center.enu_to_ecef() * heading * bank,
    }
}

/// A circular orbit 400 km up, with the antenna facing away from the Earth.
fn orbiting(seconds: f64) -> VehicleState {
    const RADIUS: f64 = 6_778e3;
    const INCLINATION: f64 = 51.6;
    let angle = 0.6 + 1.1314e-3 * seconds;
    let earth = 7.292_115e-5 * seconds;
    let (sin_i, cos_i) = INCLINATION.to_radians().sin_cos();
    let (x, y) = (RADIUS * angle.cos(), RADIUS * angle.sin());
    let inertial = V3::from_buf([x, y * cos_i, y * sin_i]);
    let axis = V3::from_buf([0.0, 0.0, 1.0]);
    let pos_ecef = Quat::from_axis_angle(axis, -earth) * inertial;
    VehicleState {
        pos_ecef,
        body_to_ecef: Geodetic::from_ecef(&pos_ecef).enu_to_ecef(),
    }
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_tokyo() {
    check(&fixed("tokyo", TOKYO));
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_santiago() {
    check(&fixed("santiago", [-33.448900, -70.669300, 570.0]));
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_tromso() {
    check(&fixed("tromso", [69.649200, 18.955300, 50.0]));
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_aircraft() {
    let result = check(&Scenario {
        name: "aircraft",
        config: noisy(V3::from_buf(LEVER_ARM)),
        motion: Box::new(circling),
        antenna: |state| state.pos_ecef + state.body_to_ecef * V3::from_buf(LEVER_ARM),
        tolerance: 10.0,
        share: NOISY_SHARE,
        ..fixed("", TOKYO)
    });
    check_strengths(&result.heard, &result.sent);
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_orbit() {
    let mut broadcast = rinex();
    // A receiver corrects for all of the ionosphere, and only some of it is
    // above this one, so it is kept thin.
    broadcast.klobuchar = Klobuchar {
        alpha: [0.0; 4],
        beta: [0.0; 4],
    };
    check(&Scenario {
        name: "orbit",
        broadcast,
        config: noisy(V3::from_buf([0.0; 3])),
        motion: Box::new(orbiting),
        doppler: ORBITAL,
        tolerance: 10.0,
        share: NOISY_SHARE,
        ..fixed("", TOKYO)
    });
}

#[test]
#[ignore = "needs GNSS-SDR"]
fn test_synthetic_orbits() {
    let klobuchar = rinex().klobuchar;
    let end = start() + f64::from(SECONDS) * hifitime::Unit::Second;
    check(&Scenario {
        name: "synthetic",
        broadcast: Broadcast::synthetic(start()..end, klobuchar),
        ..fixed("", TOKYO)
    });
}

#[test]
fn test_fixes_are_read_from_colored_text() {
    let line = "\u{1b}[34mPosition at 2022-Jan-01 00:30:55.000000 UTC using 9 observations is \
                Lat = -35.5 [deg], Long = 139.25 [deg], Height = -3.5 [m]\u{1b}[0m";
    let fixes = read_fixes(&format!(
        "noise\n{line}\n{line}\nCurrent receiver time: 55 s\n"
    ));
    let found: Vec<_> = fixes.into_iter().collect();
    assert_eq!(found, [(1_855, site([-35.5, 139.25, -3.5]).to_ecef())]);
}

#[test]
fn test_strengths_are_read_from_observations() {
    let text = "header\n> 2022 01 01 00 31 14.0000000  0  2\n\
                G14  24965189.057 7 131192966.249 7     -2250.109 7        45.032   \n\
                G23  21158518.001 7 111188761.135 7      2274.132 7        44.677   \n";
    let prn = |n| Prn::new(n).unwrap();
    let expected = [((prn(14), 74), 45.032), ((prn(23), 74), 44.677)];
    assert_eq!(read_strengths(text), BTreeMap::from(expected));
}

struct Checked {
    heard: Strengths,
    sent: Strengths,
}

/// Simulates and decodes a scenario, and asserts that its fixes are right.
fn check(scenario: &Scenario) -> Checked {
    let name = scenario.name;
    let dir = Scratch::new(name);
    let sent = write_signal(&dir.0.join("signal.bin"), scenario);
    let fixes = read_fixes(&decode(&dir.0, scenario.doppler));
    let truth = |second| (scenario.antenna)(&(scenario.motion)(second));
    match compare(&fixes, truth, scenario) {
        Ok(summary) => println!("{name}: {summary}"),
        Err(error) => panic!("{name}: {error}"),
    }

    let wrong = |second| truth(second) + V3::from_buf([30.0, 0.0, 0.0]);
    let wrong = compare(&fixes, wrong, scenario);
    assert!(wrong.is_err(), "{name}: a wrong path passed");
    Checked {
        heard: read_strengths(&observations(&dir.0)),
        sent,
    }
}

/// A directory that is deleted when done, as a signal is over a gigabyte.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("gnss-sdr-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Writes a scenario's signal, and returns how strong each satellite was.
fn write_signal(path: &Path, scenario: &Scenario) -> Strengths {
    let Scenario {
        broadcast,
        config,
        motion,
        ..
    } = scenario;
    let mut engine = Engine::new(config, broadcast, start(), &motion(0.0)).unwrap();
    let mut out = BufWriter::new(File::create(path).unwrap());
    let mut iq = vec![Iq16::default(); STEP_SAMPLES];
    let mut strengths = Strengths::new();
    for millis in 1..=SECONDS * 1_000 {
        let state = motion(f64::from(millis) * 1e-3);
        engine.step(&state, &Faults::default(), &mut iq).unwrap();
        write_iq(&mut out, &iq).unwrap();
        if millis % 1_000 == 0 {
            let views = engine.sky();
            strengths.extend(views.map(|view| ((view.prn, millis / 1_000), view.cn0)));
        }
    }
    out.into_inner().unwrap();
    strengths
}

/// Runs GNSS-SDR on `signal.bin` in `dir`, and returns what it prints.
fn decode(dir: &Path, doppler: u32) -> String {
    let config = CONFIG.replace("DOPPLER_MAX", &doppler.to_string());
    fs::write(dir.join("gnss-sdr.conf"), config).unwrap();
    let output = Command::new("gnss-sdr")
        .args(["--config_file=gnss-sdr.conf", "--log_dir=."])
        .current_dir(dir)
        .output()
        .expect("GNSS-SDR should run; `just gps-check` provides it");
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{}: {printed}", output.status);
    printed
}

/// The RINEX observations that GNSS-SDR left in `dir`.
fn observations(dir: &Path) -> String {
    let paths = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let is_observations = |path: &PathBuf| {
        let extension = path.extension().unwrap_or_default().to_string_lossy();
        extension.len() == 3 && extension.ends_with('O')
    };
    let path = paths.into_iter().find(is_observations);
    fs::read_to_string(path.expect("GNSS-SDR should write observations")).unwrap()
}

fn read_fixes(printed: &str) -> Fixes {
    printed.lines().filter_map(read_fix).collect()
}

fn read_fix(line: &str) -> Option<(u32, V3)> {
    let (_, line) = line.split_once("Position at ")?;
    let (time, _) = line.split_once(" UTC")?;
    let (_, time) = time.split_once(' ')?;
    let value = |name: &str| {
        let (_, rest) = line.split_once(name)?;
        rest.split_whitespace().next()?.parse::<f64>().ok()
    };
    let place = [value("Lat = ")?, value("Long = ")?, value("Height = ")?];
    let fields = time.split(':').map(|field| field.parse().ok());
    let second = day_second(fields.collect::<Option<Vec<f64>>>()?)?;
    Some((second, site(place).to_ecef()))
}

/// The second of the day at some hours, minutes, and seconds.
fn day_second(fields: Vec<f64>) -> Option<u32> {
    let [hours, minutes, seconds] = fields[..] else {
        return None;
    };
    let second = hours * 3_600.0 + minutes * 60.0 + seconds;
    (second.fract() == 0.0).then_some(second as u32)
}

fn read_strengths(observations: &str) -> Strengths {
    let mut second = None;
    let mut strengths = Strengths::new();
    for line in observations.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [">", _, _, _, time @ .., _, _] = &fields[..] {
            second = time.iter().map(|field| field.parse().ok()).collect();
            continue;
        }
        let of_day = second.clone().and_then(day_second);
        let prn = line.strip_prefix('G').and_then(|rest| rest.get(..2));
        let prn = prn.and_then(|prn| Prn::new(prn.trim().parse().ok()?).ok());
        let cn0 = fields.last().and_then(|field| field.parse().ok());
        if let (Some(of_day), Some(prn), Some(cn0)) = (of_day, prn, cn0) {
            let of_day_at_start = SECOND % DAY as u32;
            strengths.insert((prn, of_day.abs_diff(of_day_at_start)), cn0);
        }
    }
    strengths
}

/// Whether there are enough fixes, and enough of them are close.
fn compare(
    fixes: &Fixes,
    truth: impl Fn(f64) -> V3,
    scenario: &Scenario,
) -> Result<String, String> {
    if fixes.len() < MIN_FIXES {
        return Err(format!("only {} fixes", fixes.len()));
    }
    /// How far UTC is behind GPS time (s).
    const LEAP_SECONDS: f64 = 18.0;
    let utc_start = f64::from(SECOND) % DAY - LEAP_SECONDS;
    let error = |(second, fix): (&u32, &V3)| -> f64 {
        let elapsed = f64::from(*second) - utc_start;
        (*fix - truth(elapsed)).norm().into_buf()
    };
    let errors: Vec<f64> = fixes.iter().map(error).collect();
    let close = errors.iter().filter(|error| **error <= scenario.tolerance);
    let (close, all) = (close.count(), errors.len());
    let worst = errors.into_iter().fold(0.0, f64::max);
    let summary = format!(
        "{close} of {all} fixes within {} m, the worst {worst:.1} m off",
        scenario.tolerance
    );
    let enough = close as f64 >= scenario.share * all as f64;
    if enough { Ok(summary) } else { Err(summary) }
}

/// Asserts that each satellite was heard about as strongly as it was sent.
fn check_strengths(heard: &Strengths, sent: &Strengths) {
    let mut errors: BTreeMap<Prn, Vec<f64>> = BTreeMap::new();
    for (key, cn0) in heard {
        if let Some(sent) = sent.get(key) {
            errors.entry(key.0).or_default().push(cn0 - sent);
        }
    }
    assert!(errors.len() >= 4, "only {} satellites", errors.len());
    for (prn, errors) in errors {
        let mean = errors.iter().sum::<f64>() / errors.len() as f64;
        println!("{prn}: {mean:+.1} dB over {} s", errors.len());
        assert!(mean.abs() < CN0_TOLERANCE, "{prn}: {mean:+.1} dB");
    }
}
