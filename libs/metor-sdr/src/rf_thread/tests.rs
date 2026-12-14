use std::convert::Infallible;

use super::*;
use crate::BLOCK_SAMPLES;
use crate::ahead::Ahead;
use crate::fake::Fake;
use crate::power::PowerError;
use crate::sender::{Fault, Muted, Session};

const PLAN: PowerPlan = PowerPlan {
    attenuation: 30.0,
    level: -85.0,
    signal: -21.3,
};
/// About the plan's signal.
const SAMPLE: Iq16 = Iq16 { i: 2_000, q: 2_000 };
const LEAD: i64 = 40_000_000;

fn queued(run: u64, block: u64) -> Queued {
    Queued {
        run,
        first: block * BLOCK_SAMPLES as u64,
        valid: true,
        samples: vec![SAMPLE; BLOCK_SAMPLES],
    }
}

fn next(run: u64, block: u64) -> Next {
    Next {
        run,
        first: block * BLOCK_SAMPLES as u64,
        leaves: None,
    }
}

#[test]
fn test_the_queue_gives_the_block_due() {
    let mut queue = Queue::default();
    queue.extend([queued(1, 0), queued(1, 1), queued(1, 3)].into_iter());
    assert_eq!(queue.take(&next(1, 1)), Some(queued(1, 1)));
    assert_eq!(queue.take(&next(1, 2)), None);
    assert_eq!(queue.take(&next(1, 3)), Some(queued(1, 3)));
    assert_eq!(queue.take(&next(1, 4)), None);
}

#[test]
fn test_the_queue_drops_other_runs() {
    let mut queue = Queue::default();
    queue.extend([queued(1, 5), queued(2, 0)].into_iter());
    assert_eq!(queue.take(&next(2, 0)), Some(queued(2, 0)));
}

#[test]
fn test_the_queue_is_bounded() {
    let mut queue = Queue::default();
    queue.extend((0..QUEUED as u64 + 2).map(|block| queued(1, block)));
    assert_eq!(queue.blocks.len(), QUEUED);
    assert_eq!(queue.take(&next(1, 0)), None);
    assert_eq!(queue.take(&next(1, 2)), Some(queued(1, 2)));
}

/// A thread fed as a target would feed it.
struct Rig {
    radio: Fake,
    rf: RfThread,
    ahead: Ahead,
    feed: bool,
    arm: Option<Session>,
}

impl Rig {
    fn new() -> Self {
        let radio = Fake::paced();
        let halves = (radio.clone(), radio.clone());
        let rf = RfThread::spawn(PLAN, move || Ok::<_, Infallible>(halves)).unwrap();
        Self {
            radio,
            rf,
            ahead: Ahead::new(LEAD),
            feed: true,
            arm: None,
        }
    }

    /// Runs a 10 ms cycle.
    fn cycle(&mut self) -> Option<Report> {
        let now = HostTime::now();
        let report = self.rf.report().unwrap();
        if let Some(session) = self.arm {
            self.rf.send(Input::Armed(session, now));
        }
        let mark = report.and_then(|report| report.mark);
        if let Some(mark) = mark.filter(|_| self.feed) {
            while let Some(next) = self.ahead.next(&mark, now.wall) {
                self.rf
                    .queue(queued(next.run, next.first / BLOCK_SAMPLES as u64));
            }
        }
        thread::sleep(Duration::from_millis(10));
        report
    }

    fn run_until(&mut self, what: &str, done: impl Fn(&Report) -> bool) -> Report {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(10), "never {what}");
            if let Some(report) = self.cycle().filter(&done) {
                return report;
            }
        }
    }

    /// Runs for `ms` milliseconds.
    fn run(&mut self, ms: u64) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(ms) {
            self.cycle();
        }
    }

    fn heard(&self) -> bool {
        self.radio.loud() && !self.radio.sends_zeros()
    }
}

#[test]
fn test_it_sends_what_it_is_fed_once_armed() {
    let mut rig = Rig::new();
    rig.run_until("streaming", |r| r.mark.is_some());
    rig.run(300);
    assert!(!rig.radio.loud());
    rig.arm = Some(Session(1));
    let report = rig.run_until("on", |r| r.radio.rf.is_ok());
    assert!(rig.heard());
    let waiting = report.waiting.unwrap();
    assert!((0..LEAD).contains(&waiting), "{waiting}");
    assert_eq!(report.radio.starved, 0);
}

#[test]
fn test_not_being_fed_mutes_until_armed_again() {
    let mut rig = Rig::new();
    rig.arm = Some(Session(1));
    rig.run_until("on", |r| r.radio.rf.is_ok());
    rig.feed = false;
    let starved = Err(Muted::Fault(Fault::Starved));
    let report = rig.run_until("starved", |r| r.radio.rf == starved);
    assert_eq!(report.radio.starved, 1);
    assert!(!rig.radio.loud());

    rig.feed = true;
    rig.run(300);
    assert!(!rig.radio.loud());
    rig.arm = Some(Session(2));
    rig.run_until("on again", |r| r.radio.rf.is_ok());
    assert!(rig.heard());
}

#[test]
fn test_dropping_it_mutes() {
    let mut rig = Rig::new();
    rig.arm = Some(Session(1));
    rig.run_until("on", |r| r.radio.rf.is_ok());
    let radio = rig.radio.clone();
    drop(rig);
    assert_eq!(radio.log().gain, Some(0.0));
}

#[test]
fn test_why_it_ended_is_reported_once() {
    let open = || Err::<(Fake, Fake), _>("no such radio");
    let mut rf = RfThread::spawn(PLAN, open).unwrap();
    assert_eq!(ended(&mut rf), "no such radio");
    assert!(rf.report().unwrap().is_none());
}

#[test]
fn test_an_unsafe_plan_ends_it() {
    let plan = PowerPlan {
        attenuation: 10.0,
        ..PLAN
    };
    let halves = (Fake::default(), Fake::default());
    let mut rf = RfThread::spawn(plan, move || Ok::<_, Infallible>(halves)).unwrap();
    assert_eq!(ended(&mut rf), PowerError::Attenuation(10.0).to_string());
}

fn ended(rf: &mut RfThread) -> String {
    let start = Instant::now();
    loop {
        match rf.report() {
            Err(error) => return error,
            Ok(_) => assert!(start.elapsed() < Duration::from_secs(5)),
        }
        thread::sleep(Duration::from_millis(1));
    }
}
