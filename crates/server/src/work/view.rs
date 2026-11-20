//! What the agent sees in its container: one fixed view, the same wherever Polybius keeps things on disk, so the disk
//! can be laid out anew without the agent noticing. Every path the agent is told (its instructions, the copies and
//! repositories listed there, the files given to it, the data folders, its memory, the build slot's lock) is its path
//! in this view; every path the server uses itself stays the one on disk. A `View` holds both: each folder or file
//! bound into the container (a `Bind`: where it is on the server, where the container shows it, whether it is written
//! to), and maps a path from one to the other.
//!
//! - `/workspace`, its working folder, holds the workspace's `AGENTS.md` (read only) and, for each channel it is given,
//!   named after its copy (`name`): `<name>`, its copy of the channel's repository (a resident session's own, for the
//!   channels it may change, with the build cache the sessions share as its `target`), read only where the person
//!   asking may not change the channel; `<name>.git`, the channel's repository itself, read only (an archived
//!   channel's too, without a copy, when the admin lets it read them); and `<name>.data`, the channel's data folder,
//!   written to or read only as `channel_data` says. Nothing else is written there.
//! - `/home/<agent>`, its home (`HOME`), holds what is its own: its memory and Claude Code's sign-in (`.claude`, over
//!   which its place's own Claude Code sessions and the server's settings for Claude Code are bound), `proposals`
//!   (where it proposes a new `AGENTS.md`), `tmp` (its own files, kept between pieces of work) and `inbox` (the files
//!   of what it reads in the place it works in, read only: see `inbox`).
//! - `/opt/polybius/bin` and `/run/polybius/build.lock`: the build slot's programs and its lock, read only.
//! - The server folders the admin lets it reach, each at its own path (see `agent_access`), never where the view has
//!   anything of its own (`reserved`).
//!
//! Before this view, the container showed the data folder's own paths (`Layout::shown_before`). Until
//! `OLD_PATHS_UNTIL`, each path it showed then is a link to its new place, so the commands, memories and Claude Code
//! sessions written before still resolve (the absolute paths in git's worktrees too, until the agent repairs them),
//! and the agent is told once where things are now (`notice`). Claude Code keeps sessions by the folder it works in:
//! those of the folder it worked in before are moved once to `/workspace`'s name, at the server's start, so the
//! conversations go on (`settle`).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use polybius_protocol::Channel;

use super::Copy;
use crate::harness::claude_code::SESSION_FOLDERS;
use crate::{AppState, agent_access::Mount, agent_tools::Folders, jobs::Place, layout::Layout};

/// The agent's working folder in its container.
pub const WORKSPACE: &str = "/workspace";
/// The build slot's programs in a container (`Layout::build_slot` on the server).
pub const TOOLS: &str = "/opt/polybius/bin";
/// The build slot's lock in a container (`Layout::build_lock` on the server).
pub const BUILD_LOCK: &str = "/run/polybius/build.lock";
/// Where every container has what is the view's own, besides the agent's home: its working folder, the build slot and
/// Polybius's program and sockets (see `approvals::RELAY_IN_CONTAINER`), Node and the Rust tools.
const RESERVED: [&str; 5] = [WORKSPACE, "/opt/polybius", "/run/polybius", "/opt/node", "/opt/cargo"];

/// Until when (2026-12-16, 30 days after the view came) the paths the container showed before lead to their new
/// places, and the agent is told once where things are now (only an agent that worked before the view: a new
/// workspace's never saw them). After it, neither is done any more: this, `View::links`, `Folders`' aliases, `notice`
/// and `settle_notice` can then be removed (`settle` stays, for a workspace updated later from an older version).
pub const OLD_PATHS_UNTIL: i64 = 1_797_379_200_000;
/// That day, as the agent is told.
const OLD_PATHS_UNTIL_DAY: &str = "2026-12-16";

/// The setting that says whether the agent is to be told once where things are now: `due` (it worked before the
/// view), `told`, or `none` (it never saw the old paths).
const NOTICE_SETTING: &str = "agent_view_notice";

/// A folder or file bound into the container: where it is on the server, where the container shows it, and whether
/// it is written to there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bind {
    pub host: PathBuf,
    pub container: PathBuf,
    pub rw: bool,
}

impl Bind {
    fn new(host: impl Into<PathBuf>, container: impl Into<PathBuf>, rw: bool) -> Bind {
        Bind { host: host.into(), container: container.into(), rw }
    }

    /// The same folder in the container as on the server (what the server's own chores and the admin's folders use).
    fn same(path: impl Into<PathBuf>, rw: bool) -> Bind {
        let path = path.into();
        Bind { host: path.clone(), container: path, rw }
    }

    /// Bubblewrap's arguments for it.
    pub fn args(&self) -> [OsString; 3] {
        let how = if self.rw { "--bind" } else { "--ro-bind" };
        [how.into(), self.host.clone().into_os_string(), self.container.clone().into_os_string()]
    }
}

/// The name a channel's copy has, in the view and among the copies on disk: its repository's name, or its number. (A
/// repository's name is made of lowercase letters, digits and hyphens, from the channel's slug: no dot, so the names
/// beside it, `<name>.git` and `<name>.data`, never clash with another.)
pub fn name(channel: &Channel) -> String {
    let name = channel
        .repository
        .as_ref()
        .map(|r| r.name.clone())
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !n.starts_with('-'));
    name.unwrap_or_else(|| channel.id.to_string())
}

/// Where the container shows the copy named `name`.
pub fn copy(name: &str) -> PathBuf {
    Path::new(WORKSPACE).join(name)
}

/// Where the container shows the repository of the copy named `name`.
pub fn repository(name: &str) -> PathBuf {
    Path::new(WORKSPACE).join(format!("{name}.git"))
}

/// Where the container shows the data folder of the channel whose copy is named `name`.
pub fn data(name: &str) -> PathBuf {
    Path::new(WORKSPACE).join(format!("{name}.data"))
}

/// The server's home, if it has one. (Not in tests: their answers must not depend on the home of whoever runs them,
/// which inside an agent's own container is that agent's `/home/<agent>`; `home_with` is tested with homes given.)
fn server_home() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Whether one of two paths holds the other (or they are the same).
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// The agent's home in its container, for the agent `agent` (its username): `/home/<agent>`.
pub fn home(layout: &Layout, agent: &str) -> PathBuf {
    home_with(layout.root(), server_home().as_deref(), agent)
}

