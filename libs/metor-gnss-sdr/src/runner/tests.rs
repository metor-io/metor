//! Each test runs a script in place of GNSS-SDR.

use std::os::unix::fs::PermissionsExt;

use metor_fsw_3::{FrameBytes, Timestamp};
use metor_sdr_contracts::BLOCK_BYTES;

use super::*;

const SAMPLES: u64 = BLOCK_SAMPLES as u64;
/// Finds the FIFO in the config.
const FIND_FIFO: &str = "fifo=$(sed -n 's/^SignalSource.filename=//p' gnss-sdr.conf)";

/// A script of a test's own, and where it may write.
struct Stand {
    dir: TempDir,
}

impl Stand {
    fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Starts a runner whose GNSS-SDR is `body`, with `OUT` its own path.
    fn run(&self, body: &str) -> Runner {
        let script = self.path("gnss-sdr");
        let out = self.path("out").to_string_lossy().into_owned();
        let body = body.replace("OUT", &out);
        fs::write(&script, format!("#!/bin/sh\n{FIND_FIFO}\n{body}\n")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let program = Program {
            path: script.to_string_lossy().into_owned(),
            config: "SignalSource.filename=FIFO\n".into(),
        };
        Runner::start(program).unwrap()
    }
}

fn block(run: u64, number: u64) -> IqBlock {
    IqBlock {
        timestamp: Timestamp(0),
        run,
        first: number * SAMPLES,
        valid: 1,
        samples: FrameBytes([(number % 200) as u8 + 1; BLOCK_BYTES]),
    }
}

fn until(runner: &Runner, what: &str, done: impl Fn(&RunnerStatus) -> bool) -> RunnerStatus {
    let start = Instant::now();
    loop {
        let status = runner.status();
        if done(&status) {
            return status;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "never {what}: {status:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn test_missing_samples_arrive_as_zeros() {
    let stand = Stand::new();
    let mut runner = stand.run("exec cat \"$fifo\" > OUT");
    for number in [0, 1, 3] {
        runner.feed(&block(1, number));
    }
    let status = until(&runner, "fed", |status| status.fed_samples == 4 * SAMPLES);
    assert_eq!(status.zero_samples, SAMPLES);
    let out = stand.path("out");
    let start = Instant::now();
    while fs::metadata(&out).map_or(0, |out| out.len()) < 4 * BLOCK_BYTES as u64 {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    let heard = fs::read(&out).unwrap();
    let blocks: Vec<_> = heard.chunks(BLOCK_BYTES).collect();
    let expected = [1, 2, 0, 4];
    for (block, value) in blocks.iter().zip(expected) {
        assert!(block.iter().all(|byte| *byte == value));
    }
}

#[test]
fn test_a_slow_one_never_holds_up_a_cycle_and_is_started_again() {
    let stand = Stand::new();
    let mut runner = stand.run("exec 3<\"$fifo\"\nexec sleep 1000");
    until(&runner, "running", |status| status.running);
    let start = Instant::now();
    for number in 0..MAX_QUEUED_BLOCKS as u64 + 100 {
        runner.feed(&block(1, number));
    }
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    let status = until(&runner, "started again", |status| status.restarts >= 1);
    assert!(status.dropped_blocks > 0);
    let reason = status.stop_reason.unwrap_or_default();
    assert!(reason.contains("behind"), "{reason}");
}

#[test]
fn test_one_that_exits_is_started_again() {
    let stand = Stand::new();
    let runner = stand.run("exit 3");
    let status = until(&runner, "started again", |status| status.restarts >= 1);
    assert!(!status.running);
    let reason = status.stop_reason.unwrap_or_default();
    assert!(reason.contains("exit status: 3"), "{reason}");
}

#[test]
fn test_one_that_cannot_start_says_so() {
    let program = Program {
        path: "/no/such/gnss-sdr".into(),
        config: String::new(),
    };
    let runner = Runner::start(program).unwrap();
    let status = until(&runner, "failed", |status| status.stop_reason.is_some());
    assert!(!status.running);
    let reason = status.stop_reason.unwrap_or_default();
    assert!(reason.contains("could not be started"), "{reason}");
}

#[test]
fn test_stopping_leaves_nothing_running() {
    let stand = Stand::new();
    let runner = stand.run("echo $$ > OUT\nexec 3<\"$fifo\"\nexec sleep 1000");
    until(&runner, "running", |status| status.running);
    let pid = fs::read_to_string(stand.path("out")).unwrap();
    let process = PathBuf::from(format!("/proc/{}", pid.trim()));
    assert!(process.exists());
    drop(runner);
    assert!(!process.exists());
}
