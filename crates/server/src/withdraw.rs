//! Takes folders bound into an agent's running containers away at once: what its container showed of a channel it no
//! longer works in (taken out of it, or the channel archived or deleted) is gone from it the moment that is known,
//! whatever the session is doing, rather than once it is idle and its container is made anew (see
//! `work::membership_changed`, which still makes it anew then).
//!
//! A container is a set of namespaces bubblewrap made, the agent's user namespace owning them: the server's user owns
//! that namespace, so a process of the server's may enter it with every power there. Each container under a process of
//! the server's (a session's, or a job's keeper) is found by its mount namespace (a descendant's that is not the
//! server's own), with every process of it there, so one that ends meanwhile leaves the others to enter it by.
//!
//! What is taken away is told by where it comes from on the server, never by where the container shows it: the
//! channel's folder (its repository, its copies and their build caches, its data folder) as the server's own mount
//! table places it on its disks (that disk, and that folder in it), matched against each mount of the container's own
//! table. So a channel renamed since the container was made (which shows it under its old name) is found all the same.
//! The match is by what a mount shows, never by who bound it: any mount of the container's that shows something within
//! the channel's folder is detached, one an admin bound there too. A mount of a folder holding the channel's (one
//! above it on the same disk) is not detached, as it shows more than the channel: the channel stays in reach there,
//! and that is said in the error log (see `reachable`).
//!
//! A process is entered only by a pidfd opened on it (`pidfd_open`), and only once that pidfd is open is it checked
//! again: still under the process asked of, in the namespace it was found in, never the server's own, and still there
//! after these were read (so they were read of that very process, its number not taken again by another's meanwhile). A
//! process forked for it (one thread, as entering a user namespace needs) enters its namespaces through that pidfd at
//! once (`setns` with `CLONE_NEWUSER | CLONE_NEWNS`) and detaches each mount found there, by a path that follows no
//! link, as what runs in the container may change its paths at will (`umount2` with `MNT_DETACH`:
//! gone from every path at once, even while something in it is open: what keeps it open, a job working in it, is
//! stopped by the caller, see `work::agent_left_channel`). Then the container's table is read again, and what is still
//! bound (a mount bound again meanwhile, one under another, a container begun meanwhile) detached again, until a pass
//! finds nothing bound, `PASSES` at most.
//!
//! The process asked of (a session's, or a job's keeper) is held by a pidfd from its spawn or its socket on (see
//! `processes::Held`): it is checked still there before and after each reading of what is under it, so that reading
//! was of its processes, its number not another's since.
//!
//! The server's own mount namespace is never entered, whatever is asked: only a namespace that is not its own is. The
//! process forked to enter one is made undumpable first, so nothing in the container (where it has every power: root
//! in a namespace the agent made for itself, say) may read the server's memory through it.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use crate::processes::Held;

/// How many times what is bound is detached, before what is still bound is said.
const PASSES: usize = 3;

/// Why a mount stays where it was detached: a namespace made inside the container (an agent's own sandbox, say) holds
/// a copy of it, locked there, which only that namespace may undo.
const LOCKED: &str = "is locked there (a namespace made inside the container holds its own copy of it, which cannot be \
    undone from outside): it stays until the processes in that namespace end";

/// Why a mount stays where it was to be detached: what the name of its place reaches there is another mount (one
/// mounted over it, or moved there meanwhile), which is never detached in its stead.
const COVERED: &str = "is under another mount there (something else is mounted over it, or was moved there meanwhile), \
    which is never detached in its stead";

/// Why a mount stays where it was to be detached: what the name of its place reaches there could not be looked at
/// (`statx` failed, or told no mount's number), and nothing is detached unseen.
const UNSEEN: &str = "could not be looked at in its place there (what its name reaches could not be told), and is never \
    detached unseen";

/// A namespace as the kernel tells it apart: its file's device and inode.
type Namespace = (u64, u64);

/// Takes what lies in `folders` (on the server) away from every container under the process `root` (the session's or
/// a job keeper's process, held). Answers how many containers it took something from (none once `root` has ended), or
/// what is still bound, and where.
pub async fn withdraw(root: Held, folders: Vec<PathBuf>) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || withdraw_now(&root, &folders)).await.map_err(|e| e.to_string())?
}

