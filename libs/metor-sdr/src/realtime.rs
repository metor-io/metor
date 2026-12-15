//! Keeps a radio's threads running while the computer is busy with other work.

use std::io;

/// Gives the calling thread this real-time priority, 1 to 99, so that only
/// threads of a higher one run before it. Threads it starts inherit it. It
/// needs root, or an `rtprio` limit of at least `priority`.
pub fn raise(priority: i32) -> io::Result<()> {
    let param = libc::sched_param {
        sched_priority: priority,
    };
    // SAFETY: the thread is the caller's own, and `param` outlives the call.
    let code =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// As [`raise`], but threads and processes it starts run at normal priority.
pub fn raise_alone(priority: i32) -> io::Result<()> {
    let param = libc::sched_param {
        sched_priority: priority,
    };
    let policy = libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK;
    // SAFETY: `param` outlives the call, and 0 is the calling thread.
    if unsafe { libc::sched_setscheduler(0, policy, &param) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Locks the process's memory, and all it maps from now on, so that none of
/// it is paged out. Returns false, having done nothing, unless the process may
/// lock memory without limit: under a limit, mapping past it would fail.
pub fn lock_memory() -> io::Result<bool> {
    if !unlimited() {
        return Ok(false);
    }
    // SAFETY: it takes no pointers.
    if unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

/// Whether the process may lock memory without limit, as root may.
fn unlimited() -> bool {
    // SAFETY: it takes no pointers.
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` outlives the call.
    let read = unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) } == 0;
    read && limit.rlim_cur == libc::RLIM_INFINITY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_an_impossible_priority_is_an_error() {
        let error = raise(1_000).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn test_an_impossible_priority_alone_is_an_error() {
        let error = raise_alone(1_000).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn test_memory_is_locked_only_without_limit() {
        assert_eq!(lock_memory().unwrap(), unlimited());
    }
}