/// `home`, with the workspace's root and the server's home given: `/home/<agent>`, or `/home/agent` should its username
/// not name a folder, or lead to the server's home or the workspace, or hold them (both are partly in the container, at
/// their own paths).
fn home_with(root: &Path, server: Option<&Path>, agent: &str) -> PathBuf {
    let fits = (1..=32).contains(&agent.len())
        && !agent.starts_with('.')
        && agent.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    let clashes = |home: &Path| overlap(home, root) || server.is_some_and(|s| overlap(home, s));
    let named = Path::new("/home").join(agent);
    if fits && !clashes(&named) {
        return named;
    }
    ["/home/agent", "/home/polybius-agent"]
        .map(PathBuf::from)
        .into_iter()
        .find(|h| !clashes(h))
        .unwrap_or_else(|| "/agent".into())
}

/// Where Claude Code keeps the agent's sign-in, settings and memory in its container (`home`: its home there): where it
/// is in its home, or `.claude` there when it is kept elsewhere (`POLYBIUS_AGENT_CLAUDE_CONFIG`), bound there.
pub fn config(layout: &Layout, home: &Path) -> PathBuf {
    match layout.claude_config().strip_prefix(layout.agent_home()) {
        Ok(inside) if !inside.as_os_str().is_empty() => home.join(inside),
        _ => home.join(".claude"),
    }
}

/// The paths the agent `agent`'s container keeps for itself: the view's own, and its home. No server folder the admin
/// gives it may be there, hold them or lie in them.
pub fn reserved(layout: &Layout, agent: &str) -> Vec<PathBuf> {
    let mut reserved: Vec<PathBuf> = RESERVED.iter().map(PathBuf::from).collect();
    reserved.push(home(layout, agent));
    reserved
}

/// What a piece of work is given, for its view.
pub(super) struct Given<'a> {
    pub layout: &'a Layout,
    /// The agent's username.
    pub agent: &'a str,
    /// Its copies of the channels' repositories.
    pub copies: &'a [Copy],
    /// The archived channels it may read, each with its repository on the server: no copy, the repository alone.
    pub archived: &'a [(Channel, PathBuf)],
    /// The channels' data folders it is given (see `channel_data::mounts`).
    pub data: &'a [(Channel, Mount)],
    /// The server folders the admin lets it reach, parents first (see `agent_access::mounts`), and what is hidden in
    /// them (Polybius's backups).
    pub mounts: &'a [Mount],
    pub masks: &'a [PathBuf],
    /// Its place's own Claude Code sessions (see `place_sessions`).
    pub sessions: &'a Path,
    pub place: Place,
    /// Whether it is a resident session (its own copies, with their build caches, where the shared ones are shown).
    pub resident: bool,
}

/// What a piece of work's container shows (see the module's notes).
#[derive(Clone, Debug)]
pub struct View {
    /// The agent's home there.
    home: PathBuf,
    /// Where Claude Code keeps its sign-in, settings and memory there.
    config: PathBuf,
    /// Each folder or file bound, in order: parents before what is bound in them.
    binds: Vec<Bind>,
    /// What is hidden in the server folders bound (each at its own path): an empty folder in its place.
    masks: Vec<PathBuf>,
    /// The paths the container showed before, each a link to its new place (empty after `OLD_PATHS_UNTIL`).
    links: Vec<(PathBuf, PathBuf)>,
    /// The agent's own folders there, where it may attach files from: its copies (with their build caches), its home,
    /// its proposals, its own files and its inbox.
    own: Vec<PathBuf>,
}

impl View {
    /// The view of a piece of work given `given`, with the old paths' links if they still lead there (`old_paths`).
    pub(super) fn of(given: &Given<'_>, old_paths: bool) -> View {
        let layout = given.layout;
        let home = home(layout, given.agent);
        let config = config(layout, &home);
        let before = Layout::legacy(layout.shown_before());
        let mut view = View {
            home: home.clone(),
            config: config.clone(),
            binds: Vec::new(),
            masks: given.masks.to_vec(),
            links: Vec::new(),
            own: Vec::new(),
        };
        // Each bound, with whether it is its own (attachable), and where the container showed it before, if anywhere.
        let mut olds: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut add = |view: &mut View, bind: Bind, own: bool, old: Option<PathBuf>| {
            if own {
                view.own.push(bind.container.clone());
            }
            if let Some(old) = old {
                olds.push((old, bind.container.clone()));
            }
            view.binds.push(bind);
        };
        // The working folder: the workspace's instructions, and each channel's copy, repository and data folder.
        let instructions = layout.instructions();
        if instructions.is_file() {
            let shown = Path::new(WORKSPACE).join(super::INSTRUCTIONS);
            add(&mut view, Bind::new(instructions, shown, false), false, Some(before.instructions()));
        }
        for copy in given.copies {
            let shown = self::copy(&copy.name);
            let old = Some(before.copy(&copy.name));
            if given.resident && copy.writable {
                // (A resident session's own copy, with the build cache the sessions share for it.)
                add(&mut view, Bind::new(&copy.path, &shown, true), true, old);
                let cache = layout.cache_of(&copy.channel, &copy.name);
                add(&mut view, Bind::new(cache, shown.join("target"), true), true, None);
            } else {
                add(&mut view, Bind::new(&copy.path, &shown, copy.writable), true, old);
            }
            let old = Some(before.repository(copy.channel.id, &copy.channel.name));
            add(&mut view, Bind::new(&copy.repo, self::repository(&copy.name), false), false, old);
        }
        for (channel, repo) in given.archived {
            let old = Some(before.repository(channel.id, &channel.name));
            add(&mut view, Bind::new(repo, self::repository(&name(channel)), false), false, old);
        }
        for (channel, mount) in given.data {
            let old = before.channel_data(channel);
            add(&mut view, Bind::new(&mount.path, self::data(&name(channel)), mount.writable), false, old);
        }
        // Its home, Claude Code's folder in it (bound there when it is kept elsewhere) with the server's settings and
        // the place's own sessions over the shared ones, then its proposals, its own files and its inbox.
        add(&mut view, Bind::new(layout.agent_home(), &home, true), true, Some(before.agent_home()));
        let claude = layout.claude_config();
        if !claude.starts_with(layout.agent_home()) {
            let old = Some(before.claude_config()).filter(|old| !old.starts_with(before.agent_home()));
            add(&mut view, Bind::new(&claude, &config, true), false, old);
        }
        add(&mut view, Bind::new(layout.claude_settings(), config.join("settings.json"), false), false, None);
        for folder in SESSION_FOLDERS {
            add(&mut view, Bind::new(given.sessions.join(folder), config.join(folder), true), false, None);
        }
        add(&mut view, Bind::new(layout.proposals(), home.join("proposals"), true), true, Some(before.proposals()));
        add(&mut view, Bind::new(layout.agent_tmp(), home.join("tmp"), true), true, Some(before.agent_tmp()));
        let inbox = Bind::new(layout.session_inbox(given.place), home.join("inbox"), false);
        add(&mut view, inbox, true, Some(before.session_inbox(given.place)));
        // The build slot, shared by every container: its programs, and its lock.
        add(&mut view, Bind::new(layout.build_slot(), TOOLS, false), false, None);
        add(&mut view, Bind::new(layout.build_lock(), BUILD_LOCK, false), false, Some(before.build_lock()));
        // The server folders the admin lets it reach, at their own paths.
        for mount in given.mounts {
            add(&mut view, Bind::same(&mount.path, mount.writable), false, None);
        }
        if old_paths {
            view.links = links(olds, &view.binds);
        }
        view
    }