fn withdraw_now(root: &Held, folders: &[PathBuf]) -> Result<usize, String> {
    let own = Own::read()?;
    // (A folder no longer there is placed by its name: the mount table still places where it was, and a container that
    // binds it still shows it, its root marked `//deleted`, which lies within it all the same.)
    let folders: Vec<PathBuf> = folders.iter().map(|f| std::fs::canonicalize(f).unwrap_or_else(|_| f.clone())).collect();
    let sources = sources_in(&own.mountinfo, &folders);
    if sources.is_empty() {
        return Ok(0);
    }
    let (mut taken, mut why) = (HashSet::new(), HashMap::new());
    for pass in 0..=PASSES {
        // (Ended, before or while what is under it was read: its containers went with it, and what was read under its
        // number may be another's.)
        if !root.alive() {
            return Ok(taken.len());
        }
        let mut bound: Vec<(Container, Vec<Bound>)> = Vec::new();
        for container in containers_under(root, &own) {
            let Some(table) = container.table(root, &own) else { continue };
            if pass == 0 {
                for at in reachable(&table, &sources) {
                    tracing::error!(
                        "What is taken away from the container of process {} is still reachable at {} (a mount of a \
                         folder holding it)",
                        container.pids[0],
                        at.display()
                    );
                }
            }
            let points = self::bound(&table, &sources);
            if !points.is_empty() {
                bound.push((container, points));
            }
        }
        if bound.is_empty() || !root.alive() {
            return Ok(taken.len());
        }
        if pass == PASSES {
            let left = bound.iter().map(|(container, points)| {
                let why = why.get(&container.namespace).map_or("is still bound", String::as_str);
                format!("process {}: {} {why}", container.pids[0], shown(points))
            });
            return Err(left.collect::<Vec<_>>().join("; "));
        }
        for (container, points) in &bound {
            taken.insert(container.namespace);
            // (One under another mount is never reached by its name: what is over it stays, and so does it, said.)
            let open: Vec<Bound> = points.iter().filter(|p| !p.covered).cloned().collect();
            let covered = points.iter().any(|p| p.covered).then_some(COVERED);
            let detached = if open.is_empty() { Ok(None) } else { container.detach(root, &own, &open) };
            match detached.map(|stays| stays.or(covered)) {
                Ok(Some(stays)) => why.insert(container.namespace, stays.to_owned()),
                Ok(None) => why.remove(&container.namespace),
                Err(problem) => why.insert(container.namespace, format!("could not be detached: {problem}")),
            };
        }
    }
    unreachable!("the last pass answers")
}

fn shown(points: &[Bound]) -> String {
    points.iter().map(|p| p.point.display().to_string()).collect::<Vec<_>>().join(", ")
}

/// The server's own: its mount and user namespaces, and its mount table.
struct Own {
    mount: Namespace,
    user: Namespace,
    mountinfo: String,
}

impl Own {
    fn read() -> Result<Own, String> {
        let read = |kind: &str| {
            namespace(&format!("/proc/self/ns/{kind}"))
                .map_err(|e| format!("the server's own {kind} namespace could not be read ({e})"))
        };
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
            .map_err(|e| format!("the server's own mount table could not be read ({e})"))?;
        Ok(Own { mount: read("mnt")?, user: read("user")?, mountinfo })
    }
}

/// The namespace a `/proc/…/ns/…` file stands for.
fn namespace(path: &str) -> std::io::Result<Namespace> {
    let meta = std::fs::metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// A mount of a mount table (`/proc/<pid>/mountinfo`): its disk (`major:minor`), the folder of that disk it shows, and
/// where it shows it.
struct Mount {
    /// Its number in the table, as `statx` tells it (`STATX_MNT_ID`).
    id: u64,
    /// The number of the mount it is mounted on.
    parent: u64,
    device: String,
    root: PathBuf,
    point: PathBuf,
}

fn mounts(mountinfo: &str) -> Vec<Mount> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (id, parent) = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
            let (device, root, point) = (fields.next()?, fields.next()?, fields.next()?);
            let unescaped = |field: &str| PathBuf::from(crate::monitor::unescape(field));
            Some(Mount { id, parent, device: device.to_owned(), root: unescaped(root), point: unescaped(point) })
        })
        .collect()
}

