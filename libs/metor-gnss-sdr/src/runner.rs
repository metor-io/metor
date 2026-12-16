//! Runs GNSS-SDR in a directory of its own, and feeds it samples through a
//! FIFO from a thread, so that a slow reader never holds up a cycle.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use metor_sdr::BLOCK_SAMPLES;
use metor_sdr_contracts::IqBlock;
use rustix::fs::{CWD, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{Pid, Signal};
use tempfile::TempDir;

use crate::order::{Order, Step};

/// Blocks that may wait for GNSS-SDR: a second. Past that it is behind, and
/// is started again.
const WAITING: usize = 1_000;
/// Recycled block buffers kept ready to avoid per-block heap allocations.
const POOL: usize = 128;
/// How long to wait before starting it again.
const BACKOFF: Duration = Duration::from_secs(1);
/// How long GNSS-SDR has to open its FIFO after spawning.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the thread looks up when it has nothing to do.
const POLL: Duration = Duration::from_millis(20);
/// Bytes in a sample: I and Q as `i16`.
const SAMPLE_BYTES: u64 = 4;
/// Zeros for missing samples, written a piece at a time.
const ZEROS: [u8; 16_000] = [0; 16_000];

/// How to run GNSS-SDR.
pub struct Program {
    /// The program, or its name on the `PATH`.
    pub path: String,
    /// Its config, with `FIFO` where the samples' path goes.
    pub config: String,
}

/// What the thread shares.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    running: AtomicBool,
    /// Samples written, and the zeros among them.
    fed: AtomicU64,
    zeros: AtomicU64,
    restarts: AtomicU64,
    child: Mutex<Option<Child>>,
    /// Why it last stopped.
    why: Mutex<Option<String>>,
}

impl Shared {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Sends SIGKILL to the child's process group without blocking in `wait`
    /// or waiting on `child`'s mutex, safe to call from the cyclic thread.
    fn signal_kill(&self) {
        let Ok(guard) = self.child.try_lock() else {
            return;
        };
        if let Some(child) = guard.as_ref() {
            let _ = rustix::process::kill_process_group(Pid::from_child(child), Signal::KILL);
        }
    }

    /// Kills GNSS-SDR and its process group, then reaps the child.
    fn kill(&self) {
        let Some(mut child) = lock(&self.child).take() else {
            return;
        };
        let _ = rustix::process::kill_process_group(Pid::from_child(&child), Signal::KILL);
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Fails if GNSS-SDR has exited, or was killed. Clears `child` once reaped
    /// so `kill()` never signals an already-reaped PID.
    fn check(&self) -> Result<(), String> {
        let mut guard = lock(&self.child);
        let child = guard.as_mut().ok_or("GNSS-SDR was stopped")?;
        match child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => {
                guard.take();
                Err(format!("GNSS-SDR exited: {status}"))
            }
            Err(error) => Err(format!("GNSS-SDR could not be watched: {error}")),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the runner has done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunnerStatus {
    pub running: bool,
    /// Samples written, and the zeros among them.
    pub fed: u64,
    pub zeros: u64,
    pub restarts: u64,
    /// Blocks dropped, as GNSS-SDR was behind or being started.
    pub dropped: u64,
    /// Why it last stopped.
    pub why: Option<String>,
}

/// GNSS-SDR, running. Dropping it stops GNSS-SDR, and deletes its directory.
pub struct Runner {
    blocks: SyncSender<Box<IqBlock>>,
    free: Receiver<Box<IqBlock>>,
    shared: Arc<Shared>,
    dropped: u64,
    thread: Option<JoinHandle<()>>,
    _dir: TempDir,
}

impl Runner {
    pub fn start(program: Program) -> io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("gnss-sdr-").tempdir()?;
        let fifo = dir.path().join("samples");
        rustix::fs::mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR)?;
        let config = program.config.replace("FIFO", &fifo.to_string_lossy());
        fs::write(dir.path().join("gnss-sdr.conf"), config)?;
        let (blocks, waiting) = sync_channel(WAITING);
        let (recycle, free) = sync_channel(POOL);
        let shared = Arc::new(Shared::default());
        let run = Run {
            path: program.path,
            dir: dir.path().into(),
            fifo,
        };
        let watched = shared.clone();
        let thread = thread::Builder::new()
            .name("gnss-sdr".into())
            .spawn(move || supervise(&run, &waiting, &recycle, &watched))?;
        Ok(Self {
            blocks,
            free,
            shared,
            dropped: 0,
            thread: Some(thread),
            _dir: dir,
        })
    }

    /// Queues a block for GNSS-SDR. Never waits. If a second of blocks is
    /// waiting, GNSS-SDR is behind, and is started again.
    pub fn feed(&mut self, block: &IqBlock) {
        let boxed = match self.free.try_recv() {
            Ok(mut reused) => {
                *reused = *block;
                reused
            }
            Err(_) => Box::new(*block),
        };
        match self.blocks.try_send(boxed) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped += 1;
                self.restart("GNSS-SDR fell a second behind");
            }
            Err(TrySendError::Disconnected(_)) => self.dropped += 1,
        }
    }

    fn restart(&self, why: &str) {
        if self.shared.running.swap(false, Ordering::AcqRel) {
            *lock(&self.shared.why) = Some(why.into());
            // Signal non-blockingly; the supervisor thread reaps and restarts.
            self.shared.signal_kill();
        }
    }

    pub fn status(&self) -> RunnerStatus {
        let count = |count: &AtomicU64| count.load(Ordering::Relaxed);
        let shared = &self.shared;
        RunnerStatus {
            running: shared.running.load(Ordering::Acquire),
            fed: count(&shared.fed),
            zeros: count(&shared.zeros),
            restarts: count(&shared.restarts),
            dropped: self.dropped,
            why: lock(&shared.why).clone(),
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.kill();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The thread may have started it again before it saw the stop.
        self.shared.kill();
    }
}

