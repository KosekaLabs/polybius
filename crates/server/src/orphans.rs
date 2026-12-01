//! What the server had started before it restarted in place (see `deploy::replace_process`): its program replaced, its
//! process stays the same, so whatever the version before started is still its child (the transcription's worker, a
//! terminal's shell, a helper under way), though nothing in the new program knows it. Each such child would stay a
//! zombie once it ended, never waited for; the server waits for them instead, as it starts, before it starts anything of
//! its own, each by its own number (so never one the new program started and waits for itself).

/// Waits for every child this process had as it started, in the background: at once for those that already ended, as
/// each ends for the others. Answers how many there were.
pub fn adopt_inherited() -> usize {
    let inherited = children_of(std::process::id());
    let count = inherited.len();
    adopt(inherited);
    count
}

/// Waits for each of `children` (children of this process): those that already ended at once, the others each on a
/// thread of its own until it ends.
fn adopt(children: Vec<u32>) {
    for pid in children {
        let Ok(pid) = libc::pid_t::try_from(pid) else { continue };
        if waited(pid, libc::WNOHANG) {
            continue;
        }
        let _ = std::thread::Builder::new().name("inherited child".into()).spawn(move || while !waited(pid, 0) {});
    }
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
    fn children_left_from_before_are_waited_for_as_they_end_and_none_other() {
        // Two children the program forgot (as one replaced does): one that ends at once, one that ends later.
        #[expect(clippy::zombie_processes, reason = "forgotten on purpose: it is the one `adopt` must wait for")]
        let quick = std::process::Command::new("true").spawn().unwrap();
        let mut slow = std::process::Command::new("sleep").arg("30").stdin(std::process::Stdio::null()).spawn().unwrap();
        let (quick, slow_pid) = (quick.id(), slow.id());
        eventually("the quick one ended", || state_of(quick) == Some('Z'));
        let children = children_of(std::process::id());
        assert!(children.contains(&quick) && children.contains(&slow_pid), "{children:?}");
        // (A child of this program's own, not given: left for the program to wait for.)
        let mut own = std::process::Command::new("true").spawn().unwrap();
        let own_pid = own.id();
        eventually("its own ended", || state_of(own_pid) == Some('Z'));
        adopt(vec![quick, slow_pid]);
        assert_eq!(state_of(quick), None, "the one that had ended is waited for at once");
        assert_eq!(state_of(slow_pid), Some('S'), "the one still at work goes on");
        // SAFETY: kill only sends the signal.
        unsafe { libc::kill(libc::pid_t::try_from(slow_pid).unwrap(), libc::SIGTERM) };
        eventually("the slow one, ended, was waited for", || state_of(slow_pid).is_none());
        assert!(own.wait().unwrap().success(), "the program's own child is still its to wait for");
        // (Its own handle on the slow one finds it gone: waited for already.)
        assert!(slow.try_wait().is_err());
    }
}