/// Where a folder of the server's lies on its disks: a disk, and a folder of it.
#[derive(Debug, PartialEq, Eq)]
struct Source {
    device: String,
    root: PathBuf,
}

/// Where `folders` lie on the server's disks, as its own mount table (`mountinfo`) says: each on the mount it lies on
/// (the deepest above it, the last listed of those: mounted over the others), and every mount within it.
fn sources_in(mountinfo: &str, folders: &[PathBuf]) -> Vec<Source> {
    let mounts = mounts(mountinfo);
    let mut sources = Vec::new();
    for folder in folders {
        let on = mounts.iter().filter(|m| folder.starts_with(&m.point)).max_by_key(|m| m.point.components().count());
        if let Some(on) = on
            && let Ok(rest) = folder.strip_prefix(&on.point)
        {
            let root = if rest.as_os_str().is_empty() { on.root.clone() } else { on.root.join(rest) };
            sources.push(Source { device: on.device.clone(), root });
        }
        for within in mounts.iter().filter(|m| m.point.starts_with(folder) && m.point != *folder) {
            sources.push(Source { device: within.device.clone(), root: within.root.clone() });
        }
    }
    sources
}

/// A place in a container where a mount shows something of a channel: the number in the table of the mount on top
/// there (the one its name reaches), and whether that one is another (`covered`: something else mounted over it).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bound {
    id: u64,
    point: PathBuf,
    covered: bool,
}

/// Where a container's mount table (`mountinfo`) shows something of `sources`, the deepest first, with the mount on top
/// at each place: the one mounted there that no other mounted there is mounted on (told by their parents, never by
/// their order in the table, which a mount moved beneath another does not keep).
fn bound(mountinfo: &str, sources: &[Source]) -> Vec<Bound> {
    let mounts = mounts(mountinfo);
    let of = |mount: &Mount| sources.iter().any(|s| s.device == mount.device && mount.root.starts_with(&s.root));
    let mut points: Vec<Bound> = Vec::new();
    for mount in mounts.iter().filter(|m| of(m)) {
        if points.iter().any(|p| p.point == mount.point) {
            continue;
        }
        let here: Vec<&Mount> = mounts.iter().filter(|m| m.point == mount.point).collect();
        let top = here.iter().copied().rfind(|m| !here.iter().any(|over| over.parent == m.id)).unwrap_or(mount);
        points.push(Bound { id: top.id, point: mount.point.clone(), covered: !of(top) });
    }
    points.sort_by_key(|p| std::cmp::Reverse(p.point.components().count()));
    points
}

/// Where a container's mount table (`mountinfo`) shows something of `sources` through a mount of a folder holding it
/// (above it on the same disk), which is not detached as it shows more: where it stays in reach there.
fn reachable(mountinfo: &str, sources: &[Source]) -> Vec<PathBuf> {
    let mut at: Vec<PathBuf> = Vec::new();
    for mount in mounts(mountinfo) {
        for source in sources.iter().filter(|s| s.device == mount.device && s.root != mount.root) {
            if let Ok(rest) = source.root.strip_prefix(&mount.root)
                && !at.contains(&mount.point.join(rest))
            {
                at.push(mount.point.join(rest));
            }
        }
    }
    at
}

/// A container: a mount namespace, and the processes found in it (nearest the process asked of first).
struct Container {
    namespace: Namespace,
    pids: Vec<i32>,
}

impl Container {
    /// Its mount table, read through the first of its processes still there under `root`. None if none is.
    fn table(&self, root: &Held, own: &Own) -> Option<String> {
        self.pids.iter().filter_map(|&pid| Member::open(pid, root, self.namespace, own)).find_map(|m| m.table())
    }

    /// Detaches `points` there, entering it through the first of its processes still there under `root` that lets it.
    /// Answers why one of them stays there, if one does (see `LOCKED`, `COVERED`, `UNSEEN`).
    fn detach(&self, root: &Held, own: &Own, points: &[Bound]) -> Result<Option<&'static str>, String> {
        let mut problem = None;
        for member in self.pids.iter().filter_map(|&pid| Member::open(pid, root, self.namespace, own)) {
            match member.detach(own, points) {
                Ok(stays) => return Ok(stays),
                Err(e) => {
                    problem.get_or_insert(format!("through process {}, {e}", member.pid));
                }
            }
        }
        Err(problem.unwrap_or_else(|| "none of its processes is there any more".to_owned()))
    }
}

