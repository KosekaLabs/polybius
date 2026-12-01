//! Takes folders bound into an agent's running containers away at once: what its container showed of a channel it no
//! longer works in (taken out of it, or the channel archived or deleted) is gone from it the moment that is known,
//! whatever the session is doing, rather than once it is idle and its container is made anew (see
//! `work::membership_changed`, which still makes it anew then).
//!
//! A container is a set of namespaces bubblewrap made, the agent's user namespace owning them: the server's user owns
//! that namespace, so a process of the server's may enter it with every power there. Each container under a process of
//! the server's (a session's, or a job's keeper) is found by its mount namespace (a descendant's that is not the
//! server's own); a process forked for it (one thread, as entering a user namespace needs) enters it and detaches each
//! folder there (`umount2` with `MNT_DETACH`: gone from every path at once, even while something in it is open). What
//! is left is read back from the container's own mount table: only what is no longer there counts as taken away.
//!
//! The server's own mount namespace is never entered, whatever is asked: only a namespace that is not its own is.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// Takes `paths` (as the container shows them) away from every container under the process `root` (the session's or a
/// job keeper's process). Answers how many containers it took something from, or what is still bound, and where.
pub async fn withdraw(root: u32, paths: Vec<PathBuf>) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || withdraw_now(root, &paths)).await.map_err(|e| e.to_string())?
}

fn withdraw_now(root: u32, paths: &[PathBuf]) -> Result<usize, String> {
    let (mut taken, mut left) = (0, Vec::new());
    for pid in containers_under(root) {
        // (A process that ended meanwhile took its container with it: nothing is bound there any more.)
        let bound = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).map(|m| mounted(&m, paths));
        // (Nothing of it there: nothing to enter it for.)
        if !bound(pid).is_ok_and(|there| !there.is_empty()) {
            continue;
        }
        if let Err(problem) = detach_in(pid, paths) {
            left.push(format!("process {pid}: {problem}"));
            continue;
        }
        match bound(pid) {
            Ok(there) if !there.is_empty() => left.push(format!("process {pid}: {} still bound", shown(&there))),
            _ => taken += 1,
        }
    }
    match left.is_empty() {
        true => Ok(taken),
        false => Err(left.join("; ")),
    }
}

fn shown(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
}

/// The containers under the process `root`: for each mount namespace among its descendants (itself included) that is
/// not the server's own, the process nearest `root` in it, outermost first.
fn containers_under(root: u32) -> Vec<u32> {
    let Ok(own) = std::fs::read_link("/proc/self/ns/mnt") else { return Vec::new() };
    let children = children_of(&parents());
    let mut seen: HashSet<PathBuf> = HashSet::from([own]);
    let mut found = Vec::new();
    let mut next = vec![root];
    while !next.is_empty() {
        let mut deeper = Vec::new();
        for pid in next {
            if let Ok(namespace) = std::fs::read_link(format!("/proc/{pid}/ns/mnt"))
                && seen.insert(namespace)
            {
                found.push(pid);
            }
            deeper.extend(children.get(&pid).into_iter().flatten().copied());
        }
        next = deeper;
    }
    found
}

/// Each process's parent, as `/proc` says.
fn parents() -> HashMap<u32, u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return HashMap::new() };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| Some((pid, parent_in(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?)))
        .collect()
}

/// A process's parent, from its `/proc/<pid>/stat` (its name, in parentheses, may hold anything: what follows its last
/// parenthesis is read).
fn parent_in(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

fn children_of(parents: &HashMap<u32, u32>) -> HashMap<u32, Vec<u32>> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, &parent) in parents {
        children.entry(parent).or_default().push(pid);
    }
    for list in children.values_mut() {
        list.sort_unstable();
    }
    children
}

/// Which of `paths` a mount table (`/proc/<pid>/mountinfo`) has a mount at, or under.
fn mounted(mountinfo: &str, paths: &[PathBuf]) -> Vec<PathBuf> {
    let points: Vec<PathBuf> = mountinfo
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|point| PathBuf::from(crate::monitor::unescape(point)))
        .collect();
    paths.iter().filter(|path| points.iter().any(|point| point.starts_with(path))).cloned().collect()
}

