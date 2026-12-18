//! Runs GNSS-SDR in an isolated temporary directory and feeds it IQ samples
//! through a FIFO from a background supervisor thread, so a slow reader never
//! stalls the cyclic simulation loop.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::mem::size_of;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use metor_sdr::{BLOCK_SAMPLES, Iq16};
use metor_sdr_contracts::{BLOCK_BYTES, IqBlock};
use rustix::fs::{CWD, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{Pid, Signal};
use tempfile::TempDir;

use crate::order::{BlockAction, StreamOrder};

/// Maximum queued blocks (1 second) before GNSS-SDR is treated as fallen behind
/// and restarted.
const MAX_QUEUED_BLOCKS: usize = 1_000;
/// Recycled block buffers kept ready to avoid per-block heap allocations.
const BLOCK_POOL_CAPACITY: usize = 128;
/// Delay before restarting GNSS-SDR after it stops or fails.
const RESTART_BACKOFF: Duration = Duration::from_secs(1);
/// Maximum time GNSS-SDR has to open the sample FIFO after spawning.
const FIFO_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll interval while waiting on FIFO open, backoff, or idle block queue.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Bytes in one complex IQ sample (`i16` I + `i16` Q).
const SAMPLE_BYTES: u64 = size_of::<Iq16>() as u64;
/// Chunk of zero bytes written to pad short sample gaps.
const ZERO_CHUNK: [u8; BLOCK_BYTES] = [0; BLOCK_BYTES];

/// Configuration file written inside GNSS-SDR's working directory.
const CONFIG_FILE: &str = "gnss-sdr.conf";
/// FIFO filename inside GNSS-SDR's working directory.
const FIFO_NAME: &str = "samples";
/// Combined stdout/stderr log inside GNSS-SDR's working directory.
const OUTPUT_LOG: &str = "gnss-sdr.out";

/// Executable and config template used to launch GNSS-SDR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Program {
    /// Path to the GNSS-SDR binary, or its executable name on `PATH`.
    pub(crate) path: String,
    /// Rendered configuration containing `FIFO` as the sample source placeholder.
    pub(crate) config: String,
}

/// Shared state between [`Runner`] and its background [`Supervisor`] thread.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    running: AtomicBool,
    fed_samples: AtomicU64,
    zero_samples: AtomicU64,
    restarts: AtomicU64,
    child: Mutex<Option<Child>>,
    stop_reason: Mutex<Option<String>>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("stop", &self.stop.load(Ordering::Relaxed))
            .field("running", &self.running.load(Ordering::Relaxed))
            .field("fed_samples", &self.fed_samples.load(Ordering::Relaxed))
            .field("zero_samples", &self.zero_samples.load(Ordering::Relaxed))
            .field("restarts", &self.restarts.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn is_stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Sends `SIGKILL` to the child's process group without blocking in `wait`
    /// or contending on `child`'s mutex, safe to call from the cyclic thread.
    fn signal_kill(&self) {
        let Ok(guard) = self.child.try_lock() else {
            return;
        };
        if let Some(child) = guard.as_ref() {
            let _ = rustix::process::kill_process_group(Pid::from_child(child), Signal::KILL);
        }
    }

    /// Kills GNSS-SDR and its process group, then reaps the child.
    fn kill_and_reap(&self) {
        let Some(mut child) = lock(&self.child).take() else {
            return;
        };
        let _ = rustix::process::kill_process_group(Pid::from_child(&child), Signal::KILL);
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Fails if GNSS-SDR has exited or was killed. Clears `child` once reaped
    /// so `kill_and_reap()` never signals a recycled PID.
    fn check_alive(&self) -> Result<(), String> {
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

/// Snapshot of [`Runner`] counters and process health.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunnerStatus {
    pub(crate) running: bool,
    /// Total samples written to the FIFO, including zero-filled samples.
    pub(crate) fed_samples: u64,
    /// Zero-valued samples written to pad short gaps.
    pub(crate) zero_samples: u64,
    /// Number of times the supervisor has restarted GNSS-SDR.
    pub(crate) restarts: u64,
    /// Blocks dropped because GNSS-SDR fell behind or was restarting.
    pub(crate) dropped_blocks: u64,
    /// Reason GNSS-SDR last stopped, if any.
    pub(crate) stop_reason: Option<String>,
}

/// Handle to a supervised GNSS-SDR child process. Dropping it terminates
/// GNSS-SDR, joins the supervisor thread, and removes its temporary directory.
pub(crate) struct Runner {
    blocks: Option<SyncSender<Box<IqBlock>>>,
    free: Receiver<Box<IqBlock>>,
    shared: Arc<Shared>,
    dropped_blocks: u64,
    thread: Option<JoinHandle<()>>,
    _dir: TempDir,
}

impl fmt::Debug for Runner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runner")
            .field("dropped_blocks", &self.dropped_blocks)
            .field("shared", &self.shared)
            .finish_non_exhaustive()
    }
}

