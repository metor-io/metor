use std::convert::Infallible;

use super::*;
use crate::BLOCK_SAMPLES;
use crate::ahead::BlockScheduler;
use crate::fake::FakeRadio;
use crate::power::{Db, Dbfs, Dbm};
use crate::sender::{Fault, MuteReason, RfState, Session};

fn plan() -> PowerPlan {
    PowerPlan::new(Db(30.0), Dbm(-85.0), Dbfs(-21.3)).unwrap()
}

/// About the plan's signal.
const SAMPLE: Iq16 = Iq16::new(2_000, 2_000);
const LEAD_MS: u64 = 80;
const LEAD_NANOS: i64 = (LEAD_MS as i64) * 1_000_000;

fn queued(run: u64, block: u64) -> QueuedBlock {
    QueuedBlock {
        run: RunId::new(run).unwrap(),
        first_sample: block * BLOCK_SAMPLES as u64,
        valid: true,
        samples: vec![SAMPLE; BLOCK_SAMPLES],
    }
}

fn next(run: u64, block: u64) -> NextBlock {
    NextBlock {
        run: RunId::new(run).unwrap(),
        first_sample: block * BLOCK_SAMPLES as u64,
        leaves_at: None,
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
    queue.extend((0..MAX_QUEUED_BLOCKS as u64 + 2).map(|block| queued(1, block)));
    assert_eq!(queue.blocks.len(), MAX_QUEUED_BLOCKS);
    assert_eq!(queue.take(&next(1, 0)), None);
    assert_eq!(queue.take(&next(1, 2)), Some(queued(1, 2)));
}

/// A thread fed as a target would feed it.
struct Rig {
    radio: FakeRadio,
    rf: RfThread,
    scheduler: BlockScheduler,
    feed: bool,
    arm: Option<Session>,
}

impl Rig {
    fn new() -> Self {
        let radio = FakeRadio::paced();
        let halves = (radio.clone(), radio.clone());
        let rf = RfThread::spawn(plan(), move || Ok::<_, Infallible>(halves)).unwrap();
        Self {
            radio,
            rf,
            scheduler: BlockScheduler::new(Duration::from_millis(LEAD_MS)),
            feed: true,
            arm: None,
        }
    }

    /// Runs a 10 ms cycle.
    fn cycle(&mut self) -> Option<RfReport> {
        let now = HostTime::now();
        let report = self.rf.report().unwrap();
        if let Some(session) = self.arm {
            let _ = self.rf.send(SenderInput::Armed(session, now));
        }
        let mark = report.and_then(|report| report.mark);
        if let Some(mark) = mark.filter(|_| self.feed) {
            while let Some(next) = self.scheduler.next_block(mark, now.wall) {
                let _ = self.rf.queue(queued(
                    next.run.get(),
                    next.first_sample / BLOCK_SAMPLES as u64,
                ));
            }
        }
        thread::sleep(Duration::from_millis(10));
        report
    }

    fn run_until(&mut self, what: &str, done: impl Fn(&RfReport) -> bool) -> RfReport {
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
        self.radio.is_loud() && !self.radio.sends_zeros()
    }
}

#[test]
fn test_it_sends_what_it_is_fed_once_armed() {
    let mut rig = Rig::new();
    rig.run_until("streaming", |r| r.mark.is_some());
    rig.run(300);
    assert!(!rig.radio.is_loud());
    rig.arm = Some(Session::new(1));
    let report = rig.run_until("on", |r| r.radio.rf.is_active());
    assert!(rig.heard());
    let waiting = report.buffered_nanos.unwrap();
    assert!((0..LEAD_NANOS).contains(&waiting), "{waiting}");
    assert_eq!(report.radio.starved, 0);
}

#[test]
fn test_not_being_fed_mutes_until_armed_again() {
    let mut rig = Rig::new();
    rig.arm = Some(Session::new(1));
    rig.run_until("on", |r| r.radio.rf.is_active());
    rig.feed = false;
    let starved = RfState::Muted(MuteReason::Fault(Fault::Starved));
    let report = rig.run_until("starved", |r| r.radio.rf == starved);
    assert_eq!(report.radio.starved, 1);
    assert!(!rig.radio.is_loud());

    rig.feed = true;
    rig.run(300);
    assert!(!rig.radio.is_loud());
    rig.arm = Some(Session::new(2));
    rig.run_until("on again", |r| r.radio.rf.is_active());
    assert!(rig.heard());
}

#[test]
fn test_dropping_it_mutes() {
    let mut rig = Rig::new();
    rig.arm = Some(Session::new(1));
    rig.run_until("on", |r| r.radio.rf.is_active());
    let radio = rig.radio.clone();
    drop(rig);
    assert_eq!(radio.log().gain, Some(0.0));
}

#[test]
fn test_why_it_ended_is_reported_once() {
    let open = || Err::<(FakeRadio, FakeRadio), _>("no such radio");
    let mut rf = RfThread::spawn(plan(), open).unwrap();
    assert_eq!(ended(&mut rf).to_string(), "no such radio");
    assert!(rf.report().unwrap().is_none());
}

fn ended(rf: &mut RfThread) -> RfThreadError {
    let start = Instant::now();
    loop {
        match rf.report() {
            Err(error) => return error,
            Ok(_) => assert!(start.elapsed() < Duration::from_secs(5)),
        }
        thread::sleep(Duration::from_millis(1));
    }
}