    /// The view, with the agent's memory as Polybius keeps it (see `memory::session`): `core`, a file on the server, read
    /// only where Claude Code reads its memory, and each of `hidden` (its own memory files set aside, in its folder, by
    /// name) shown empty.
    pub fn with_memory(mut self, core: &Path, hidden: &[String]) -> View {
        let file = self.config.join(crate::memory::session::FILE);
        self.binds.push(Bind::new(core, file, false));
        for name in hidden.iter().filter(|n| !n.contains('/') && !n.is_empty()) {
            self.binds.push(Bind::new("/dev/null", self.config.join(name), false));
        }
        self
    }

    /// The agent's home in the container.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Where Claude Code keeps the agent's sign-in, settings and memory in the container.
    pub fn config(&self) -> &Path {
        &self.config
    }

    /// Where the agent's inbox is in the container.
    pub fn inbox(&self) -> PathBuf {
        self.home.join("inbox")
    }

    /// Where the agent proposes a new version of the workspace's instructions, in the container.
    pub fn proposal(&self) -> PathBuf {
        self.home.join("proposals").join(super::INSTRUCTIONS)
    }

    /// What is hidden in the server folders bound: an empty folder in its place.
    pub fn masks(&self) -> &[PathBuf] {
        &self.masks
    }

    /// What is bound, in order.
    pub fn binds(&self) -> &[Bind] {
        &self.binds
    }

    /// The old paths, each with the new place it leads to.
    #[cfg(test)]
    pub fn links(&self) -> &[(PathBuf, PathBuf)] {
        &self.links
    }

    /// Bubblewrap's arguments for the view: the working folder (an empty folder of the container's own, read only
    /// once what it holds is bound in it), each bind, what is hidden, and the old paths' links.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--tmpfs".into(), WORKSPACE.into()];
        for bind in &self.binds {
            args.extend(bind.args());
        }
        args.extend(["--remount-ro".into(), WORKSPACE.into()]);
        for mask in &self.masks {
            args.extend([
                "--tmpfs".into(),
                mask.clone().into_os_string(),
                "--remount-ro".into(),
                mask.clone().into_os_string(),
            ]);
        }
        for (at, to) in &self.links {
            args.extend(["--symlink".into(), to.clone().into_os_string(), at.clone().into_os_string()]);
        }
        args
    }

    /// Where a path of the container is on the server, if the view shows it (what the deepest bind holding it is bound
    /// from; nothing in what is hidden).
    pub fn host_of(&self, path: &Path) -> Option<PathBuf> {
        if self.masks.iter().any(|mask| path.starts_with(mask)) {
            return None;
        }
        let bind =
            self.binds.iter().filter(|b| path.starts_with(&b.container)).max_by_key(|b| b.container.components().count())?;
        Some(joined(&bind.host, path.strip_prefix(&bind.container).ok()?))
    }

    /// Where the container shows a path of the server, if it shows it at all (not covered by another bind).
    pub fn shown(&self, path: &Path) -> Option<PathBuf> {
        let bind = self.binds.iter().filter(|b| path.starts_with(&b.host)).max_by_key(|b| b.host.components().count())?;
        let shown = joined(&bind.container, path.strip_prefix(&bind.host).ok()?);
        (self.host_of(&shown).as_deref() == Some(path)).then_some(shown)
    }

    /// The agent's own folders, where it may attach files from (see `agent_tools`), each as the container shows it and
    /// where it is on the server, its Claude Code settings and sign-in aside; the old paths lead to the new ones.
    pub fn folders(&self, layout: &Layout) -> Folders {
        let places = self.own.iter().filter_map(|shown| Some((shown.clone(), self.host_of(shown)?))).collect();
        Folders::new(Path::new(WORKSPACE), layout.root(), &self.home, places, vec![self.config.clone()])
            .with_aliases(self.links.clone())
    }
}

/// `rest` in `folder` (the folder itself when `rest` is empty, without a slash after it).
fn joined(folder: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { folder.to_owned() } else { folder.join(rest) }
}

/// The old paths' links, from each old path and the new place it leads to: none where the new is the old, nor in or
/// over a folder bound (it would be made there, on the server's disk, or hide it), nor in another link.
fn links(mut olds: Vec<(PathBuf, PathBuf)>, binds: &[Bind]) -> Vec<(PathBuf, PathBuf)> {
    olds.retain(|(old, new)| old != new && old.is_absolute() && !binds.iter().any(|b| overlap(old, &b.container)));
    olds.sort();
    olds.dedup_by(|later, kept| later.0 == kept.0);
    let mut kept: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (old, new) in olds {
        if !kept.iter().any(|(outer, _)| old.starts_with(outer)) {
            kept.push((old, new));
        }
    }
    kept
}

/// The folders a server chore in the agent's folder needs (see `work::in_folder`), each at its own path: the agent's
/// folder, written to, and the copies `dir` is among (see `Layout::chore_folders`); `repo` (a channel's repository)
/// read only, if given. The paths the server uses are its own, so nothing is moved here.
pub(super) fn chores(layout: &Layout, dir: &Path, repo: Option<&Path>) -> Vec<Bind> {
    let mut binds: Vec<Bind> = layout.chore_folders(dir).into_iter().map(|folder| Bind::same(folder, true)).collect();
    if let Some(repo) = repo {
        binds.push(Bind::same(repo, false));
    }
    binds
}

