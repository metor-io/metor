use super::*;
use crate::fake::FakeRadio;
use crate::power::{Db, Dbfs, Dbm, PowerError};

const MS: i64 = 1_000_000;
const EPOCH: i64 = 1_700_000_000_000_000_000;

fn plan() -> PowerPlan {
    PowerPlan::new(Db(30.0), Dbm(-85.0), Dbfs(-21.3)).unwrap()
}

/// About the plan's signal.
const SAMPLE: Iq16 = Iq16::new(2_000, 2_000);

/// How a bench's maker gets a block wrong.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wrong {
    Missing,
    Run,
    Repeat,
    Skip,
    Short,
    Loud,
}

/// A bench with an operator, a maker of blocks, and a radio.
struct Bench {
    radio: FakeRadio,
    sender: Sender<FakeRadio>,
    /// Milliseconds since the start.
    t: i64,
    arm: Option<Session>,
    /// Milliseconds by which the host's wall clock has been set.
    set: i64,
    valid: bool,
    /// What the next block gets wrong.
    wrong: Option<Wrong>,
    samples: Vec<Iq16>,
    loud: Vec<Iq16>,
}

impl Bench {
    fn new() -> Self {
        let radio = FakeRadio::default();
        let mut bench = Self {
            radio: radio.clone(),
            sender: Sender::new(radio, plan()),
            t: 0,
            arm: None,
            set: 0,
            valid: true,
            wrong: None,
            samples: vec![SAMPLE; BLOCK_SAMPLES],
            loud: vec![Iq16::new(3_000, 3_000); BLOCK_SAMPLES],
        };
        bench.read_clock();
        bench
    }

    /// A bench with its RF on.
    fn armed() -> Self {
        let mut bench = Self::new();
        bench.arm = Some(Session::new(1));
        bench.run(5);
        assert!(bench.radio.is_loud());
        bench
    }

    fn now(&self) -> HostTime {
        HostTime {
            wall: WallTime::from_nanos(EPOCH + (self.t + self.set) * MS),
            steady: SteadyTime::from_nanos(self.t * MS),
        }
    }

    fn read_clock(&mut self) {
        let now = self.now();
        let reading =
            ClockReading::new(now, RadioTime::from_nanos(now.steady.as_nanos()), now).unwrap();
        self.sender.apply(SenderInput::Clock(reading));
    }

    fn step(&mut self) -> SendOutcome {
        let now = self.now();
        if let Some(session) = self.arm {
            self.sender.apply(SenderInput::Armed(session, now));
        }
        self.t += 1;
        let Some(next) = self.sender.next_block(now) else {
            return SendOutcome::NotStreaming;
        };
        let wrong = self.wrong.take();
        let mut block = Block {
            run: next.run,
            first_sample: next.first_sample,
            valid: self.valid,
            samples: &self.samples,
        };
        match wrong {
            None => {}
            Some(Wrong::Missing) => return self.sender.send(now, None),
            Some(Wrong::Run) => block.run = block.run.next(),
            Some(Wrong::Repeat) => block.first_sample -= BLOCK_SAMPLES as u64,
            Some(Wrong::Skip) => block.first_sample += BLOCK_SAMPLES as u64,
            Some(Wrong::Short) => block.samples = &self.samples[1..],
            Some(Wrong::Loud) => block.samples = &self.loud,
        }
        self.sender.send(now, Some(block))
    }

    fn run(&mut self, steps: i64) {
        for _ in 0..steps {
            self.step();
        }
    }

    /// Steps until the RF is off, and returns how many that took.
    fn time_to_mute(&mut self) -> i64 {
        let start = self.t;
        while self.radio.is_loud() {
            assert!(self.t - start < 500, "never muted");
            self.step();
        }
        assert!(self.radio.sends_zeros());
        self.t - start
    }

    fn muted(&self) -> MuteReason {
        self.sender.status(self.now()).rf.mute_reason().unwrap()
    }

    /// Asserts that this fault holds until the operator arms again.
    fn assert_faulted(&mut self, fault: Fault) {
        self.run(5);
        assert_eq!(self.muted(), fault.into());
        assert!(!self.radio.is_loud());

        // The same session resuming after a pause is not arming again.
        let session = self.arm.take();
        self.run(150);
        self.arm = session;
        self.run(5);
        assert!(!self.radio.is_loud());

        self.t += 1_000;
        self.arm = Some(Session::new(2));
        self.run(5);
        assert_eq!(self.sender.status(self.now()).rf, RfState::Active);
        assert!(self.radio.is_loud());
    }
}