/// The containers under the process `root`: each mount namespace among its descendants (itself included) that is not
/// the server's own, with its processes, outermost first. Read from `/proc` as it is: each is checked again as it is
/// entered (see `Member::open`).
fn containers_under(root: &Held, own: &Own) -> Vec<Container> {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for (pid, parent) in crate::processes::parents() {
        children.entry(parent).or_default().push(pid);
    }
    let mut found: Vec<Container> = Vec::new();
    let Ok(root) = i32::try_from(root.pid()) else { return found };
    let mut next = vec![root];
    while !next.is_empty() {
        let mut deeper = Vec::new();
        for pid in next {
            if let Ok(namespace) = namespace(&format!("/proc/{pid}/ns/mnt"))
                && namespace != own.mount
            {
                match found.iter_mut().find(|c| c.namespace == namespace) {
                    Some(container) => container.pids.push(pid),
                    None => found.push(Container { namespace, pids: vec![pid] }),
                }
            }
            let mut below = children.get(&pid).cloned().unwrap_or_default();
            below.sort_unstable();
            deeper.extend(below);
        }
        next = deeper;
    }
    found
}

/// Whether the process `pid` is `root` or under it, as `/proc` says now.
fn descends(pid: i32, root: i32) -> bool {
    let mut at = pid;
    for _ in 0..64 {
        if at == root {
            return true;
        }
        match crate::processes::parent_of(at) {
            Some(parent) if parent > 0 && parent != at => at = parent,
            _ => return false,
        }
    }
    false
}

/// A process of a container, held by a pidfd: while that is open, its number is never another's.
struct Member {
    pid: i32,
    held: Held,
}

impl Member {
    /// The process `pid`, held by a pidfd, then checked again: still `root` or under it (`root` still there once that
    /// was read, so it was its), still in the mount namespace `namespace`, which is not the server's own, and still
    /// there once those were read (so they were its). None if any of that fails.
    fn open(pid: i32, root: &Held, namespace: Namespace, own: &Own) -> Option<Member> {
        let member = Member::opened(pid)?;
        let there = self::namespace(&format!("/proc/{pid}/ns/mnt")).ok()?;
        let under = i32::try_from(root.pid()).is_ok_and(|root| descends(pid, root)) && root.alive();
        (there == namespace && there != own.mount && under && member.held.alive()).then_some(member)
    }

    /// The process `pid`, held by a pidfd, unchecked.
    fn opened(pid: i32) -> Option<Member> {
        Some(Member { pid, held: Held::open(u32::try_from(pid).ok()?)? })
    }

    /// Its container's mount table, read while it is known to be this process. None if it is gone.
    fn table(&self) -> Option<String> {
        let table = std::fs::read_to_string(format!("/proc/{}/mountinfo", self.pid)).ok()?;
        self.held.alive().then_some(table)
    }