/// Enters the container of the process `pid` (its user namespace, then its mount namespace) in a process forked for it,
/// and detaches each of `paths` there, the deepest first. One not mounted there is passed over.
fn detach_in(pid: u32, paths: &[PathBuf]) -> Result<(), String> {
    let open = |kind: &str| {
        std::fs::File::open(format!("/proc/{pid}/ns/{kind}"))
            .map_err(|e| format!("its {kind} namespace could not be opened ({e})"))
    };
    let (user, mount) = (open("user")?, open("mnt")?);
    // (Never the server's own mount namespace.)
    let own = std::fs::read_link("/proc/self/ns/mnt").map_err(|e| e.to_string())?;
    if std::fs::read_link(format!("/proc/{pid}/ns/mnt")).ok().as_ref() == Some(&own) {
        return Err("it is the server's own mount namespace".into());
    }
    let mut paths: Vec<&PathBuf> = paths.iter().collect();
    paths.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    let paths: Vec<CString> =
        paths.iter().map(|p| CString::new(p.as_os_str().as_bytes())).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    let (user, mount) = (std::os::fd::AsRawFd::as_raw_fd(&user), std::os::fd::AsRawFd::as_raw_fd(&mount));
    // SAFETY: the child forked here calls only `setns`, `umount2` and `_exit`, which are async-signal-safe, on what was
    // made before the fork (the files and the paths, kept alive by this frame until it has been waited for).
    let code = unsafe {
        let child = libc::fork();
        if child < 0 {
            return Err(format!("no process could be forked ({})", std::io::Error::last_os_error()));
        }
        if child == 0 {
            if libc::setns(user, libc::CLONE_NEWUSER) != 0 {
                libc::_exit(2);
            }
            if libc::setns(mount, libc::CLONE_NEWNS) != 0 {
                libc::_exit(3);
            }
            let mut code = 0;
            for path in &paths {
                if libc::umount2(path.as_ptr(), libc::MNT_DETACH) != 0 {
                    let errno = *libc::__errno_location();
                    // (Not mounted there, or not there at all: nothing to take away.)
                    if errno != libc::EINVAL && errno != libc::ENOENT {
                        code = 4;
                    }
                }
            }
            libc::_exit(code);
        }
        let mut status = 0;
        while libc::waitpid(child, &raw mut status, 0) < 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Err(format!("its process could not be waited for ({})", std::io::Error::last_os_error()));
            }
        }
        if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { -1 }
    };
    match code {
        0 => Ok(()),
        2 => Err("its user namespace could not be entered".into()),
        3 => Err("its mount namespace could not be entered".into()),
        4 => Err("a folder could not be detached there".into()),
        _ => Err("its process ended badly".into()),
    }
}

/// What the container shows of the channel whose copy is named `name` (see `work::view`): its copy (with its build
/// cache), its repository and its data folder.
pub fn of_channel(name: &str) -> Vec<PathBuf> {
    let copy = crate::work::view::copy(name);
    vec![copy.join("target"), copy, crate::work::view::repository(name), crate::work::view::data(name)]
}

/// Whether `path` is one of `paths`, or in one.
pub fn among(path: &Path, paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| path.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_processs_parent_is_read_past_its_name() {
        assert_eq!(parent_in("1234 (polybius) S 77 1234 1234 0 -1"), Some(77));
        assert_eq!(parent_in("9 (a) b (c) S 3 9 9"), Some(3), "a name with parentheses and spaces");
        assert_eq!(parent_in("garbled"), None);
        let parents = HashMap::from([(2, 1), (3, 1), (4, 3)]);
        let children = children_of(&parents);
        assert_eq!((children[&1].as_slice(), children[&3].as_slice()), ([2, 3].as_slice(), [4].as_slice()));
    }

    #[test]
    fn what_is_still_bound_is_read_from_the_containers_mount_table() {
        let table = "\
            1 0 0:5 / / rw - tmpfs tmpfs rw\n\
            2 1 8:2 /srv/copies/team /workspace/team rw - ext4 /dev/sda2 rw\n\
            3 2 8:2 /srv/cache /workspace/team/target rw - ext4 /dev/sda2 rw\n\
            4 1 8:2 /srv/data/my\\040dir /workspace/my\\040notes.data rw - ext4 /dev/sda2 rw\n\
            5 1 8:2 /srv/copies/teamwork /workspace/teamwork rw - ext4 /dev/sda2 rw\n";
        let paths = of_channel("team");
        assert_eq!(mounted(table, &paths), [PathBuf::from("/workspace/team/target"), PathBuf::from("/workspace/team")]);
        assert_eq!(mounted(table, &of_channel("my notes")), [PathBuf::from("/workspace/my notes.data")], "escapes read");
        assert!(mounted(table, &of_channel("gone")).is_empty(), "a name only beginning the same is another channel's");
        assert!(among(Path::new("/workspace/team.data/out.json"), &paths));
        assert!(!among(Path::new("/workspace/teamwork"), &paths));
    }

    /// The server's own process has no container: it is never entered, and nothing is taken away from it.
    #[tokio::test]
    async fn the_servers_own_mount_namespace_is_never_entered() {
        let own = std::process::id();
        // (Its children may have containers of their own, another test's: never itself.)
        assert!(!containers_under(own).contains(&own));
        let paths = of_channel("no-such-channel");
        assert_eq!(withdraw(own, paths.clone()).await, Ok(0));
        assert!(detach_in(own, &paths).unwrap_err().contains("server's own"));
        // (A process gone: nothing.)
        assert!(containers_under(u32::MAX).is_empty());
    }
}