/// What Claude Code needs to sign the agent `agent` in or out (see `work::claude_with_folder`): its home, Claude Code's
/// folder (bound in it when it is kept elsewhere) and the server's settings over its own; with its home and that folder
/// in the container.
pub(super) fn signing_in(layout: &Layout, agent: &str) -> (Vec<Bind>, PathBuf, PathBuf) {
    let home = home(layout, agent);
    let config = config(layout, &home);
    let mut binds = vec![Bind::new(layout.agent_home(), &home, true)];
    let claude = layout.claude_config();
    if !claude.starts_with(layout.agent_home()) {
        binds.push(Bind::new(claude, &config, true));
    }
    binds.push(Bind::new(layout.claude_settings(), config.join("settings.json"), false));
    (binds, home, config)
}

/// The beginnings a path the agent names is shown without, in the steps people see: its working folder's, and the
/// copies' and the data folder's it was shown before.
fn shown_from(layout: &Layout) -> [String; 3] {
    let before = Layout::legacy(layout.shown_before());
    let folder = |path: &Path| format!("{}/", path.to_string_lossy().trim_end_matches('/'));
    [format!("{WORKSPACE}/"), folder(&before.copies()), folder(before.root())]
}

/// A path the agent names, as people read it in its steps: from its working folder (`polybius/crates/…`).
pub fn short_path(path: &str, layout: &Layout) -> String {
    shown_from(layout).iter().find_map(|from| path.strip_prefix(from.as_str())).unwrap_or(path).to_owned()
}

/// A command the agent runs, as people read it in its steps: its paths from its working folder.
pub fn short_command(command: &str, layout: &Layout) -> String {
    shown_from(layout).iter().fold(command.to_owned(), |text, from| text.replace(from.as_str(), ""))
}

/// The folder Claude Code keeps the sessions of a working folder in, in its `projects`: the folder's path, each
/// character but a letter or a digit made `-`.
fn project_folder(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Whether `path` is a real folder (not a link, nor a file).
fn folder_at(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Moves the sessions Claude Code kept in `projects` for the working folder `from` to those of `to` (the folders
/// named after them): the whole folder, or what of it is not there yet (the rest left where it was). The old name then
/// leads to the new, for an earlier version should an update be rolled back. Nothing is followed through a link.
/// Whether anything was moved.
fn move_sessions(projects: &Path, from: &str, to: &str) -> std::io::Result<bool> {
    let (old, new) = (projects.join(from), projects.join(to));
    if !folder_at(&old) {
        return Ok(false);
    }
    match std::fs::symlink_metadata(&new) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::rename(&old, &new)?,
        Ok(meta) if meta.is_dir() => {
            let mut moved = false;
            for entry in std::fs::read_dir(&old)?.flatten() {
                let target = new.join(entry.file_name());
                if std::fs::symlink_metadata(&target).is_err() {
                    std::fs::rename(entry.path(), target)?;
                    moved = true;
                }
            }
            if std::fs::remove_dir(&old).is_err() {
                return Ok(moved);
            }
        }
        // (Something else in the new one's place is the agent's: left as it is.)
        _ => return Ok(false),
    }
    std::os::unix::fs::symlink(to, &old)?;
    Ok(true)
}

/// Moves what the agent's home kept in its `tmp` into its own files' folder (`Layout::agent_tmp`), which the view
/// shows over it: each entry under its name, or as `<name>.home` (`.home-2`…) beside one named alike. Nothing is
/// followed through a link; the emptied folder stays, as the place it is shown over.
fn move_home_tmp(layout: &Layout) -> std::io::Result<usize> {
    let from = layout.agent_home().join("tmp");
    let to = layout.agent_tmp();
    // (In the new layout its own files are its home's `tmp`: nothing to move.)
    if !folder_at(&from) || from == to {
        return Ok(0);
    }
    super::real_folders(layout.root(), &to).map_err(std::io::Error::other)?;
    let mut moved = 0;
    for entry in std::fs::read_dir(&from)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let free = |candidate: &str| std::fs::symlink_metadata(to.join(candidate)).is_err();
        let Some(target) = std::iter::once(name.clone())
            .chain(std::iter::once(format!("{name}.home")))
            .chain((2..100).map(|n| format!("{name}.home-{n}")))
            .find(|candidate| free(candidate))
        else {
            continue;
        };
        std::fs::rename(entry.path(), to.join(target))?;
        moved += 1;
    }
    Ok(moved)
}

/// Brings what the agent kept from before the view to where the view shows it, at the server's start (nothing of the
/// agent runs then): each place's Claude Code sessions (and the shared ones), kept by the folder Claude Code worked in,
/// go to `/workspace`'s, so its conversations go on; what its home kept in `tmp`, which its own files' folder is now
/// shown over, goes into that folder; the shared inbox earlier versions gave it is emptied. Idempotent: what is moved
/// already stays. Whether the agent worked before (it had sessions kept by the old folder): then it is told once where
/// things are now.
pub fn settle(layout: &Layout) -> bool {
    let (from, to) = (project_folder(layout.shown_before()), project_folder(Path::new(WORKSPACE)));
    let mut places: Vec<PathBuf> = std::fs::read_dir(layout.sessions())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| folder_at(path))
        .collect();
    places.push(layout.claude_config());
    let mut moved = false;
    for place in places {
        let projects = place.join("projects");
        if !folder_at(&projects) {
            continue;
        }
        match move_sessions(&projects, &from, &to) {
            Ok(done) => moved |= done,
            Err(e) => tracing::warn!("The agent's sessions in {} could not be moved to its new view: {e}", projects.display()),
        }
    }
    // (The shared inbox earlier versions gave it in its folder is no longer shown: nothing of what it held stays.)
    if let Err(problem) = crate::inbox::empty(layout) {
        tracing::warn!("{problem}");
    }
    match move_home_tmp(layout) {
        Ok(0) => {}
        Ok(n) => tracing::info!("{n} of the agent's files in its home's tmp moved to {}", layout.agent_tmp().display()),
        Err(e) => tracing::warn!("The agent's files in its home's tmp could not all be moved: {e}"),
    }
    moved
}

/// Notes at the server's start, once, whether the agent is to be told where things are now: when it worked before the
/// view (`worked`), it is; a new workspace's never saw the old paths.
pub async fn settle_notice(db: &crate::db::Db, worked: bool) {
    if crate::db::setting(db, NOTICE_SETTING).await.ok().flatten().is_none() {
        let noted = if worked { "due" } else { "none" };
        if let Err(e) = crate::db::set_setting(db, NOTICE_SETTING, Some(noted)).await {
            tracing::warn!("Could not note whether the agent is to be told of its new view: {e:?}");
        }
    }
}