    /// Enters its container (its user namespace, when not the server's own, and its mount namespace, at once, through
    /// its pidfd) in a process forked for it, and detaches each of `points` there, in their order (the deepest first).
    /// Answers why one stays there, if one does (see `LOCKED`, `COVERED`, `UNSEEN`).
    fn detach(&self, own: &Own, points: &[Bound]) -> Result<Option<&'static str>, String> {
        // (Read again now, while it is known to be this process: never the server's own mount namespace.)
        let read = |kind: &str| namespace(&format!("/proc/{}/ns/{kind}", self.pid));
        let (mount, user) = (read("mnt"), read("user"));
        if !self.held.alive() {
            return Err("it ended".into());
        }
        let mount = mount.map_err(|e| format!("its mount namespace could not be read ({e})"))?;
        let user = user.map_err(|e| format!("its user namespace could not be read ({e})"))?;
        if mount == own.mount {
            return Err("it is the server's own mount namespace".into());
        }
        let flags = libc::CLONE_NEWNS | if user == own.user { 0 } else { libc::CLONE_NEWUSER };
        // (Each by the folder it lies in, its name there and its number: see `Member::detach`'s steps in the child.)
        let mut targets: Vec<(CString, CString, u64)> = Vec::new();
        for Bound { id, point, .. } in points {
            let (Some(parent), Some(name)) = (point.parent(), point.file_name()) else { continue };
            let text = |part: &[u8]| CString::new(part).map_err(|e| e.to_string());
            targets.push((text(parent.as_os_str().as_bytes())?, text(name.as_bytes())?, *id));
        }
        // SAFETY: `open_how` is plain numbers, all of them zero a valid value.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = u64::try_from(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC).map_err(|e| e.to_string())?;
        how.resolve = libc::RESOLVE_NO_SYMLINKS;
        // SAFETY: `statx` is plain numbers, all of them zero a valid value.
        let mut seen: libc::statx = unsafe { std::mem::zeroed() };
        let pidfd = self.held.fd();
        // SAFETY: the child forked here calls only `prctl`, `setns`, `openat2`, `fchdir`, `statx`, `umount2`, `close`
        // and `_exit`, plain system calls, on what was made before the fork (the pidfd, `how`, `seen` and the paths, kept
        // alive by this frame until it has been waited for).
        let code = unsafe {
            let child = libc::fork();
            if child < 0 {
                return Err(format!("no process could be forked ({})", std::io::Error::last_os_error()));
            }
            if child == 0 {
                // (Undumpable before it enters: a process with every power in the namespace it enters, root in one the
                // agent made for itself, could otherwise trace it, and read the copy of the server's memory it is.)
                if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
                    libc::_exit(ENTER + (*libc::__errno_location()).clamp(1, 63));
                }
                if libc::setns(pidfd, flags) != 0 {
                    libc::_exit(ENTER + (*libc::__errno_location()).clamp(1, 63));
                }
                let mut code = 0;
                // Each mount by a path followed through no link there (the container's own, which what runs in it may
                // change at will, to have another detached instead): the folder it lies in opened through none
                // (`RESOLVE_NO_SYMLINKS`) and made the working folder; then what its name there reaches, never
                // following it if it is a link, is detached (`UMOUNT_NOFOLLOW`) only if it is the very mount read in
                // the table (`statx`'s `STATX_MNT_ID`): folders above it renamed or moved meanwhile, it is left to the
                // table read again.
                let size = std::mem::size_of::<libc::open_how>();
                for (parent, name, id) in &targets {
                    let folder = libc::syscall(libc::SYS_openat2, libc::AT_FDCWD, parent.as_ptr(), &raw const how, size);
                    let folder = libc::c_int::try_from(folder).unwrap_or(-1);
                    let detached = if folder >= 0 && libc::fchdir(folder) == 0 {
                        let mask = libc::STATX_MNT_ID;
                        let asked = libc::syscall(
                            libc::SYS_statx,
                            libc::AT_FDCWD,
                            name.as_ptr(),
                            libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
                            mask,
                            &raw mut seen,
                        );
                        let unseen = asked != 0 || seen.stx_mask & mask == 0;
                        if unseen || seen.stx_mnt_id != *id {
                            let errno = if asked != 0 { *libc::__errno_location() } else { 0 };
                            libc::close(folder);
                            match (unseen, errno) {
                                // (Gone meanwhile, with what it was under: the table read again tells.)
                                (true, libc::ENOENT) => {}
                                // (Not told: said, unless another reason is.)
                                (true, _) if code == 0 => code = 3,
                                (true, _) => {}
                                // (Not the mount read: another over it, or it moved meanwhile. Said, unless one is
                                // locked.)
                                (false, _) if code == 0 || code == 3 => code = 2,
                                (false, _) => {}
                            }
                            continue;
                        }
                        libc::umount2(name.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW)
                    } else {
                        -1
                    };
                    let errno = if detached == 0 { 0 } else { *libc::__errno_location() };
                    if folder >= 0 {
                        libc::close(folder);
                    }
                    if detached != 0 {
                        match errno {
                            // (Gone meanwhile, with what it was under.)
                            libc::ENOENT => {}
                            // (Not a mount there any more, or locked there: the table read again tells.)
                            libc::EINVAL if code <= 3 => code = 1,
                            libc::EINVAL => {}
                            errno => code = DETACH + errno.clamp(1, 127),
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
        let error = |code: i32| std::io::Error::from_raw_os_error(code);
        match code {
            0 => Ok(None),
            1 => Ok(Some(LOCKED)),
            2 => Ok(Some(COVERED)),
            3 => Ok(Some(UNSEEN)),
            ENTER..DETACH => Err(format!("its namespaces could not be entered ({})", error(code - ENTER))),
            DETACH..=255 => Err(format!("a mount could not be detached there ({})", error(code - DETACH))),
            _ => Err("its process ended badly".into()),
        }
    }
}

/// How the process forked to detach says it could not enter the container (`ENTER` + its error) or detach a mount there
/// (`DETACH` + its error).
const ENTER: i32 = 64;
const DETACH: i32 = 128;

/// The folders on the server of `channel`'s that its containers show (see `work::view`): its own folder, which holds
/// its repository, its copies and their build caches, and its data folder (as the layout names it, and as the disk
/// has it, when that differs). None for a direct conversation, which has none.
pub fn of_channel(layout: &crate::layout::Layout, channel: &polybius_protocol::Channel) -> Vec<PathBuf> {
    let Some(folder) = layout.channel(channel) else { return Vec::new() };
    match std::fs::canonicalize(&folder) {
        Ok(real) if real != folder => vec![folder, real],
        _ => vec![folder],
    }
}

/// Whether `path` is one of `paths`, or in one.
pub fn among(path: &Path, paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| path.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server's own mount table: its workspace on a disk of its own, one channel's folder on another (mounted over
    /// what was there), and that channel's data folder on a third.
    const OWN: &str = "\
        22 1 8:2 / / rw - ext4 /dev/sda2 rw\n\
        30 22 8:3 / /srv rw - ext4 /dev/sdb1 rw\n\
        31 30 8:3 /old /srv/ws/channels/abc rw - ext4 /dev/sdb1 rw\n\
        32 30 8:5 /chan /srv/ws/channels/abc rw - ext4 /dev/sdd1 rw\n\
        33 32 8:4 /vol /srv/ws/channels/abc/data rw - ext4 /dev/sdc1 rw\n";

    #[test]
    fn a_folder_is_placed_on_the_servers_disks_by_its_own_mount_table() {
        let abc = PathBuf::from("/srv/ws/channels/abc");
        let source = |device: &str, root: &str| Source { device: device.into(), root: root.into() };
        // (On the mount over the others there, and with the mount within it.)
        assert_eq!(sources_in(OWN, std::slice::from_ref(&abc)), [source("8:5", "/chan"), source("8:4", "/vol")]);
        assert_eq!(sources_in(OWN, &[abc.join("copies")]), [source("8:5", "/chan/copies")]);
        assert_eq!(sources_in(OWN, &[PathBuf::from("/srv/ws/channels/abcd")]), [source("8:3", "/ws/channels/abcd")]);
        assert_eq!(sources_in(OWN, &[PathBuf::from("/home/x")]), [source("8:2", "/home/x")]);
    }

    #[test]
    fn what_is_bound_is_told_by_where_it_comes_from_never_by_its_name_there() {
        let bound = |table: &str, sources: &[Source]| bound(table, sources).into_iter().map(|b| b.point).collect::<Vec<_>>();
        let sources = sources_in(OWN, &[PathBuf::from("/srv/ws/channels/abcd")]);
        // A container made while the channel was named `team`: renamed since, it is found all the same.
        let table = "\
            1 0 0:50 / / rw - tmpfs tmpfs rw\n\
            2 1 8:3 /ws/channels/abcd/copies/ada@team-1 /workspace/team rw - ext4 /dev/sdb1 rw\n\
            3 2 8:3 /ws/channels/abcd/copies/ada@cache /workspace/team/target rw - ext4 /dev/sdb1 rw\n\
            4 1 8:3 /ws/channels/abcd/repository.git /workspace/team.git ro - ext4 /dev/sdb1 rw\n\
            5 1 8:3 /ws/channels/abcde/copies/ada@other-1 /workspace/other rw - ext4 /dev/sdb1 rw\n\
            6 1 8:2 /ws/channels/abcd /workspace/elsewhere rw - ext4 /dev/sda2 rw\n\
            7 1 8:3 /ws/channels/abcd/data/my\\040dir /workspace/my\\040notes.data rw - ext4 /dev/sdb1 rw\n\
            8 1 8:3 /ws /workspace/all rw - ext4 /dev/sdb1 rw\n\
            9 1 8:3 /ws/channels/abcd/copies/ada@gone//deleted /workspace/gone rw - ext4 /dev/sdb1 rw\n";
        assert_eq!(
            bound(table, &sources),
            ["/workspace/team/target", "/workspace/team", "/workspace/team.git", "/workspace/my notes.data", "/workspace/gone"]
                .map(PathBuf::from),
            "deepest first, a folder removed while bound too; another channel's (a name only beginning the same), \
             another disk's, and a folder holding it whole are not its"
        );
        // The channel's own folder removed while bound: still its.
        let gone = "1 0 0:50 / / rw - tmpfs tmpfs rw\n\
            2 1 8:3 /ws/channels/abcd//deleted /workspace/team rw - ext4 /dev/sdb1 rw\n";
        assert_eq!(bound(gone, &sources), [PathBuf::from("/workspace/team")]);
        assert_eq!(
            reachable(table, &sources),
            [PathBuf::from("/workspace/all/channels/abcd")],
            "a folder holding it shows it all the same, where it is said"
        );
        // Its data folder on a disk of its own.
        let table = "1 0 0:50 / / rw - tmpfs tmpfs rw\n2 1 8:4 /vol/x /workspace/team.data rw - ext4 /dev/sdc1 rw\n";
        let abc = sources_in(OWN, &[PathBuf::from("/srv/ws/channels/abc")]);
        assert_eq!(bound(table, &abc), [PathBuf::from("/workspace/team.data")]);
        assert!(bound(table, &sources).is_empty());
        // Each with the number of the mount on top at its place, told by parents, never by order: the one no other
        // mounted there is mounted on (listed first here, as a mount moved beneath another leaves it); another's mount
        // over the channel's, said covered, and never detached in its stead.
        let table = "\
            1 0 0:50 / / rw - tmpfs tmpfs rw\n\
            57 41 8:3 /ws/channels/abcd/copies/ada@team-2 /workspace/team rw - ext4 /dev/sdb1 rw\n\
            41 1 8:3 /ws/channels/abcd/copies/ada@team-1 /workspace/team rw - ext4 /dev/sdb1 rw\n\
            60 1 8:3 /ws/channels/abcd/data /workspace/team.data rw - ext4 /dev/sdb1 rw\n\
            70 60 8:2 /elsewhere /workspace/team.data rw - ext4 /dev/sda2 rw\n\
            80 1 8:3 /ws/channels/abcd/repository.git /workspace/team.git ro - ext4 /dev/sdb1 rw\n\
            81 80 8:3 /ws/channels/abcd/repository.git /workspace/team.git ro - ext4 /dev/sdb1 rw\n";
        assert_eq!(
            super::bound(table, &sources),
            [
                Bound { id: 57, point: PathBuf::from("/workspace/team"), covered: false },
                Bound { id: 70, point: PathBuf::from("/workspace/team.data"), covered: true },
                Bound { id: 81, point: PathBuf::from("/workspace/team.git"), covered: false },
            ]
        );
        // Another's mount under the channel's: the channel's on top, detached alone.
        let table = "\
            1 0 0:50 / / rw - tmpfs tmpfs rw\n\
            90 1 8:2 /elsewhere /workspace/team rw - ext4 /dev/sda2 rw\n\
            91 90 8:3 /ws/channels/abcd /workspace/team rw - ext4 /dev/sdb1 rw\n";
        assert_eq!(super::bound(table, &sources), [Bound { id: 91, point: PathBuf::from("/workspace/team"), covered: false }]);
        assert!(among(Path::new("/srv/ws/channels/abc/data/out.json"), &[PathBuf::from("/srv/ws/channels/abc")]));
        assert!(!among(Path::new("/srv/ws/channels/abcd"), &[PathBuf::from("/srv/ws/channels/abc")]));
    }

    /// The server's own process has no container: it is never entered, and nothing is taken away from it.
    #[tokio::test]
    async fn the_servers_own_mount_namespace_is_never_entered() {
        let own = Own::read().unwrap();
        let me = i32::try_from(std::process::id()).unwrap();
        // (Its children may have containers of their own, another test's: never itself.)
        let held = Held::open(std::process::id()).unwrap();
        assert!(containers_under(&held, &own).iter().all(|c| !c.pids.contains(&me) && c.namespace != own.mount));
        assert!(Member::open(me, &held, own.mount, &own).is_none(), "never opened as a container's");
        let tmp = [Bound { id: 1, point: PathBuf::from("/tmp"), covered: false }];
        assert!(Member::opened(me).unwrap().detach(&own, &tmp).unwrap_err().contains("server's own"));
        let folder = std::env::temp_dir().join(format!("polybius-withdraw-own-{me}"));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(withdraw(held.clone(), vec![folder.clone()]).await, Ok(0));
        // (A process gone, or a folder that is not there: nothing.)
        assert!(Member::opened(i32::MAX).is_none());
        assert_eq!(withdraw(held.clone(), vec![folder.join("none")]).await, Ok(0));
        let mut ended = tokio::process::Command::new("true").spawn().unwrap();
        let gone = Held::open(ended.id().unwrap()).unwrap();
        ended.wait().await.unwrap();
        assert_eq!(withdraw(gone, vec![folder.clone()]).await, Ok(0), "ended: nothing is read under its number");
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A container of user and mount namespaces of its own, a channel's folder bound in it beside another's: the
    /// channel's alone is taken away, the other's stays, and nothing at all while the process it is asked for has ended.
    /// (Only where user namespaces may be made: a sandbox that forbids them, as some test runners are, has no containers
    /// to take anything from. Where `POLYBIUS_REQUIRE_USERNS` is set, one that cannot be made fails the test.)
    #[tokio::test]
    async fn a_channels_folder_is_taken_away_from_a_live_container_and_nothing_else() {
        let base = std::env::temp_dir().join(format!("polybius-withdraw-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for folder in ["channel", "view", "other", "kept"] {
            std::fs::create_dir_all(base.join(folder)).unwrap();
        }
        let base = std::fs::canonicalize(&base).unwrap();
        let at = |folder: &str| base.join(folder).display().to_string();
        let script = format!(
            "mount --bind '{}' '{}' && mount --bind '{}' '{}' && echo ready && exec sleep 60",
            at("channel"),
            at("view"),
            at("other"),
            at("kept")
        );
        let mut container = tokio::process::Command::new("unshare")
            .args(["--user", "--map-current-user", "--mount", "--propagation", "private", "sh", "-c", &script])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut said = String::new();
        let out = container.stdout.take().unwrap();
        let _ = tokio::io::AsyncReadExt::read_to_string(&mut tokio::io::AsyncReadExt::take(out, 6), &mut said).await;
        if said != "ready\n" {
            assert!(
                std::env::var_os("POLYBIUS_REQUIRE_USERNS").is_none(),
                "No user namespace could be made here, yet POLYBIUS_REQUIRE_USERNS says one must be"
            );
            eprintln!("No user namespace could be made here: nothing to take away");
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        let pid = container.id().unwrap();
        let held = Held::open(pid).unwrap();
        let table = || std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).unwrap();
        assert!(table().contains(&at("view")) && table().contains(&at("kept")));
        // (Asked under its number with a pidfd of a process that has ended: told gone, its number never read.)
        let mut ended = tokio::process::Command::new("true").spawn().unwrap();
        let dead = Held::open(ended.id().unwrap()).unwrap();
        ended.wait().await.unwrap();
        assert_eq!(withdraw(dead.numbered(pid), vec![base.join("channel")]).await, Ok(0));
        assert!(table().contains(&at("view")), "an ended process's number is never entered");
        assert_eq!(withdraw(held.clone(), vec![base.join("channel")]).await, Ok(1));
        assert!(!table().contains(&at("view")), "the channel's folder is gone from it");
        assert!(table().contains(&at("kept")), "the other's stays");
        assert_eq!(withdraw(held, vec![base.join("channel")]).await, Ok(0), "nothing of it is left to take");
        let _ = container.kill().await;
        let _ = std::fs::remove_dir_all(&base);
    }
}
