//! Decodes signals with GNSS-SDR.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{Prn, V3};

const CONFIG: &str = include_str!("../data/gnss-sdr.conf");

/// Fixes by the second of the UTC day.
pub type Fixes = BTreeMap<u32, V3>;
/// Each satellite's C/N0, by the second since the start.
pub type Strengths = BTreeMap<(Prn, u32), f64>;

pub fn site([latitude, longitude, altitude]: [f64; 3]) -> Geodetic {
    Geodetic::from_degrees(latitude, longitude, altitude)
}

/// A directory that is deleted when done, as a signal is over a gigabyte.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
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

/// Runs GNSS-SDR on `signal.bin` in `dir`, and returns what it prints.
pub fn decode(dir: &Path, doppler: u32) -> String {
    let config = CONFIG.replace("DOPPLER_MAX", &doppler.to_string());
    fs::write(dir.join("gnss-sdr.conf"), config).unwrap();
    let output = Command::new("gnss-sdr")
        .args(["--config_file=gnss-sdr.conf", "--log_dir=."])
        .current_dir(dir)
        .output()
        .expect("GNSS-SDR should run");
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{}: {printed}", output.status);
    printed
}

/// The RINEX observations that GNSS-SDR left in `dir`.
pub fn observations(dir: &Path) -> String {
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

pub fn read_fixes(printed: &str) -> Fixes {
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

/// Each satellite's C/N0, by the second since `start`, a second of the day.
pub fn read_strengths(observations: &str, start: u32) -> Strengths {
    const DAY_SECONDS: u32 = 86_400;
    let mut second = None;
    let mut strengths = Strengths::new();
    for line in observations.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [">", _, _, _, hours, minutes, secs, ..] = &fields[..] {
            second = [hours, minutes, secs]
                .into_iter()
                .map(|field| field.parse().ok())
                .collect();
            continue;
        }
        let of_day = second.clone().and_then(day_second);
        let prn = line.strip_prefix('G').and_then(|rest| rest.get(..2));
        let prn = prn.and_then(|prn| Prn::new(prn.trim().parse().ok()?).ok());
        // RINEX 3 fixed columns: 3-char SV + three 16-char obs (C1C, L1C, D1C)
        // followed by 14-char S1C value at columns 51..65.
        let cn0 = line.get(51..65).and_then(|field| field.trim().parse().ok());
        if let (Some(of_day), Some(prn), Some(cn0)) = (of_day, prn, cn0) {
            let elapsed = (of_day + DAY_SECONDS - start % DAY_SECONDS) % DAY_SECONDS;
            strengths.insert((prn, elapsed), cn0);
        }
    }
    strengths
}