/// Whether the paths the agent's container showed before still lead to their new places: until `OLD_PATHS_UNTIL`, for
/// an agent that worked before the view.
pub async fn old_paths(state: &AppState) -> bool {
    // (Only the workspace's first agent ever saw them: `state` is the workspace as the agent works in it.)
    if state.layout.other_agent().is_some() {
        return false;
    }
    let noted = crate::db::setting(&state.db, NOTICE_SETTING).await.ok().flatten();
    old_paths_at(noted.as_deref(), crate::db::now())
}

/// `old_paths`, with what the start noted (`noted`, see `settle_notice`) at `now`.
fn old_paths_at(noted: Option<&str>, now: i64) -> bool {
    now < OLD_PATHS_UNTIL && matches!(noted, Some("due" | "told"))
}

/// What the agent `agent` (its username) is told once, at the beginning of its first piece of work in the view, if it
/// worked before it (and the old paths still lead to the new ones): where things are now.
pub async fn notice(state: &AppState, agent: &str) -> Option<String> {
    if state.layout.other_agent().is_some() {
        return None;
    }
    let due = crate::db::setting(&state.db, NOTICE_SETTING).await.ok().flatten();
    (due.as_deref() == Some("due") && crate::db::now() < OLD_PATHS_UNTIL).then(|| notice_text(&state.layout, agent))
}

/// The agent was told where things are now (if it was to be): it is not told again.
pub async fn noticed(state: &AppState) {
    if state.layout.other_agent().is_some() {
        return;
    }
    let due = crate::db::setting(&state.db, NOTICE_SETTING).await.ok().flatten();
    if due.as_deref() == Some("due")
        && let Err(e) = crate::db::set_setting(&state.db, NOTICE_SETTING, Some("told")).await
    {
        tracing::warn!("Could not note that the agent was told of its new view: {e:?}");
    }
}

