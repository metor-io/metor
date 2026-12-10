//! Values saved from gps-sdr-sim. `tests/data/README.md` says how.

use crate::{Broadcast, Epoch, Prn};
use hifitime::TimeScale;

const RINEX: &str = include_str!("../tests/data/brdc0010.22n");
const REFERENCE: &str = include_str!("../tests/data/reference.txt");

pub struct Reference {
    pub time: Epoch,
    pub sats: Vec<Sat>,
    pub words: Vec<Words>,
}

pub struct Sat {
    pub prn: Prn,
    pub pos_ecef: [f64; 3],
    pub clock: f64,
}

pub struct Words {
    pub prn: Prn,
    pub subframe: u32,
    pub words: [u32; 10],
}

pub fn broadcast() -> Broadcast {
    Broadcast::from_rinex(RINEX).unwrap()
}

pub fn load() -> Reference {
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
        sats: rows("sat").map(|row| Sat::parse(&row)).collect(),
        words: rows("words").map(|row| Words::parse(&row)).collect(),
    }
}

fn prn(row: &[&str]) -> Prn {
    Prn::new(row[0].parse().unwrap()).unwrap()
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
        let number = |i: usize| row[i].parse::<f64>().unwrap();
        Self {
            prn: prn(row),
            pos_ecef: [number(1), number(2), number(3)],
            clock: number(4),
        }
    }
}