impl Runner {
    pub(crate) fn start(program: Program) -> io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("gnss-sdr-").tempdir()?;
        let fifo = dir.path().join(FIFO_NAME);
        rustix::fs::mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR)?;
        let config = program.config.replace("FIFO", &fifo.to_string_lossy());
        fs::write(dir.path().join(CONFIG_FILE), config)?;
        let (blocks, waiting) = sync_channel(MAX_QUEUED_BLOCKS);
        let (recycle, free) = sync_channel(BLOCK_POOL_CAPACITY);
        let shared = Arc::new(Shared::default());
        let supervisor = Supervisor {
            process: ProcessSpec {
                path: program.path,
                dir: dir.path().into(),
                fifo,
            },
            blocks: waiting,
            recycle,
            shared: shared.clone(),
        };
        let thread = thread::Builder::new()
            .name("gnss-sdr".into())
            .spawn(move || supervisor.run())?;
        Ok(Self {
            blocks: Some(blocks),
            free,
            shared,
            dropped_blocks: 0,
            thread: Some(thread),
            _dir: dir,
        })
    }

    /// Queues a block for GNSS-SDR without blocking. If a second of blocks is
    /// already queued, GNSS-SDR has fallen behind and is restarted.
    pub(crate) fn feed(&mut self, block: &IqBlock) {
        let boxed = match self.free.try_recv() {
            Ok(mut reused) => {
                *reused = *block;
                reused
            }
            Err(_) => Box::new(*block),
        };
        let Some(sender) = &self.blocks else {
            self.dropped_blocks += 1;
            return;
        };
        match sender.try_send(boxed) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped_blocks += 1;
                self.request_restart("GNSS-SDR fell a second behind");
            }
            Err(TrySendError::Disconnected(_)) => self.dropped_blocks += 1,
        }
    }

    fn request_restart(&self, reason: &str) {
        if self.shared.running.swap(false, Ordering::AcqRel) {
            *lock(&self.shared.stop_reason) = Some(reason.into());
            // Signal non-blockingly; the supervisor thread reaps and restarts.
            self.shared.signal_kill();
        }
    }

    #[must_use]
    pub(crate) fn status(&self) -> RunnerStatus {
        let load = |count: &AtomicU64| count.load(Ordering::Relaxed);
        let shared = &self.shared;
        RunnerStatus {
            running: shared.running.load(Ordering::Acquire),
            fed_samples: load(&shared.fed_samples),
            zero_samples: load(&shared.zero_samples),
            restarts: load(&shared.restarts),
            dropped_blocks: self.dropped_blocks,
            stop_reason: lock(&shared.stop_reason).clone(),
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // Disconnect the block channel before joining so an idle supervisor
        // wakes immediately rather than sleeping for POLL_INTERVAL.
        drop(self.blocks.take());
        self.shared.kill_and_reap();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The supervisor may have spawned once more before observing `stop`.
        self.shared.kill_and_reap();
    }
}

struct ProcessSpec {
    path: String,
    dir: PathBuf,
    fifo: PathBuf,
}

impl ProcessSpec {
    /// Starts GNSS-SDR in its own process group. On Linux, `PR_SET_PDEATHSIG`
    /// also ensures the child dies if its spawning thread exits unexpectedly.
    fn spawn(&self) -> io::Result<Child> {
        let out = File::create(self.dir.join(OUTPUT_LOG))?;
        let mut command = Command::new(&self.path);
        command
            .args([format!("--config_file={CONFIG_FILE}"), "--log_dir=.".into()])
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .process_group(0);
        #[cfg(target_os = "linux")]
        // SAFETY: `prctl(PR_SET_PDEATHSIG, ...)` is async-signal-safe between
        // `fork` and `exec`: it neither allocates nor acquires locks.
        unsafe {
            command.pre_exec(|| {
                rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
                    .map_err(io::Error::from)
            });
        }
        command.spawn()
    }