/// The words of `notice`.
fn notice_text(layout: &Layout, agent: &str) -> String {
    let before = Layout::legacy(layout.shown_before());
    let (home, root) = (self::home(layout, agent), before.root());
    let config = config(layout, &home);
    let repositories = before.repositories();
    let data = before.channels();
    format!(
        "Polybius has changed what your container shows (you are told this once): no longer the paths where the server \
         keeps things, but a view of its own, the same wherever they are kept.\n\
         - {WORKSPACE}: your working folder (was {root}), with the workspace's {instructions}, read only.\n\
         - {WORKSPACE}/<copy>: your copy of each channel's repository (was {copies}/<copy>); beside it <copy>.git, its \
         repository, read only (was {repositories}/<number>.git), and <copy>.data, the channel's data folder (was \
         {data}/<slug>/data).\n\
         - {home}: your home (was {old_home}), your memory in {memory}; in it proposals and tmp (were {proposals} and \
         {tmp}), and inbox, the files you are given, read only.\n\
         Until {OLD_PATHS_UNTIL_DAY}, the old paths still lead to the same places; then no longer. Update the paths in \
         your memory now, and in each git worktree you keep, run `git worktree repair` from its new place, so its links \
         follow.",
        instructions = super::INSTRUCTIONS,
        root = root.display(),
        copies = before.copies().display(),
        repositories = repositories.display(),
        data = data.display(),
        home = home.display(),
        old_home = before.agent_home().display(),
        memory = config.join("CLAUDE.md").display(),
        proposals = before.proposals().display(),
        tmp = before.agent_tmp().display(),
    )
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{ChannelKind, Repository, RepositoryKind};

    use super::*;

    fn channel(id: i64, slug: &str) -> Channel {
        let mut channel: Channel = serde_json::from_value(serde_json::json!({
            "id": id, "kind": "channel", "name": slug, "topic": "", "created_by": 1, "created_at": 0, "members": [],
        }))
        .unwrap();
        channel.kind = ChannelKind::Channel;
        channel.repository = Some(Repository { kind: RepositoryKind::Hosted, name: slug.into(), remote: None });
        channel
    }

    fn copy_of(channel: Channel, path: PathBuf, repo: PathBuf, writable: bool) -> Copy {
        Copy {
            name: name(&channel),
            channel,
            repo,
            path,
            main: "dev".into(),
            base: String::new(),
            writable,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: false,
            place: None,
            own: None,
        }
    }

    /// A view in the workspace at `/srv/space`: the copies of #engine (written to) and #design (read only), the
    /// archived #old's repository, #engine's data folder, a server folder of the admin's with the backups hidden in it;
    /// with the old paths' links or not.
    fn sample(resident: bool, old_paths: bool) -> (Layout, View) {
        let data = PathBuf::from("/srv/space");
        let layout = Layout::legacy(&data);
        let place = (4, Some(9));
        let (engine, design) = (channel(7, "engine"), channel(8, "design"));
        let own = if resident { layout.session_copies_of(place).join("engine") } else { layout.copy("engine") };
        let copies = [
            copy_of(engine.clone(), own, layout.repository(7, "engine"), true),
            copy_of(design, layout.copy("design"), layout.repository(8, "design"), false),
        ];
        let archived = [(channel(9, "old"), layout.repository(9, "old"))];
        let data_folders = [(engine, Mount { path: data.join("channels/engine/data"), writable: true, only_for: None })];
        let mounts = [Mount { path: "/srv/runs".into(), writable: true, only_for: None }];
        let masks = [PathBuf::from("/srv/runs/backups")];
        let sessions = layout.session(place);
        let given = Given {
            layout: &layout,
            agent: "claude",
            copies: &copies,
            archived: &archived,
            data: &data_folders,
            mounts: &mounts,
            masks: &masks,
            sessions: &sessions,
            place,
            resident,
        };
        let view = View::of(&given, old_paths);
        (layout, view)
    }

    #[test]
    fn the_container_shows_a_view_of_its_own() {
        let (layout, view) = sample(false, true);
        let at = |path: &str| PathBuf::from("/srv/space").join(path);
        let bound: Vec<(PathBuf, PathBuf, bool)> =
            view.binds().iter().map(|b| (b.host.clone(), b.container.clone(), b.rw)).collect();
        let expected: Vec<(PathBuf, PathBuf, bool)> = [
            (at("agent/work/engine"), "/workspace/engine", true),
            (at("repositories/7.git"), "/workspace/engine.git", false),
            (at("agent/work/design"), "/workspace/design", false),
            (at("repositories/8.git"), "/workspace/design.git", false),
            (at("repositories/9.git"), "/workspace/old.git", false),
            (at("channels/engine/data"), "/workspace/engine.data", true),
            (at("agent/home"), "/home/claude", true),
            (at(".agent-settings.json"), "/home/claude/.claude/settings.json", false),
        ]
        .into_iter()
        .map(|(host, container, rw)| (host, PathBuf::from(container), rw))
        .collect();
        // (The workspace's AGENTS.md is bound only when there is one: none here.)
        assert_eq!(bound[..expected.len()], expected[..]);
        for folder in SESSION_FOLDERS {
            let session = (at("agent-sessions/4-9").join(folder), PathBuf::from("/home/claude/.claude").join(folder), true);
            assert!(bound.contains(&session), "{folder}");
        }
        let rest = [
            (at("agent/proposals"), "/home/claude/proposals", true),
            (at("agent/tmp"), "/home/claude/tmp", true),
            (at("agent-inbox/4-9"), "/home/claude/inbox", false),
            (at("agent-tools"), "/opt/polybius/bin", false),
            (at("agent-locks/build.lock"), "/run/polybius/build.lock", false),
            (PathBuf::from("/srv/runs"), "/srv/runs", true),
        ]
        .map(|(host, container, rw)| (host, PathBuf::from(container), rw));
        assert_eq!(bound[bound.len() - rest.len()..], rest[..]);
        assert_eq!((view.home(), view.config()), (Path::new("/home/claude"), Path::new("/home/claude/.claude")));
        assert_eq!(view.inbox(), PathBuf::from("/home/claude/inbox"));
        assert_eq!(view.proposal(), PathBuf::from("/home/claude/proposals/AGENTS.md"));

        // Both ways: a path of the container is found on the server, and back.
        for (shown, host) in [
            ("/workspace/engine", at("agent/work/engine")),
            ("/home/claude", at("agent/home")),
            ("/workspace/engine/src/main.rs", at("agent/work/engine/src/main.rs")),
            ("/workspace/design.git/HEAD", at("repositories/8.git/HEAD")),
            ("/workspace/engine.data/runs/1.log", at("channels/engine/data/runs/1.log")),
            ("/home/claude/notes.md", at("agent/home/notes.md")),
            ("/home/claude/.claude/CLAUDE.md", at("agent/home/.claude/CLAUDE.md")),
            ("/home/claude/.claude/projects/-workspace/a.jsonl", at("agent-sessions/4-9/projects/-workspace/a.jsonl")),
            ("/home/claude/tmp/plot.png", at("agent/tmp/plot.png")),
            ("/home/claude/inbox/3/a.png", at("agent-inbox/4-9/3/a.png")),
            ("/run/polybius/build.lock", at("agent-locks/build.lock")),
            ("/srv/runs/1/out.txt", PathBuf::from("/srv/runs/1/out.txt")),
        ] {
            assert_eq!(view.host_of(Path::new(shown)), Some(host.clone()), "{shown}");
            assert_eq!(view.shown(&host), Some(PathBuf::from(shown)), "{shown}");
        }
        // Nothing else: not the server's other paths, nor what is hidden, nor what another bind covers.
        for shown in ["/etc/passwd", "/workspace", "/workspace/other", "/srv/runs/backups/polybius.db", "/home/ops"] {
            assert_eq!(view.host_of(Path::new(shown)), None, "{shown}");
        }
        for host in [at("polybius.db"), at("agent/home/tmp/old.png"), at("agent/work/other"), at("agent/inbox/3/a.png")] {
            assert_eq!(view.shown(&host), None, "{}", host.display());
        }
        let _ = layout;
    }

    #[test]
    fn on_polybiuss_memory_the_core_is_read_where_claude_code_reads_its_memory() {
        let (_, view) = sample(false, true);
        let at = |path: &str| PathBuf::from("/srv/space").join(path);
        let core = at("agent-sessions/4-9/memory-core.md");
        let view = view.with_memory(&core, &["CLAUDE.md.before-memory".to_owned(), "../escape".to_owned()]);
        let bound: Vec<(PathBuf, PathBuf, bool)> =
            view.binds().iter().map(|b| (b.host.clone(), b.container.clone(), b.rw)).collect();
        // Last, over the agent's home: the core read only, its old file shown empty (and nothing outside its folder).
        let last = [
            (core.clone(), PathBuf::from("/home/claude/.claude/CLAUDE.md"), false),
            (PathBuf::from("/dev/null"), PathBuf::from("/home/claude/.claude/CLAUDE.md.before-memory"), false),
        ];
        assert_eq!(bound[bound.len() - 2..], last[..]);
        assert_eq!(view.host_of(Path::new("/home/claude/.claude/CLAUDE.md")), Some(core));
        let args: Vec<String> = view.args().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let home = args.iter().position(|a| a == "/home/claude").unwrap();
        let file = args.iter().position(|a| a == "/home/claude/.claude/CLAUDE.md").unwrap();
        assert!(home < file, "the core is bound over the home, after it");
    }

    #[test]
    fn a_resident_session_has_its_own_copy_where_the_shared_one_is_shown() {
        let (_, view) = sample(true, true);
        let at = |path: &str| PathBuf::from("/srv/space").join(path);
        let own = Bind::new(at("agent-sessions-work/4-9/engine"), "/workspace/engine", true);
        let cache = Bind::new(at("agent-targets/engine"), "/workspace/engine/target", true);
        let position = |bind: &Bind| view.binds().iter().position(|b| b == bind);
        assert!(position(&own).unwrap() < position(&cache).unwrap(), "{:?}", view.binds());
        assert_eq!(view.host_of(Path::new("/workspace/engine/target/debug/x")), Some(at("agent-targets/engine/debug/x")));
        assert_eq!(view.host_of(Path::new("/workspace/engine/a.rs")), Some(at("agent-sessions-work/4-9/engine/a.rs")));
        // (The copy it may only read stays the shared one.)
        assert_eq!(view.host_of(Path::new("/workspace/design/b.md")), Some(at("agent/work/design/b.md")));
    }

    #[test]
    fn the_old_paths_lead_to_the_new_ones_for_thirty_days() {
        let (_, view) = sample(true, true);
        let link = |old: &str, new: &str| (PathBuf::from("/srv/space").join(old), PathBuf::from(new));
        let expected = vec![
            link("agent/home", "/home/claude"),
            link("agent/proposals", "/home/claude/proposals"),
            link("agent/tmp", "/home/claude/tmp"),
            link("agent/work/design", "/workspace/design"),
            link("agent/work/engine", "/workspace/engine"),
            link("agent-inbox/4-9", "/home/claude/inbox"),
            link("agent-locks/build.lock", "/run/polybius/build.lock"),
            link("channels/engine/data", "/workspace/engine.data"),
            link("repositories/7.git", "/workspace/engine.git"),
            link("repositories/8.git", "/workspace/design.git"),
            link("repositories/9.git", "/workspace/old.git"),
        ];
        assert_eq!(view.links(), &expected[..]);
        let args: Vec<String> = view.args().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..2], ["--tmpfs", "/workspace"]);
        let remount = args.windows(2).position(|w| w == ["--remount-ro", "/workspace"]).unwrap();
        let last_bind = args.iter().rposition(|a| a == "--bind" || a == "--ro-bind").unwrap();
        assert!(last_bind < remount, "the working folder is made read only once all is bound");
        assert!(args.windows(4).any(|w| w == ["--tmpfs", "/srv/runs/backups", "--remount-ro", "/srv/runs/backups"]));
        assert!(args.windows(3).any(|w| w == ["--symlink", "/home/claude", "/srv/space/agent/home"]), "{args:?}");
        assert_eq!(args.iter().filter(|a| *a == "--symlink").count(), expected.len());
        // After that day, none; nor ever for an agent that never saw them (a new workspace's).
        let (_, later) = sample(true, false);
        assert!(later.links().is_empty());
        assert!(!later.args().iter().any(|a| a == "--symlink"));
        assert!(old_paths_at(Some("due"), 0) && old_paths_at(Some("told"), OLD_PATHS_UNTIL - 1));
        assert!(!old_paths_at(Some("told"), OLD_PATHS_UNTIL) && !old_paths_at(Some("none"), 0) && !old_paths_at(None, 0));
        // None where the new is the old, nor in or over what is bound, nor in another link.
        let binds = [Bind::new("/srv/x", "/srv/space/agent/home/x", true)];
        let olds = vec![
            (PathBuf::from("/a"), PathBuf::from("/a")),
            (PathBuf::from("/srv/space/agent/home"), PathBuf::from("/home/claude")),
            (PathBuf::from("/b"), PathBuf::from("/workspace/b")),
            (PathBuf::from("/b/c"), PathBuf::from("/workspace/c")),
        ];
        assert_eq!(links(olds, &binds), [(PathBuf::from("/b"), PathBuf::from("/workspace/b"))]);
    }

    #[test]
    fn only_the_agents_own_files_are_attached_by_their_paths_in_the_view() {
        let root = std::env::temp_dir().join(format!("polybius-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::legacy(&root);
        let place = (4, None);
        let engine = channel(7, "engine");
        let copies = [copy_of(engine, layout.copy("engine"), layout.repository(7, "engine"), true)];
        for folder in
            [layout.copy("engine"), layout.agent_home().join(".claude"), layout.agent_tmp(), layout.session_inbox(place)]
        {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(layout.copy("engine").join("a.md"), "a").unwrap();
        std::fs::write(layout.agent_home().join("plot.png"), "png").unwrap();
        std::fs::write(layout.agent_tmp().join("out.txt"), "out").unwrap();
        std::fs::write(layout.session_inbox(place).join("pic.jpg"), "jpg").unwrap();
        std::fs::write(layout.agent_home().join(".claude/.credentials.json"), "{}").unwrap();
        let sessions = layout.session(place);
        let given = Given {
            layout: &layout,
            agent: "claude",
            copies: &copies,
            archived: &[],
            data: &[],
            mounts: &[],
            masks: &[],
            sessions: &sessions,
            place,
            resident: false,
        };
        let folders = View::of(&given, true).folders(&layout);
        let found = |given: &str| folders.attachable(given);
        assert_eq!(found("/workspace/engine/a.md"), Ok(layout.copy("engine").join("a.md")));
        assert_eq!(found("engine/a.md"), Ok(layout.copy("engine").join("a.md")), "from the working folder");
        assert_eq!(found("~/plot.png"), Ok(layout.agent_home().join("plot.png")));
        assert_eq!(found("/home/claude/tmp/out.txt"), Ok(layout.agent_tmp().join("out.txt")));
        assert_eq!(found("/home/claude/inbox/pic.jpg"), Ok(layout.session_inbox(place).join("pic.jpg")));
        // By its old path too, for a while.
        let old = layout.agent_tmp().join("out.txt").to_string_lossy().into_owned();
        assert_eq!(found(&old), Ok(layout.agent_tmp().join("out.txt")));
        // Never outside the agent's own folders, nor its sign-in, nor through `..`.
        for refused in [
            "/etc/hostname",
            "/workspace/engine.git/HEAD",
            "/workspace/other/a.md",
            "/home/claude/.claude/.credentials.json",
            "~/../../etc/passwd",
            root.join("polybius.db").to_str().unwrap(),
        ] {
            assert!(found(refused).is_err(), "{refused}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn polybius_s_own_keys_are_never_in_a_container() {
        let outside = |layout: &Layout, binds: &[Bind]| {
            let keys = layout.keys();
            for bind in binds {
                assert!(!bind.host.starts_with(&keys) && !keys.starts_with(&bind.host), "{}", bind.host.display());
            }
        };
        for (resident, old_paths) in [(false, true), (true, true), (false, false)] {
            let (layout, view) = sample(resident, old_paths);
            outside(&layout, view.binds());
            assert_eq!(view.shown(&layout.signing_keys().join("3")), None);
            assert_eq!(view.shown(&layout.push_key()), None);
        }
        let layout = Layout::legacy("/srv/space");
        outside(&layout, &chores(&layout, &layout.copy("engine"), Some(&layout.repository(7, "engine"))));
        outside(&layout, &chores(&layout, &layout.session_copies_of((4, Some(9))).join("engine"), None));
        outside(&layout, &signing_in(&layout, "claude").0);
    }

    #[test]
    fn the_home_and_the_reserved_paths() {
        let root = Path::new("/home/ops/space");
        let server = Some(Path::new("/home/ops"));
        assert_eq!(home_with(root, server, "claude"), PathBuf::from("/home/claude"));
        // A name that leads to the server's home or the workspace, or names no folder of its own: a plain one.
        for odd in ["ops", "..", ".hidden", "", "a/b", "Claude"] {
            assert_eq!(home_with(root, server, odd), PathBuf::from("/home/agent"), "{odd:?}");
        }
        assert_eq!(home_with(Path::new("/home/agent/space"), server, "ops"), PathBuf::from("/home/polybius-agent"));
        let layout = Layout::legacy("/srv/space");
        let reserved = reserved(&layout, "claude");
        for path in ["/workspace", "/opt/polybius", "/run/polybius", "/opt/node", "/opt/cargo"] {
            assert!(reserved.contains(&PathBuf::from(path)), "{path}");
        }
        assert!(reserved.iter().any(|r| r.starts_with("/home/")), "its home: {reserved:?}");
        // Claude Code's folder kept in the home: where it is there.
        assert_eq!(config(&layout, Path::new("/home/claude")), PathBuf::from("/home/claude/.claude"));
    }

    #[test]
    fn steps_show_paths_from_the_working_folder() {
        let layout = Layout::legacy("/srv/space");
        assert_eq!(short_path("/workspace/engine/src/a.rs", &layout), "engine/src/a.rs");
        assert_eq!(short_path("/srv/space/agent/work/engine/a.rs", &layout), "engine/a.rs");
        assert_eq!(short_path("/srv/space/AGENTS.md", &layout), "AGENTS.md");
        assert_eq!(short_path("/home/claude/tmp/x", &layout), "/home/claude/tmp/x");
        assert_eq!(short_command("ls /workspace/engine /srv/space/agent/work/design", &layout), "ls engine design");
    }

    #[test]
    fn sessions_are_moved_once_to_the_new_working_folder() {
        let root = std::env::temp_dir().join(format!("polybius-settle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let layout = Layout::legacy(&root);
        let old = project_folder(&root);
        assert!(old.starts_with('-') && !old.contains('/'));
        assert_eq!(project_folder(Path::new("/workspace")), "-workspace");
        // One place with a session from before, one with sessions both before and after, one with none.
        let (first, second, third) = (layout.session((1, None)), layout.session((2, Some(5))), layout.session((3, None)));
        std::fs::create_dir_all(first.join("projects").join(&old).join("s1")).unwrap();
        std::fs::write(first.join("projects").join(&old).join("s1.jsonl"), "one").unwrap();
        std::fs::create_dir_all(second.join("projects").join(&old)).unwrap();
        std::fs::create_dir_all(second.join("projects/-workspace")).unwrap();
        std::fs::write(second.join("projects").join(&old).join("s2.jsonl"), "old").unwrap();
        std::fs::write(second.join("projects").join(&old).join("s3.jsonl"), "kept").unwrap();
        std::fs::write(second.join("projects/-workspace/s2.jsonl"), "new").unwrap();
        std::fs::create_dir_all(third.join("projects")).unwrap();
        // What the agent's home kept in tmp: into its own files' folder, beside what is named alike there.
        std::fs::create_dir_all(layout.agent_home().join("tmp/module")).unwrap();
        std::fs::write(layout.agent_home().join("tmp/plot.png"), "home").unwrap();
        std::fs::create_dir_all(layout.agent_tmp()).unwrap();
        std::fs::write(layout.agent_tmp().join("plot.png"), "tmp").unwrap();

        assert!(settle(&layout));
        let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(first.join("projects/-workspace/s1.jsonl")), "one");
        assert!(first.join("projects/-workspace/s1").is_dir());
        // The old name leads to the new one, for an earlier version.
        assert_eq!(std::fs::read_link(first.join("projects").join(&old)).unwrap(), PathBuf::from("-workspace"));
        // What was there already stays; what was not comes; what could not come stays where it was.
        assert_eq!(read(second.join("projects/-workspace/s2.jsonl")), "new");
        assert_eq!(read(second.join("projects/-workspace/s3.jsonl")), "kept");
        assert_eq!(read(second.join("projects").join(&old).join("s2.jsonl")), "old");
        assert!(!third.join("projects/-workspace").exists());
        assert_eq!(read(layout.agent_tmp().join("plot.png")), "tmp");
        assert_eq!(read(layout.agent_tmp().join("plot.png.home")), "home");
        assert!(layout.agent_tmp().join("module").is_dir());
        assert_eq!(std::fs::read_dir(layout.agent_home().join("tmp")).unwrap().count(), 0);

        // Once only: again, nothing more moves, and nothing is lost.
        assert!(!settle(&layout));
        assert_eq!(read(first.join("projects/-workspace/s1.jsonl")), "one");
        assert_eq!(read(second.join("projects").join(&old).join("s2.jsonl")), "old");
        // A link the agent left in the old one's place is never followed.
        std::fs::remove_file(first.join("projects").join(&old)).unwrap();
        std::os::unix::fs::symlink(&root, first.join("projects").join(&old)).unwrap();
        assert!(!settle(&layout));
        assert_eq!(read(first.join("projects/-workspace/s1.jsonl")), "one");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn an_agent_that_worked_before_is_told_once_where_things_are_now() {
        let (state, data, users) = crate::agent_tools::tests::workspace("view-notice").await;
        let agent = users[3].username.clone();
        // (Until that day only.)
        let live = crate::db::now() < OLD_PATHS_UNTIL;
        // A new workspace's agent never saw the old paths: it is told nothing, and gets no link; the first start's
        // note stays.
        settle_notice(&state.db, false).await;
        assert!(notice(&state, &agent).await.is_none() && !old_paths(&state).await);
        settle_notice(&state.db, true).await;
        assert!(notice(&state, &agent).await.is_none());
        // One that worked before is told once; the old paths lead on all the same.
        crate::db::set_setting(&state.db, NOTICE_SETTING, None).await.unwrap();
        settle_notice(&state.db, true).await;
        let told = notice(&state, &agent).await;
        assert_eq!(told.is_some(), live);
        assert!(told.is_none_or(|told| told.starts_with("Polybius has changed what your container shows")));
        noticed(&state).await;
        assert!(notice(&state, &agent).await.is_none());
        assert_eq!(old_paths(&state).await, live);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_notice_says_where_things_are_now() {
        let layout = Layout::legacy("/srv/space");
        let told = notice_text(&layout, "claude");
        for said in [
            "- /workspace: your working folder (was /srv/space), with the workspace's AGENTS.md, read only.",
            "(was /srv/space/agent/work/<copy>)",
            "(was /srv/space/repositories/<number>.git)",
            "(was /srv/space/channels/<slug>/data)",
            "- /home/claude: your home (was /srv/space/agent/home), your memory in /home/claude/.claude/CLAUDE.md",
            "(were /srv/space/agent/proposals and /srv/space/agent/tmp)",
            "Until 2026-12-16",
            "`git worktree repair`",
        ] {
            assert!(told.contains(said), "{said}\n{told}");
        }
    }
}