#[test]
fn test_muted_until_armed() {
    let mut bench = Bench::new();
    bench.run(20);
    assert_eq!(bench.muted(), MuteReason::NotArmed);
    assert!(bench.radio.sends_zeros());
    assert!(!bench.radio.is_loud());
    bench.arm = Some(Session::new(1));
    bench.run(1);
    assert_eq!(bench.sender.status(bench.now()).rf, RfState::Active);
    assert_eq!(bench.radio.log().gain, Some(plan().gain().as_f64()));
    assert_eq!(bench.radio.log().last, bench.samples);
}

#[test]
fn test_muted_when_the_operator_stops() {
    let mut bench = Bench::armed();
    bench.arm = None;
    assert!(bench.time_to_mute() <= 101);
    assert_eq!(bench.muted(), MuteReason::NotArmed);
    bench.arm = Some(Session::new(1));
    bench.run(1);
    assert!(bench.radio.is_loud());
}

#[test]
fn test_muted_while_the_signal_is_not_valid() {
    let mut bench = Bench::armed();
    bench.valid = false;
    assert_eq!(bench.time_to_mute(), 1);
    assert_eq!(bench.muted(), MuteReason::Invalid);
    bench.valid = true;
    bench.run(1);
    assert!(bench.radio.is_loud());
}

#[test]
fn test_muted_until_the_clock_is_read() {
    let mut bench = Bench::new();
    bench.sender.timebase = None;
    bench.arm = Some(Session::new(1));
    bench.run(5);
    assert_eq!(bench.muted(), MuteReason::NoClock);
    assert!(!bench.radio.is_loud());
}

#[test]
fn test_radio_events_are_faults() {
    for (event, fault) in [
        (RadioEvent::Underrun, Fault::Underrun),
        (RadioEvent::Late, Fault::Late),
    ] {
        let mut bench = Bench::armed();
        bench.sender.apply(SenderInput::Event(event));
        bench.assert_faulted(fault);
        assert_eq!(bench.radio.log().starts, 2);
    }
}

#[test]
fn test_a_fault_ends_the_stream_once() {
    let mut bench = Bench::armed();
    for _ in 0..2 {
        bench.sender.apply(SenderInput::Event(RadioEvent::Underrun));
    }
    assert_eq!(bench.radio.log().stops, 1);
}

#[test]
fn test_a_stream_that_cannot_be_ended_is_still_left() {
    let mut bench = Bench::armed();
    bench.radio.log().stop_fails = true;
    bench.sender.apply(SenderInput::Event(RadioEvent::Underrun));
    assert_eq!(bench.sender.next_block(bench.now()), None);
    bench.assert_faulted(Fault::Underrun);
}

#[test]
fn test_radio_errors_are_faults() {
    let error = RadioError::Driver(7);
    let mut bench = Bench::armed();
    bench.radio.log().send_fails = true;
    bench.run(1);
    bench.radio.log().send_fails = false;
    bench.assert_faulted(error.into());

    let mut bench = Bench::armed();
    bench.sender.apply(SenderInput::MonitorFailed(error));
    bench.assert_faulted(error.into());
}

#[test]
fn test_a_clock_step_is_a_fault() {
    let mut bench = Bench::armed();
    bench.set = 20;
    bench.read_clock();
    let step = ClockStep {
        offset_nanos: 20 * MS,
    };
    bench.assert_faulted(step.into());
}

/// The stream goes on, so the radio does not underrun.
#[test]
fn test_a_wrong_block_is_never_sent_and_is_a_fault() {
    for (wrong, fault) in [
        (Wrong::Missing, Fault::Starved),
        (Wrong::Run, Fault::OutOfStep),
        (Wrong::Repeat, Fault::OutOfStep),
        (Wrong::Skip, Fault::OutOfStep),
        (Wrong::Short, Fault::OutOfStep),
        (Wrong::Loud, Fault::Loud),
    ] {
        let mut bench = Bench::armed();
        let sent = bench.sender.status(bench.now()).blocks_sent;
        bench.wrong = Some(wrong);
        assert_eq!(bench.time_to_mute(), 1, "{wrong:?}");
        assert_eq!(bench.radio.log().last.len(), BLOCK_SAMPLES);
        assert_eq!(bench.radio.log().starts, 1);
        assert_eq!(bench.sender.status(bench.now()).blocks_sent, sent + 1);
        let starved = u64::from(wrong == Wrong::Missing);
        assert_eq!(bench.sender.status(bench.now()).starved, starved);
        bench.assert_faulted(fault);
    }
}

