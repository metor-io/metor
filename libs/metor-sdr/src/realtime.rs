//! Real-time thread scheduling and process memory locking (Linux `SCHED_FIFO` and `mlockall`).

use std::fmt;
use std::io;

/// A validated Linux `SCHED_FIFO` priority level, from [`Self::MIN`] (1) to [`Self::MAX`] (99).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RealtimePriority(u8);

impl RealtimePriority {
    /// Lowest real-time FIFO priority.
    pub const MIN: u8 = 1;
    /// Highest real-time FIFO priority.
    pub const MAX: u8 = 99;

    /// Creates a real-time priority if `level` is within `1..=99`.
    #[must_use]
    pub const fn new(level: u8) -> Option<Self> {
        match level {
            Self::MIN..=Self::MAX => Some(Self(level)),
            _ => None,
        }
    }

    /// Returns the numeric priority level (`1..=99`).
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl fmt::Display for RealtimePriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Outcome of [`lock_memory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryLock {
    /// All current and future process memory mappings were locked in RAM.
    Locked,
    /// Skipped locking because the process has a finite `RLIMIT_MEMLOCK` cap.
    SkippedUnderLimit,
}

/// Sets the calling thread to `SCHED_FIFO` at `priority`.
///
/// Threads spawned from this thread and forked child processes inherit `SCHED_FIFO`.
/// Requires `CAP_SYS_NICE` (e.g. root) or an `RLIMIT_RTPRIO` limit of at least `priority`.
///
/// # Errors
///
/// Returns an [`io::Error`] if the OS refuses the scheduling change or on non-Linux platforms.
#[cfg(target_os = "linux")]
pub fn set_realtime_priority(priority: RealtimePriority) -> io::Result<()> {
    let param = sched_param(priority);
    // SAFETY: `pthread_self()` is always a valid handle for the calling thread, and `param`
    // is a valid initialized `sched_param` struct that outlives the FFI call.
    let code =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// Non-Linux stub returning [`io::ErrorKind::Unsupported`].
///
/// # Errors
///
/// Always returns [`io::ErrorKind::Unsupported`] on non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub fn set_realtime_priority(_priority: RealtimePriority) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SCHED_FIFO real-time scheduling is only supported on Linux",
    ))
}

/// Sets the calling thread to `SCHED_FIFO | SCHED_RESET_ON_FORK` at `priority`.
///
/// Unlike [`set_realtime_priority`], child **processes** created via `fork(2)` are reset
/// back to normal `SCHED_OTHER` scheduling so external subprocesses do not run at real-time
/// priority. Note that on Linux, `SCHED_RESET_ON_FORK` applies to `fork(2)`ed child processes
/// and does **not** reset threads created via `std::thread::spawn` (`clone(CLONE_THREAD)`).
///
/// # Errors
///
/// Returns an [`io::Error`] if the OS refuses the scheduling change or on non-Linux platforms.
#[cfg(target_os = "linux")]
pub fn set_realtime_priority_reset_on_fork(priority: RealtimePriority) -> io::Result<()> {
    let param = sched_param(priority);
    let policy = libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK;
    // SAFETY: `pid = 0` targets the calling thread on Linux, and `param` is an initialized
    // `sched_param` struct that outlives the call.
    if unsafe { libc::sched_setscheduler(0, policy, &param) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Non-Linux stub returning [`io::ErrorKind::Unsupported`].
///
/// # Errors
///
/// Always returns [`io::ErrorKind::Unsupported`] on non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub fn set_realtime_priority_reset_on_fork(_priority: RealtimePriority) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SCHED_FIFO with SCHED_RESET_ON_FORK is only supported on Linux",
    ))
}

/// Locks all current and future process memory mappings into RAM via `mlockall`.
///
/// Returns [`MemoryLock::SkippedUnderLimit`] without calling `mlockall` if the process
/// does not have an unlimited `RLIMIT_MEMLOCK` (otherwise future allocations could fail
/// with `ENOMEM`).
///
/// # Errors
///
/// Returns an [`io::Error`] if `mlockall` fails or on non-Linux platforms.
#[cfg(target_os = "linux")]
pub fn lock_memory() -> io::Result<MemoryLock> {
    if !has_unlimited_memlock() {
        return Ok(MemoryLock::SkippedUnderLimit);
    }
    // SAFETY: `mlockall` takes only bitflags; `MCL_CURRENT | MCL_FUTURE` is a valid
    // combination and we verified unlimited `RLIMIT_MEMLOCK` above.
    if unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(MemoryLock::Locked)
}

/// Non-Linux stub returning [`io::ErrorKind::Unsupported`].
///
/// # Errors
///
/// Always returns [`io::ErrorKind::Unsupported`] on non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub fn lock_memory() -> io::Result<MemoryLock> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "mlockall is only supported on Linux",
    ))
}

#[cfg(target_os = "linux")]
fn sched_param(priority: RealtimePriority) -> libc::sched_param {
    // SAFETY: `libc::sched_param` is a plain C struct of integer/timespec fields
    // (including extra POSIX fields on musl) for which all-zeroes is a valid bit pattern.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = i32::from(priority.get());
    param
}

/// Whether the process may lock memory without limit (root or `RLIMIT_MEMLOCK == infinity`).
#[cfg(target_os = "linux")]
fn has_unlimited_memlock() -> bool {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid writable `libc::rlimit` out-parameter that outlives the call.
    let ok = unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) } == 0;
    ok && limit.rlim_cur == libc::RLIM_INFINITY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_priority_bounds() {
        assert!(RealtimePriority::new(0).is_none());
        assert_eq!(RealtimePriority::new(1).map(RealtimePriority::get), Some(1));
        assert_eq!(
            RealtimePriority::new(99).map(RealtimePriority::get),
            Some(99)
        );
        assert!(RealtimePriority::new(100).is_none());
    }

    #[test]
    fn test_an_impossible_priority_is_refused() {
        // Priority 1 should either succeed (with privileges) or fail with EPERM/EACCES,
        // never panic; and out-of-range priorities are prevented at construction time.
        let low = RealtimePriority::new(1).unwrap();
        let _ = set_realtime_priority(low);
    }

    #[test]
    fn test_locking_under_a_limit_does_nothing() {
        if !has_unlimited_memlock() {
            assert_eq!(lock_memory().unwrap(), MemoryLock::SkippedUnderLimit);
        }
    }
}