struct Run {
    path: String,
    dir: PathBuf,
    fifo: PathBuf,
}

impl Run {
    /// Starts GNSS-SDR in a process group of its own, which dies with the
    /// thread that started it.
    fn spawn(&self) -> io::Result<Child> {
        let out = File::create(self.dir.join("gnss-sdr.out"))?;
        let mut command = Command::new(&self.path);
        command
            .args(["--config_file=gnss-sdr.conf", "--log_dir=."])
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .process_group(0);
        #[cfg(target_os = "linux")]
        // SAFETY: prctl is safe to call between fork and exec: it neither
        // allocates nor takes a lock.
        unsafe {
            command.pre_exec(|| {
                rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
                    .map_err(io::Error::from)
            });
        }
        command.spawn()
    }

    /// Removes old glog files from earlier runs so `/tmp` does not fill.
    fn clean_logs(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name != "gnss-sdr.conf" && name != "samples" && name != "gnss-sdr.out" {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Runs GNSS-SDR, and starts it again whenever it stops, until told to stop.
fn supervise(
    run: &Run,
    blocks: &Receiver<Box<IqBlock>>,
    recycle: &SyncSender<Box<IqBlock>>,
    shared: &Shared,
) {
    let mut first = true;
    while !shared.stopping() {
        if !first {
            shared.restarts.fetch_add(1, Ordering::Relaxed);
            pause(BACKOFF, shared);
            // What waited is too old for a receiver that starts afresh.
            for block in blocks.try_iter() {
                let _ = recycle.try_send(block);
            }
            run.clean_logs();
        }
        first = false;
        let ended = run_once(run, blocks, recycle, shared);
        if let Err(why) = ended {
            lock(&shared.why).get_or_insert(why);
        }
        shared.running.store(false, Ordering::Release);
        shared.kill();
    }
}

fn pause(time: Duration, shared: &Shared) {
    let start = Instant::now();
    while start.elapsed() < time && !shared.stopping() {
        thread::sleep(POLL);
    }
}

fn run_once(
    run: &Run,
    blocks: &Receiver<Box<IqBlock>>,
    recycle: &SyncSender<Box<IqBlock>>,
    shared: &Shared,
) -> Result<(), String> {
    let child = run
        .spawn()
        .map_err(|error| format!("{} could not be started: {error}", run.path))?;
    *lock(&shared.child) = Some(child);
    let fifo = open(&run.fifo, shared)?;
    *lock(&shared.why) = None;
    shared.running.store(true, Ordering::Release);
    feed(fifo, blocks, recycle, shared)
}

/// Opens the FIFO once GNSS-SDR is reading it.
fn open(path: &Path, shared: &Shared) -> Result<File, String> {
    let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let started = Instant::now();
    loop {
        if shared.stopping() {
            return Err("stopped".into());
        }
        shared.check()?;
        if started.elapsed() >= OPEN_TIMEOUT {
            return Err("GNSS-SDR did not open the FIFO in time".into());
        }
        match rustix::fs::open(path, flags, Mode::empty()) {
            Ok(fd) => {
                let blocking = OFlags::empty();
                rustix::fs::fcntl_setfl(&fd, blocking).map_err(|error| error.to_string())?;
                return Ok(File::from(fd));
            }
            Err(Errno::NXIO) => thread::sleep(POLL),
            Err(error) => return Err(format!("the FIFO could not be opened: {error}")),
        }
    }
}

/// Writes blocks to GNSS-SDR in order until it stops reading.
fn feed(
    mut out: File,
    blocks: &Receiver<Box<IqBlock>>,
    recycle: &SyncSender<Box<IqBlock>>,
    shared: &Shared,
) -> Result<(), String> {
    let mut order = Order::default();
    let samples = BLOCK_SAMPLES as u64;
    loop {
        if shared.stopping() {
            return Ok(());
        }
        shared.check()?;
        let block = match blocks.recv_timeout(POLL) {
            Ok(block) => block,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let step = order.step(block.run, block.first, samples);
        let result = match step {
            Step::Send { zeros } => {
                write_zeros(&mut out, zeros * SAMPLE_BYTES)
                    .and_then(|()| out.write_all(&block.samples.0))
                    .map(|()| {
                        shared.zeros.fetch_add(zeros, Ordering::Relaxed);
                        shared.fed.fetch_add(zeros + samples, Ordering::Relaxed);
                    })
                    .map_err(stopped_reading)
            }
            Step::Drop => Ok(()),
            Step::Restart => Err("the radio's stream began again".into()),
        };
        let _ = recycle.try_send(block);
        result?;
    }
}

fn write_zeros(out: &mut File, bytes: u64) -> io::Result<()> {
    let mut left = bytes;
    while left > 0 {
        let piece = left.min(ZEROS.len() as u64);
        out.write_all(&ZEROS[..piece as usize])?;
        left -= piece;
    }
    Ok(())
}

fn stopped_reading(error: io::Error) -> String {
    format!("GNSS-SDR stopped reading: {error}")
}

#[cfg(test)]
mod tests;