#[test]
fn test_a_wrong_block_while_muted_still_counts() {
    let mut bench = Bench::new();
    bench.run(5);
    bench.wrong = Some(Wrong::Loud);
    bench.run(1);
    bench.arm = Some(Session::new(1));
    bench.run(5);
    assert!(bench.radio.is_loud());
}

#[test]
fn test_missing_blocks_before_arming_do_not_count() {
    let mut bench = Bench::new();
    bench.wrong = Some(Wrong::Missing);
    bench.run(5);
    assert_eq!(bench.muted(), MuteReason::NotArmed);
    assert_eq!(bench.sender.status(bench.now()).starved, 0);
    assert!(bench.radio.sends_zeros());
}

#[test]
fn test_the_blocks_due_follow_the_run() {
    let mut bench = Bench::new();
    let now = bench.now();
    let first = bench.sender.next_block(now).unwrap();
    assert_eq!(first.run.get(), 1);
    assert_eq!(first.first_sample, 0);
    assert_eq!(first.leaves_at, Some(WallTime::from_nanos(EPOCH)));
    bench.run(3);
    let next = bench.sender.next_block(bench.now()).unwrap();
    assert_eq!(next.first_sample, 3 * BLOCK_SAMPLES as u64);
    assert_eq!(next.leaves_at, Some(WallTime::from_nanos(EPOCH + 3 * MS)));

    bench.sender.apply(SenderInput::Event(RadioEvent::Underrun));
    bench.t += 1_000;
    let restarted = bench.sender.next_block(bench.now()).unwrap();
    assert_eq!((restarted.run.get(), restarted.first_sample), (2, 0));
}

#[test]
fn test_a_fault_before_arming_does_not_outlast_it() {
    let mut bench = Bench::new();
    bench.sender.apply(SenderInput::Event(RadioEvent::Underrun));
    bench.arm = Some(Session::new(1));
    bench.run(1);
    assert!(bench.radio.is_loud());
}

#[test]
fn test_zeros_are_sent_even_if_the_gain_cannot_be_cut() {
    let mut bench = Bench::armed();
    bench.radio.log().gain_fails = true;
    bench.arm = None;
    bench.run(105);
    assert!(bench.radio.sends_zeros() || bench.sender.run.is_none());
    // The gain is cut as soon as it can be.
    bench.radio.log().gain_fails = false;
    bench.run(1_100);
    assert_eq!(bench.radio.log().gain, Some(0.0));
}

#[test]
fn test_a_radio_that_will_not_start_is_tried_once_a_second() {
    let mut bench = Bench::new();
    bench.radio.log().start_fails = true;
    assert_eq!(bench.step(), SendOutcome::NotStreaming);
    bench.radio.log().start_fails = false;
    bench.run(500);
    assert_eq!(bench.radio.log().starts, 0);
    bench.run(501);
    assert_eq!(bench.radio.log().starts, 1);
}

#[test]
fn test_an_unsafe_plan_is_refused() {
    let error = PowerPlan::new(Db(10.0), Dbm(-85.0), Dbfs(-21.3)).err();
    assert_eq!(error, Some(PowerError::InsufficientAttenuation(10.0)));
}

#[test]
fn test_dropping_the_sender_cuts_the_gain() {
    let Bench { radio, sender, .. } = Bench::armed();
    drop(sender);
    assert_eq!(radio.log().gain, Some(0.0));
}

#[test]
fn test_a_fault_that_ends_the_stream_cuts_the_gain_at_once() {
    let mut bench = Bench::armed();
    bench.sender.apply(SenderInput::Event(RadioEvent::Underrun));
    assert_eq!(bench.sender.next_block(bench.now()), None);
    assert!(!bench.radio.is_loud());
}
