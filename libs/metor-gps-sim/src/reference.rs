//! Values saved from gps-sdr-sim. `tests/data/README.md` says how.

use crate::{Broadcast, Epoch, Prn, Vec3};
use hifitime::TimeScale;

const RINEX: &str = include_str!("../tests/data/brdc0010.22n");
const REFERENCE: &str = include_str!("../tests/data/reference.txt");

pub(crate) struct Reference {
    pub time: Epoch,
    /// The receiver's position.
    pub site: Vec3,
    pub sats: Vec<Sat>,
    pub ranges: Vec<Range>,
    pub words: Vec<Words>,
}

pub(crate) struct Sat {
    pub prn: Prn,
    pub pos_ecef: [f64; 3],
    pub clock: f64,
}

pub(crate) struct Range {
    pub prn: Prn,
    pub azimuth: f64,
    pub elevation: f64,
    pub range: f64,
    pub pseudorange: f64,
    pub ionosphere: f64,
}

pub(crate) struct Words {
    pub prn: Prn,
    pub subframe: u32,
    pub words: [u32; 10],
}

pub(crate) fn broadcast() -> Broadcast {
    Broadcast::from_rinex(RINEX).unwrap()
}

pub(crate) fn load() -> Reference {
    let rows = |tag| {
        REFERENCE.lines().filter_map(move |line| {
            let mut fields = line.split(' ');
            (fields.next() == Some(tag)).then(|| fields.collect::<Vec<_>>())
        })
    };
    let time = rows("time").next().unwrap();
    let seconds: u64 = time[1].parse().unwrap();
    Reference {
        time: Epoch::from_time_of_week(
            time[0].parse().unwrap(),
            seconds * 1_000_000_000,
            TimeScale::GPST,
        ),
        site: Vec3::from_buf(numbers(&rows("site").next().unwrap())),
        ranges: rows("range").map(|row| Range::parse(&row)).collect(),
        sats: rows("sat").map(|row| Sat::parse(&row)).collect(),
        words: rows("words").map(|row| Words::parse(&row)).collect(),
    }
}

fn prn(row: &[&str]) -> Prn {
    Prn::new(row[0].parse().unwrap()).unwrap()
}

fn numbers<const N: usize>(row: &[&str]) -> [f64; N] {
    std::array::from_fn(|i| row[i].parse().unwrap())
}

impl Range {
    fn parse(row: &[&str]) -> Self {
        let [azimuth, elevation, range, pseudorange, ionosphere] = numbers(&row[1..]);
        Self {
            prn: prn(row),
            azimuth,
            elevation,
            range,
            pseudorange,
            ionosphere,
        }
    }
}

impl Words {
    fn parse(row: &[&str]) -> Self {
        let word = |i: usize| u32::from_str_radix(row[i + 2], 16).unwrap();
        Self {
            prn: prn(row),
            subframe: row[1].parse().unwrap(),
            words: std::array::from_fn(word),
        }
    }
}

impl Sat {
    fn parse(row: &[&str]) -> Self {
        let [x, y, z, clock] = numbers(&row[1..]);
        Self {
            prn: prn(row),
            pos_ecef: [x, y, z],
            clock,
        }
    }
}
