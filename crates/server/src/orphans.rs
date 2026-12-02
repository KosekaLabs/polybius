//! What the server had started before it restarted in place (see `deploy::replace_process`): its program replaced, its
//! process stays the same, so whatever the version before started is still its child (the transcription's worker, a
//! terminal's shell, a helper under way), though nothing in the new program knows it. Each such child would stay a
//! zombie once it ended, never waited for; the server waits for them instead, as it starts, before it starts anything of
//! its own, each by its own number (so never one the new program started and waits for itself).
//!
//! Almost all of them end on their own within moments of the restart, their pipes or terminals closed with the program
//! before: a terminal's shell is hung up, a helper finds no one reading it. The transcription's worker would not: it
//! finishes the voice message it was hearing first, a model loaded beside the one the new program loads, for an answer
//! no one can read any more. It is stopped at once instead.

use crate::transcribe;

/// Waits for every child this process had as it started, in the background: at once for those that already ended, as
/// each ends for the others; the transcription's worker of the version before is stopped first. Answers how many were
/// still at work, waited for in the background.
pub fn adopt_inherited() -> usize {
    let Some(me) = own_pid() else { return 0 };
    adopt(children_of(me))
}

/// Waits for each of `children` (children of this process): those that already ended at once, the others each on a
/// thread of its own until it ends, a transcription worker stopped first. Answers how many it waits for in the
/// background.
fn adopt(children: Vec<u32>) -> usize {
    let mut waiting = 0;
    for pid in children {
        let Ok(raw) = libc::pid_t::try_from(pid) else { continue };
        if waited(raw, libc::WNOHANG) {
            continue;
        }
        if runs_as(pid, transcribe::WORKER) {
            // SAFETY: kill only sends the signal, to a child of ours not waited for yet (so its number is still its).
            unsafe { libc::kill(raw, libc::SIGKILL) };
        }
        match std::thread::Builder::new().name("inherited child".into()).spawn(move || while !waited(raw, 0) {}) {
            Ok(_) => waiting += 1,
            Err(error) => tracing::warn!("process {pid}, started before the restart, cannot be waited for: {error}"),
        }
    }
    waiting
}

/// Waits for the child `pid` (with `flags`): answers whether it is done with, ended and waited for, or no child of this
/// process (any more).
fn waited(pid: libc::pid_t, flags: libc::c_int) -> bool {
    let mut status = 0;
    // SAFETY: waitpid only writes the status it is given room for.
    match unsafe { libc::waitpid(pid, &raw mut status, flags) } {
        0 => false,
        -1 => std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR),
        _ => true,
    }
}

/// This process's number as the `/proc` mounted here numbers it (which may be another pid namespace's than the one
/// `getpid` answers in, inside a container), so that what is read there is read about this process.
fn own_pid() -> Option<u32> {
    std::fs::read_link("/proc/self").ok()?.to_str()?.parse().ok()
}

/// Whether the process `pid` runs the Polybius subcommand `subcommand` (its first argument).
fn runs_as(pid: u32, subcommand: &str) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|line| line.split(|&byte| byte == 0).nth(1) == Some(subcommand.as_bytes()))
}

/// The processes whose parent is `parent`, as the system lists them now.
fn children_of(parent: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| parent_in(&stat) == Some(parent)))
        .collect()
}

/// The parent's number in a process's `stat` line: the fourth field, the second after its name (which, in brackets,
/// may hold spaces and brackets itself).
fn parent_in(stat: &str) -> Option<u32> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state of a process (`Z` for a zombie), if it is there.
    fn state_of(pid: u32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat[stat.rfind(')')? + 1..].split_whitespace().next()?.chars().next()
    }

    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting until {what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn a_parent_is_read_from_a_stat_line_whatever_the_name_holds() {
        assert_eq!(parent_in("42 (polybius) S 7 42 42 0 -1"), Some(7));
        assert_eq!(parent_in("42 (a (b) c) Z 9 42 42 0 -1"), Some(9));
        assert_eq!(parent_in("42 (x"), None);
    }

    #[test]
    fn this_process_is_found_by_the_number_proc_gives_it() {
        let me = own_pid().expect("/proc/self names this process");
        assert!(std::fs::metadata(format!("/proc/{me}/task")).is_ok());
        assert!(!runs_as(me, transcribe::WORKER), "a test is no transcription worker");
    }

    #[test]
    fn children_left_from_before_are_waited_for_as_they_end_and_none_other() {
        // Two children the program forgot (as one replaced does): one that ends at once, one that ends later.
        #[expect(clippy::zombie_processes, reason = "forgotten on purpose: it is the one `adopt` must wait for")]
        let quick = std::process::Command::new("true").spawn().unwrap();
        let mut slow = std::process::Command::new("sleep").arg("30").stdin(std::process::Stdio::null()).spawn().unwrap();
        let (quick, slow_pid) = (quick.id(), slow.id());
        eventually("the quick one ended", || state_of(quick) == Some('Z'));
        let children = children_of(own_pid().unwrap());
        assert!(children.contains(&quick) && children.contains(&slow_pid), "{children:?}");
        // (A child of this program's own, not given: left for the program to wait for.)
        let mut own = std::process::Command::new("true").spawn().unwrap();
        let own_pid = own.id();
        eventually("its own ended", || state_of(own_pid) == Some('Z'));
        assert_eq!(adopt(vec![quick, slow_pid]), 1, "only the one still at work is waited for in the background");
        assert_eq!(state_of(quick), None, "the one that had ended is waited for at once");
        assert!(matches!(state_of(slow_pid), Some(state) if state != 'Z'), "the one still at work goes on");
        // SAFETY: kill only sends the signal.
        unsafe { libc::kill(libc::pid_t::try_from(slow_pid).unwrap(), libc::SIGTERM) };
        eventually("the slow one, ended, was waited for", || state_of(slow_pid).is_none());
        assert!(own.wait().unwrap().success(), "the program's own child is still its to wait for");
        // (Its own handle on the slow one finds it gone: waited for already.)
        assert!(slow.try_wait().is_err());
    }

    #[test]
    fn a_transcription_worker_from_before_is_stopped_not_left_at_work() {
        // A stand-in that runs as the worker would (`<program> redux-worker <folder>`) and goes on until stopped: a
        // script by the worker's name, which `sh` is given as its first argument.
        let folder = std::env::temp_dir().join(format!("polybius-orphans-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(transcribe::WORKER), "while :; do sleep 0.1; done\n").unwrap();
        let mut worker = std::process::Command::new("sh")
            .args([transcribe::WORKER, "/nowhere"])
            .current_dir(&folder)
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = worker.id();
        eventually("it runs as the worker", || runs_as(pid, transcribe::WORKER) || state_of(pid).is_none());
        assert!(runs_as(pid, transcribe::WORKER), "the stand-in shows the worker's subcommand");
        assert_eq!(adopt(vec![pid]), 1);
        eventually("the worker was stopped and waited for", || state_of(pid).is_none());
        assert!(worker.try_wait().is_err(), "waited for already");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
