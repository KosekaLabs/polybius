//! What `/proc` says of the server's processes: each one's parent, read the one way every caller shares (`running`'s
//! background tasks, `withdraw`'s containers); a process held by a pidfd (`Held`), whose number is never taken for
//! another's; and what the processes Polybius starts for others may lock in memory (`lock_little`).

use std::{
    collections::HashMap,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
    sync::Arc,
};

/// A process held by a pidfd, opened on it while its number was known to be its own: whether it is still there is
/// asked of that very process, never of another given its number since. (A session's or a job keeper's, held from
/// its spawn or its socket on, see `keeper::Input` and `resident`; a container's, see `withdraw`.)
#[derive(Clone, Debug)]
pub struct Held {
    pid: u32,
    fd: Arc<OwnedFd>,
}

impl Held {
    /// The process `pid`, held by a pidfd opened now: only for a number known to be the process meant at this moment
    /// (a child not yet waited for), or checked again after (see `withdraw`). None if it is not there.
    pub fn open(pid: u32) -> Option<Held> {
        let number = i32::try_from(pid).ok()?;
        // SAFETY: `pidfd_open` takes a number and flags, and answers a new file descriptor, ours alone, or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, number, 0) };
        let fd = i32::try_from(fd).ok().filter(|fd| *fd >= 0)?;
        // SAFETY: `fd` was just opened, and nothing else owns it.
        Some(Held::of(pid, unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// The process `pid`, held by the pidfd `fd` already opened on it (as a socket's peer gives it).
    pub fn of(pid: u32, fd: OwnedFd) -> Held {
        Held { pid, fd: Arc::new(fd) }
    }

    /// Its number, while it is held: never another's until it has ended and been waited for.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Its pidfd, to enter its namespaces by.
    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Whether it is still there: a signal of none only asks, and only its having ended (`ESRCH`) says it is gone (one
    /// the server may not signal is there all the same).
    pub fn alive(&self) -> bool {
        // SAFETY: `pidfd_send_signal` with no signal sends nothing; its fd is ours, and open.
        let asked = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, self.fd(), 0, std::ptr::null::<()>(), 0) };
        asked == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    /// The same pidfd under another number: what a process held looks like once its number is another's.
    #[cfg(test)]
    pub fn numbered(&self, pid: u32) -> Held {
        Held { pid, fd: self.fd.clone() }
    }
}

/// A process's parent, from its `/proc/<pid>/stat` (`pid (name) state ppid …`): its name, in parentheses, may hold
/// anything, spaces and parentheses too, so what follows its last parenthesis is read.
pub fn parent_in(stat: &str) -> Option<i32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

/// A process's parent, as `/proc` says now.
pub fn parent_of(pid: i32) -> Option<i32> {
    parent_in(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Each process's parent, as `proc` (`/proc`, or a stand-in in the tests) lists them.
pub fn parents_in(proc: &Path) -> HashMap<i32, i32> {
    let Ok(entries) = std::fs::read_dir(proc) else { return HashMap::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
            Some((pid, parent_in(&std::fs::read_to_string(entry.path().join("stat")).ok()?)?))
        })
        .collect()
}

/// Each process's parent, as `/proc` lists them now.
pub fn parents() -> HashMap<i32, i32> {
    parents_in(Path::new("/proc"))
}

/// What a process Polybius starts for others may lock in memory: a system's default (8 MiB), hard limit included.
const LITTLE: libc::rlim_t = 8 << 20;

/// Holds this process, and all it starts, to locking little memory (`LITTLE`, soft and hard: a hard limit lowered is
/// never raised again), whatever the service allows the transcription worker: called at the start of what runs others'
/// work (the session keeper), or between a fork and its start (`hold_to_little`). Only system calls, safe there.
pub(crate) fn lock_little() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `getrlimit` and `setrlimit` read and write the one `rlimit` given, on this process alone.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) == 0 && limit.rlim_max > LITTLE {
            limit.rlim_max = LITTLE;
            limit.rlim_cur = limit.rlim_cur.min(LITTLE);
            libc::setrlimit(libc::RLIMIT_MEMLOCK, &limit);
        }
    }
}

/// `command` started held to locking little memory (`lock_little`).
pub(crate) fn hold_to_little(command: &mut tokio::process::Command) {
    // SAFETY: run between the child's fork and its start, `lock_little` makes only system calls safe there.
    unsafe {
        command.pre_exec(|| {
            lock_little();
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_processs_parent_is_read_past_its_name() {
        assert_eq!(parent_in("1234 (polybius) S 77 1234 1234 0 -1"), Some(77));
        assert_eq!(parent_in("9 (a) b (c) S 3 9 9"), Some(3), "a name with parentheses and spaces");
        assert_eq!(parent_in("7 (a) b) c) S 3 7"), Some(3));
        assert_eq!(parent_in("garbled"), None);
        let me = i32::try_from(std::process::id()).unwrap();
        assert_eq!(parent_of(me), i32::try_from(std::os::unix::process::parent_id()).ok());
        assert_eq!(parents().get(&me), parent_of(me).as_ref());
    }

    #[tokio::test]
    async fn a_held_process_is_told_gone_once_it_ended() {
        let held = Held::open(std::process::id()).unwrap();
        assert!(held.alive() && held.pid() == std::process::id());
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let held = Held::open(child.id().unwrap()).expect("a child not waited for yet is there");
        child.wait().await.unwrap();
        assert!(!held.alive(), "ended and waited for: whatever takes its number since is not it");
        assert!(Held::open(u32::MAX).is_none());
    }
}