    /// Removes old glog files from earlier runs so `/tmp` does not fill up.
    fn clean_logs(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name != CONFIG_FILE && name != FIFO_NAME && name != OUTPUT_LOG {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

struct Supervisor {
    process: ProcessSpec,
    blocks: Receiver<Box<IqBlock>>,
    recycle: SyncSender<Box<IqBlock>>,
    shared: Arc<Shared>,
}

impl Supervisor {
    /// Runs GNSS-SDR and restarts it whenever it stops, until told to stop.
    fn run(self) {
        let mut first = true;
        while !self.shared.is_stopping() {
            if !first {
                self.shared.restarts.fetch_add(1, Ordering::Relaxed);
                self.sleep_interruptible(RESTART_BACKOFF);
                // Queued blocks are too old for a freshly started receiver.
                for block in self.blocks.try_iter() {
                    let _ = self.recycle.try_send(block);
                }
                self.process.clean_logs();
            }
            first = false;
            if let Err(reason) = self.run_once() {
                lock(&self.shared.stop_reason).get_or_insert(reason);
            }
            self.shared.running.store(false, Ordering::Release);
            self.shared.kill_and_reap();
        }
    }

    fn sleep_interruptible(&self, duration: Duration) {
        let start = Instant::now();
        while start.elapsed() < duration && !self.shared.is_stopping() {
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn run_once(&self) -> Result<(), String> {
        let child = self
            .process
            .spawn()
            .map_err(|error| format!("{} could not be started: {error}", self.process.path))?;
        *lock(&self.shared.child) = Some(child);
        let fifo = self.open_fifo()?;
        *lock(&self.shared.stop_reason) = None;
        self.shared.running.store(true, Ordering::Release);
        self.feed_loop(fifo)
    }

    /// Opens the sample FIFO once GNSS-SDR has opened the read end.
    fn open_fifo(&self) -> Result<File, String> {
        let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let started = Instant::now();
        loop {
            if self.shared.is_stopping() {
                return Err("stopped".into());
            }
            self.shared.check_alive()?;
            if started.elapsed() >= FIFO_OPEN_TIMEOUT {
                return Err("GNSS-SDR did not open the FIFO in time".into());
            }
            match rustix::fs::open(&self.process.fifo, flags, Mode::empty()) {
                Ok(fd) => {
                    let current =
                        rustix::fs::fcntl_getfl(&fd).map_err(|error| error.to_string())?;
                    rustix::fs::fcntl_setfl(&fd, current & !OFlags::NONBLOCK)
                        .map_err(|error| error.to_string())?;
                    return Ok(File::from(fd));
                }
                Err(Errno::NXIO) => thread::sleep(POLL_INTERVAL),
                Err(error) => return Err(format!("the FIFO could not be opened: {error}")),
            }
        }
    }

    /// Streams blocks to GNSS-SDR in sample order until it stops reading.
    fn feed_loop(&self, mut out: File) -> Result<(), String> {
        let mut order = StreamOrder::new();
        let block_samples = BLOCK_SAMPLES as u64;
        loop {
            if self.shared.is_stopping() {
                return Ok(());
            }
            self.shared.check_alive()?;
            let block = match self.blocks.recv_timeout(POLL_INTERVAL) {
                Ok(block) => block,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            let result = match order.next_action(block.run, block.first, block_samples) {
                BlockAction::Send { zero_samples } => {
                    let zero_bytes = zero_samples
                        .checked_mul(SAMPLE_BYTES)
                        .ok_or_else(|| "zero-fill byte count overflowed".to_string())?;
                    write_zeros(&mut out, zero_bytes)
                        .and_then(|()| out.write_all(&block.samples.0))
                        .map(|()| {
                            self.shared
                                .zero_samples
                                .fetch_add(zero_samples, Ordering::Relaxed);
                            self.shared
                                .fed_samples
                                .fetch_add(zero_samples + block_samples, Ordering::Relaxed);
                        })
                        .map_err(|error| format!("GNSS-SDR stopped reading: {error}"))
                }
                BlockAction::Drop => Ok(()),
                BlockAction::Restart => Err("the radio's stream began again".into()),
            };
            let _ = self.recycle.try_send(block);
            result?;
        }
    }
}

fn write_zeros(out: &mut impl Write, bytes: u64) -> io::Result<()> {
    let mut remaining = bytes;
    while remaining > 0 {
        let chunk = remaining.min(ZERO_CHUNK.len() as u64);
        out.write_all(&ZERO_CHUNK[..chunk as usize])?;
        remaining -= chunk;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
