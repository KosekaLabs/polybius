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

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use polybius_protocol::Channel;

use super::Copy;
use crate::harness::claude_code::SESSION_FOLDERS;
use crate::{agent_access::Mount, agent_tools::Folders, layout::Layout};

/// The agent's working folder in its container.
pub const WORKSPACE: &str = "/workspace";
/// The build slot's programs in a container (`Layout::build_slot` on the server).
pub const TOOLS: &str = "/opt/polybius/bin";
/// The build slot's lock in a container (`Layout::build_lock` on the server).
pub const BUILD_LOCK: &str = "/run/polybius/build.lock";
/// Where every container has what is the view's own, besides the agent's home: its working folder, the build slot and
/// Polybius's program and sockets (see `approvals::RELAY_IN_CONTAINER`), Node and the Rust tools.
const RESERVED: [&str; 5] = [WORKSPACE, "/opt/polybius", "/run/polybius", "/opt/node", "/opt/cargo"];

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

/// The name a channel's copy has, in the view and among the copies on disk: its repository's name, or its identifier. (A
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
    /// Its own Claude Code sessions: the agent's one session's.
    pub sessions: &'a Path,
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
    /// The agent's own folders there, where it may attach files from: its copies (with their build caches), its home,
    /// its proposals, its own files and its inbox.
    own: Vec<PathBuf>,
    /// The channels' data folders there, read only or not: files in them are read (an audio file transcribed), never
    /// attached.
    readable: Vec<PathBuf>,
}

impl View {
    /// The view of a piece of work given `given`.
    pub(super) fn of(given: &Given<'_>) -> View {
        let layout = given.layout;
        let home = home(layout, given.agent);
        let config = config(layout, &home);
        let mut view = View {
            home: home.clone(),
            config: config.clone(),
            binds: Vec::new(),
            masks: given.masks.to_vec(),
            own: Vec::new(),
            readable: Vec::new(),
        };
        // Each bound, with whether it is its own (attachable).
        let add = |view: &mut View, bind: Bind, own: bool| {
            if own {
                view.own.push(bind.container.clone());
            }
            view.binds.push(bind);
        };
        // The working folder: the workspace's instructions, and each channel's copy, repository and data folder.
        let instructions = layout.instructions();
        if instructions.is_file() {
            let shown = Path::new(WORKSPACE).join(super::INSTRUCTIONS);
            add(&mut view, Bind::new(instructions, shown, false), false);
        }
        for copy in given.copies {
            let shown = self::copy(&copy.name);
            if copy.writable {
                // (Its session's own copy, with the build cache its processes share for it.)
                add(&mut view, Bind::new(&copy.path, &shown, true), true);
                let cache = layout.cache_of(&copy.channel);
                add(&mut view, Bind::new(cache, shown.join("target"), true), true);
            } else {
                add(&mut view, Bind::new(&copy.path, &shown, copy.writable), true);
            }
            add(&mut view, Bind::new(&copy.repo, self::repository(&copy.name), false), false);
        }
        for (channel, repo) in given.archived {
            add(&mut view, Bind::new(repo, self::repository(&name(channel)), false), false);
        }
        for (channel, mount) in given.data {
            let shown = self::data(&name(channel));
            view.readable.push(shown.clone());
            add(&mut view, Bind::new(&mount.path, shown, mount.writable), false);
        }
        // Its home, Claude Code's folder in it (bound there when it is kept elsewhere) with the server's settings and
        // the place's own sessions over the shared ones, then its proposals, its own files and its inbox.
        add(&mut view, Bind::new(layout.agent_home(), &home, true), true);
        let claude = layout.claude_config();
        if !claude.starts_with(layout.agent_home()) {
            add(&mut view, Bind::new(&claude, &config, true), false);
        }
        add(&mut view, Bind::new(layout.claude_settings(), config.join("settings.json"), false), false);
        for folder in SESSION_FOLDERS {
            add(&mut view, Bind::new(given.sessions.join(folder), config.join(folder), true), false);
        }
        add(&mut view, Bind::new(layout.proposals(), home.join("proposals"), true), true);
        add(&mut view, Bind::new(layout.agent_tmp(), home.join("tmp"), true), true);
        add(&mut view, Bind::new(layout.agent_inbox(), home.join("inbox"), false), true);
        // The build slot, shared by every container: its programs, and its lock.
        add(&mut view, Bind::new(layout.build_slot(), TOOLS, false), false);
        add(&mut view, Bind::new(layout.build_lock(), BUILD_LOCK, false), false);
        // The server folders the admin lets it reach, at their own paths.
        for mount in given.mounts {
            add(&mut view, Bind::same(&mount.path, mount.writable), false);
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

    /// Where the agent proposes a new version of the workspace's instructions, in the container.
    pub fn proposal(&self) -> PathBuf {
        self.proposals().join(super::INSTRUCTIONS)
    }

    /// The folder of its proposals, in its home, where a channel's proposal goes under the repository's name (see
    /// `instructions::offer`).
    pub fn proposals(&self) -> PathBuf {
        self.home.join("proposals")
    }

    /// What is hidden in the server folders bound: an empty folder in its place.
    pub fn masks(&self) -> &[PathBuf] {
        &self.masks
    }

    /// What is bound, in order.
    pub fn binds(&self) -> &[Bind] {
        &self.binds
    }

    /// Bubblewrap's arguments for the view: the working folder (an empty folder of the container's own, read only
    /// once what it holds is bound in it), each bind, and what is hidden.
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

    /// Every harness's settings and sign-in folder inside the container (`~/.claude`, `~/.codex`, `~/.gemini`).
    pub fn harness_dirs(&self) -> Vec<PathBuf> {
        vec![self.config.clone(), self.home.join(".codex"), self.home.join(".gemini")]
    }

    /// A copy of this view that masks every harness's settings and sign-in folder read-only (for detached background
    /// jobs, which never need any harness's credentials).
    pub fn without_harness_dirs(&self) -> View {
        let mut copy = self.clone();
        for dir in self.harness_dirs() {
            if !copy.masks.contains(&dir) {
                copy.masks.push(dir);
            }
        }
        copy
    }

    /// The agent's own folders, where it may attach files from (see `agent_tools`), each as the container shows it and
    /// where it is on the server, every harness's settings and sign-in folder aside; and the channels' data folders,
    /// where it may read files from.
    pub fn folders(&self, layout: &Layout) -> Folders {
        let on_server =
            |shown: &[PathBuf]| shown.iter().filter_map(|shown| Some((shown.clone(), self.host_of(shown)?))).collect();
        Folders::new(Path::new(WORKSPACE), layout.root(), &self.home, on_server(&self.own), self.harness_dirs())
            .reading(on_server(&self.readable))
    }

    /// Credential and settings folders of the harnesses *other* than `active`, to mask read-only with an empty folder
    /// inside the container so one harness never reads another harness's sign-in tokens.
    pub fn sibling_harness_dirs(&self, active: crate::harness::Kind) -> Vec<PathBuf> {
        use crate::harness::Kind;
        let codex = self.home.join(".codex");
        let gemini = self.home.join(".gemini");
        match active {
            Kind::Polybius => vec![self.config.clone(), codex, gemini],
            Kind::ClaudeCode => vec![codex, gemini],
            Kind::Codex => vec![self.config.clone(), gemini],
            Kind::Antigravity => vec![self.config.clone(), codex],
        }
    }
}

/// `rest` in `folder` (the folder itself when `rest` is empty, without a slash after it).
fn joined(folder: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { folder.to_owned() } else { folder.join(rest) }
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

/// A path the agent names, as people read it in its steps: from its working folder (`polybius/crates/…`).
pub fn short_path(path: &str) -> String {
    path.strip_prefix(WORKSPACE).and_then(|rest| rest.strip_prefix('/')).unwrap_or(path).to_owned()
}

/// A command the agent runs, as people read it in its steps: its paths from its working folder.
pub fn short_command(command: &str) -> String {
    command.replace(&format!("{WORKSPACE}/"), "")
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{ChannelKind, Id, Repository};

    use super::*;
    use crate::ids::c;

    fn channel(id: Id, slug: &str) -> Channel {
        let mut channel: Channel = serde_json::from_value(serde_json::json!({
            "id": id, "kind": "channel", "name": slug, "topic": "", "created_by": crate::ids::u(1),
            "created_at": 0, "members": [],
        }))
        .unwrap();
        channel.kind = ChannelKind::Channel;
        channel.repository = Some(Repository { name: slug.into() });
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

    /// A view in the workspace kept in `/srv/space`: the copies of #engine (written to) and #design (read only), the
    /// archived #old's repository, #engine's data folder (written to) and #design's (read only), a server folder of the
    /// admin's with the backups hidden in it.
    fn sample() -> (Layout, View) {
        let layout = Layout::within("/srv/space");
        let place = (c(4), Some(crate::ids::m(9)));
        let (engine, design) = (channel(c(7), "engine"), channel(c(8), "design"));
        let own = layout.copy_of(&engine, Some(place));
        let copies = [
            copy_of(engine.clone(), own, layout.repository(c(7)), true),
            copy_of(design.clone(), layout.copy_of(&design, None), layout.repository(c(8)), false),
        ];
        let archived = [(channel(c(9), "old"), layout.repository(c(9)))];
        let (data, design_data) = (layout.channel_data(&engine).unwrap(), layout.channel_data(&design).unwrap());
        let data_folders = [
            (engine, Mount { path: data, writable: true, only_for: None }),
            (design, Mount { path: design_data, writable: false, only_for: None }),
        ];
        let mounts = [Mount { path: "/srv/runs".into(), writable: true, only_for: None }];
        let masks = [PathBuf::from("/srv/runs/backups")];
        let sessions = layout.agent_session();
        let given = Given {
            layout: &layout,
            agent: "claude",
            copies: &copies,
            archived: &archived,
            data: &data_folders,
            mounts: &mounts,
            masks: &masks,
            sessions: &sessions,
        };
        let view = View::of(&given);
        (layout, view)
    }

    /// A path of the workspace's own folder in `/srv/space`, and one of the program's there.
    fn at(path: &str) -> PathBuf {
        PathBuf::from("/srv/space/workspaces/main").join(path)
    }

    fn program(path: &str) -> PathBuf {
        PathBuf::from("/srv/space/.polybius").join(path)
    }

    #[test]
    fn a_data_folder_is_read_from_but_never_attached_from() {
        // (Every data folder shown is read from, read only or not: #engine's is written to, #design's read only.)
        let (layout, view) = sample();
        let folders = view.folders(&layout);
        for (id, talk) in [(c(7), "/workspace/engine.data/interviews/talk.mp3"), (c(8), "/workspace/design.data/talk.mp3")] {
            assert!(folders.attachable(talk).is_err(), "{talk}");
            let rest = talk.split_once(".data/").unwrap().1;
            let data = format!("channels/{}/data/{rest}", crate::layout::channel_folder(id));
            assert_eq!(folders.readable(talk).unwrap(), at(&data), "{talk}");
        }
        // Its own folders are read from too, and nothing else.
        assert_eq!(folders.readable("/home/claude/tmp/a.mp3").unwrap(), at("agents/claude/home/tmp/a.mp3"));
        assert!(folders.readable("/workspace/engine.git/HEAD").is_err());
        assert!(folders.readable("/workspace/engine.data/../engine.git/HEAD").is_err());
    }

    #[test]
    fn the_container_shows_a_view_of_its_own() {
        let (layout, view) = sample();
        let bound: Vec<(PathBuf, PathBuf, bool)> =
            view.binds().iter().map(|b| (b.host.clone(), b.container.clone(), b.rw)).collect();
        let expected: Vec<(PathBuf, PathBuf, bool)> = [
            (at(&format!("channels/{}/copies/claude@{}-{}", crate::layout::channel_folder(c(7)), c(4), crate::ids::m(9))), "/workspace/engine", true),
            (at(&format!("channels/{}/copies/claude@cache", crate::layout::channel_folder(c(7)))), "/workspace/engine/target", true),
            (at(&format!("channels/{}/repository.git", crate::layout::channel_folder(c(7)))), "/workspace/engine.git", false),
            (at(&format!("channels/{}/copies/claude", crate::layout::channel_folder(c(8)))), "/workspace/design", false),
            (at(&format!("channels/{}/repository.git", crate::layout::channel_folder(c(8)))), "/workspace/design.git", false),
            (at(&format!("channels/{}/repository.git", crate::layout::channel_folder(c(9)))), "/workspace/old.git", false),
            (at(&format!("channels/{}/data", crate::layout::channel_folder(c(7)))), "/workspace/engine.data", true),
            (at(&format!("channels/{}/data", crate::layout::channel_folder(c(8)))), "/workspace/design.data", false),
            (at("agents/claude/home"), "/home/claude", true),
            (at("agents/claude/claude-settings.json"), "/home/claude/.claude/settings.json", false),
        ]
        .into_iter()
        .map(|(host, container, rw)| (host, PathBuf::from(container), rw))
        .collect();
        // (The workspace's AGENTS.md is bound only when there is one: none here.)
        assert_eq!(bound[..expected.len()], expected[..]);
        for folder in SESSION_FOLDERS {
            let session =
                (at("agents/claude/session").join(folder), PathBuf::from("/home/claude/.claude").join(folder), true);
            assert!(bound.contains(&session), "{folder}");
        }
        let rest = [
            (at("agents/claude/home/proposals"), "/home/claude/proposals", true),
            (at("agents/claude/home/tmp"), "/home/claude/tmp", true),
            (at("agents/claude/inbox/session"), "/home/claude/inbox", false),
            (program("build-slot"), "/opt/polybius/bin", false),
            (program("run/build.lock"), "/run/polybius/build.lock", false),
            (PathBuf::from("/srv/runs"), "/srv/runs", true),
        ]
        .map(|(host, container, rw)| (host, PathBuf::from(container), rw));
        assert_eq!(bound[bound.len() - rest.len()..], rest[..]);
        assert_eq!((view.home(), view.config()), (Path::new("/home/claude"), Path::new("/home/claude/.claude")));
        assert_eq!(view.proposal(), PathBuf::from("/home/claude/proposals/AGENTS.md"));
        // Sibling harness credential directories are masked cleanly for every harness kind.
        assert_eq!(
            view.sibling_harness_dirs(crate::harness::Kind::Polybius),
            [PathBuf::from("/home/claude/.claude"), PathBuf::from("/home/claude/.codex"), PathBuf::from("/home/claude/.gemini")]
        );
        assert_eq!(
            view.sibling_harness_dirs(crate::harness::Kind::ClaudeCode),
            [PathBuf::from("/home/claude/.codex"), PathBuf::from("/home/claude/.gemini")]
        );
        assert_eq!(
            view.sibling_harness_dirs(crate::harness::Kind::Codex),
            [PathBuf::from("/home/claude/.claude"), PathBuf::from("/home/claude/.gemini")]
        );
        assert_eq!(
            view.sibling_harness_dirs(crate::harness::Kind::Antigravity),
            [PathBuf::from("/home/claude/.claude"), PathBuf::from("/home/claude/.codex")]
        );

        // Both ways: a path of the container is found on the server, and back.
        for (shown, host) in [
            ("/workspace/engine", at(&format!("channels/{}/copies/claude@{}-{}", crate::layout::channel_folder(c(7)), c(4), crate::ids::m(9)))),
            ("/home/claude", at("agents/claude/home")),
            ("/workspace/engine/src/main.rs", at(&format!("channels/{}/copies/claude@{}-{}/src/main.rs", crate::layout::channel_folder(c(7)), c(4), crate::ids::m(9)))),
            ("/workspace/design.git/HEAD", at(&format!("channels/{}/repository.git/HEAD", crate::layout::channel_folder(c(8))))),
            ("/workspace/engine.data/runs/1.log", at(&format!("channels/{}/data/runs/1.log", crate::layout::channel_folder(c(7))))),
            ("/home/claude/notes.md", at("agents/claude/home/notes.md")),
            ("/home/claude/.claude/CLAUDE.md", at("agents/claude/home/.claude/CLAUDE.md")),
            ("/home/claude/.claude/projects/-workspace/a.jsonl", at("agents/claude/session/projects/-workspace/a.jsonl")),
            ("/home/claude/tmp/plot.png", at("agents/claude/home/tmp/plot.png")),
            ("/home/claude/inbox/3/a.png", at("agents/claude/inbox/session/3/a.png")),
            ("/run/polybius/build.lock", program("run/build.lock")),
            ("/srv/runs/1/out.txt", PathBuf::from("/srv/runs/1/out.txt")),
        ] {
            assert_eq!(view.host_of(Path::new(shown)), Some(host.clone()), "{shown}");
            assert_eq!(view.shown(&host), Some(PathBuf::from(shown)), "{shown}");
        }
        // Nothing else: not the server's other paths, nor what is hidden, nor what another bind covers.
        for shown in ["/etc/passwd", "/workspace", "/workspace/other", "/srv/runs/backups/polybius.db", "/home/ops"] {
            assert_eq!(view.host_of(Path::new(shown)), None, "{shown}");
        }
        // Nor the workspace's database, another channel's copies, a place's old inbox, a place's old session, another
        // agent's copy of a channel it is given, nor the shared copy where its own is shown.
        for host in [
            layout.database(),
            at("channels/other/copies/claude"),
            at("agents/claude/inbox/4-0/3/a.png"),
            at("agents/claude/sessions/4-0/projects"),
            at(&format!("channels/{}/copies/aria/src/main.rs", crate::layout::channel_folder(c(7)))),
            at(&format!("channels/{}/copies/claude/src/main.rs", crate::layout::channel_folder(c(7)))),
        ] {
            assert_eq!(view.shown(&host), None, "{}", host.display());
        }
    }

    #[test]
    fn on_polybiuss_memory_the_core_is_read_where_claude_code_reads_its_memory() {
        let (_, view) = sample();
        let core = at("agents/claude/session/memory-core.md");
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
        let (_, view) = sample();
        let own = Bind::new(at(&format!("channels/{}/copies/claude@{}-{}", crate::layout::channel_folder(c(7)), c(4), crate::ids::m(9))), "/workspace/engine", true);
        let cache = Bind::new(at(&format!("channels/{}/copies/claude@cache", crate::layout::channel_folder(c(7)))), "/workspace/engine/target", true);
        let position = |bind: &Bind| view.binds().iter().position(|b| b == bind);
        assert!(position(&own).unwrap() < position(&cache).unwrap(), "{:?}", view.binds());
        assert_eq!(
            view.host_of(Path::new("/workspace/engine/target/debug/x")),
            Some(at(&format!("channels/{}/copies/claude@cache/debug/x", crate::layout::channel_folder(c(7)))))
        );
        assert_eq!(view.host_of(Path::new("/workspace/engine/a.rs")), Some(at(&format!("channels/{}/copies/claude@{}-{}/a.rs", crate::layout::channel_folder(c(7)), c(4), crate::ids::m(9)))));
        // (The copy it may only read stays the shared one.)
        assert_eq!(view.host_of(Path::new("/workspace/design/b.md")), Some(at(&format!("channels/{}/copies/claude/b.md", crate::layout::channel_folder(c(8))))));
    }

    #[test]
    fn the_working_folder_is_read_only_once_all_is_bound_and_what_is_hidden_is_empty() {
        let (_, view) = sample();
        let args: Vec<String> = view.args().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..2], ["--tmpfs", "/workspace"]);
        let remount = args.windows(2).position(|w| w == ["--remount-ro", "/workspace"]).unwrap();
        let last_bind = args.iter().rposition(|a| a == "--bind" || a == "--ro-bind").unwrap();
        assert!(last_bind < remount, "the working folder is made read only once all is bound");
        assert!(args.windows(4).any(|w| w == ["--tmpfs", "/srv/runs/backups", "--remount-ro", "/srv/runs/backups"]));
        assert!(!args.iter().any(|a| a == "--symlink"), "nothing but what is bound: {args:?}");
    }

    #[test]
    fn only_the_agents_own_files_are_attached_by_their_paths_in_the_view() {
        let root = std::env::temp_dir().join(format!("polybius-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::within(&root);
        let engine = channel(c(7), "engine");
        let copy = layout.copy_of(&engine, None);
        let copies = [copy_of(engine, copy.clone(), layout.repository(c(7)), true)];
        for folder in [
            copy.clone(),
            layout.agent_home().join(".claude"),
            layout.agent_home().join(".codex"),
            layout.agent_home().join(".gemini"),
            layout.agent_tmp(),
            layout.agent_inbox(),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(copy.join("a.md"), "a").unwrap();
        std::fs::write(layout.agent_home().join("plot.png"), "png").unwrap();
        std::fs::write(layout.agent_tmp().join("out.txt"), "out").unwrap();
        std::fs::write(layout.agent_inbox().join("pic.jpg"), "jpg").unwrap();
        std::fs::write(layout.agent_home().join(".claude/.credentials.json"), "{}").unwrap();
        std::fs::write(layout.agent_home().join(".codex/auth.json"), "{}").unwrap();
        std::fs::write(layout.agent_home().join(".gemini/oauth_creds.json"), "{}").unwrap();
        let sessions = layout.agent_session();
        let given = Given {
            layout: &layout,
            agent: "claude",
            copies: &copies,
            archived: &[],
            data: &[],
            mounts: &[],
            masks: &[],
            sessions: &sessions,
        };
        let view = View::of(&given);
        let folders = view.folders(&layout);
        let found = |given: &str| folders.attachable(given);
        assert_eq!(found("/workspace/engine/a.md"), Ok(copy.join("a.md")));
        assert_eq!(found("engine/a.md"), Ok(copy.join("a.md")), "from the working folder");
        assert_eq!(found("~/plot.png"), Ok(layout.agent_home().join("plot.png")));
        assert_eq!(found("/home/claude/tmp/out.txt"), Ok(layout.agent_tmp().join("out.txt")));
        assert_eq!(found("/home/claude/inbox/pic.jpg"), Ok(layout.agent_inbox().join("pic.jpg")));
        // Never outside the agent's own folders, nor by its path on the server, nor any harness sign-in, nor through `..`.
        let on_server = layout.agent_tmp().join("out.txt").to_string_lossy().into_owned();
        for refused in [
            on_server.as_str(),
            "/etc/hostname",
            "/workspace/engine.git/HEAD",
            "/workspace/other/a.md",
            "/home/claude/.claude/.credentials.json",
            "/home/claude/.codex/auth.json",
            "/home/claude/.gemini/oauth_creds.json",
            "~/../../etc/passwd",
            layout.database().to_str().unwrap(),
        ] {
            assert!(found(refused).is_err(), "{refused}");
        }
        // Detached jobs hide every harness config/auth folder with read-only empty tmpfs masks.
        let job_args: Vec<String> = view.without_harness_dirs().args().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        for dir in ["/home/claude/.claude", "/home/claude/.codex", "/home/claude/.gemini"] {
            assert!(
                job_args.windows(4).any(|w| w == ["--tmpfs", dir, "--remount-ro", dir]),
                "missing mask for {dir}: {job_args:?}"
            );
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
        let (layout, view) = sample();
        outside(&layout, view.binds());
        assert_eq!(view.shown(&layout.signing_keys().join("3")), None);
        assert_eq!(view.shown(&layout.push_key()), None);
        let layout = Layout::within("/srv/space");
        let engine = channel(c(7), "engine");
        outside(&layout, &chores(&layout, &layout.copy_of(&engine, None), Some(&layout.repository(c(7)))));
        outside(&layout, &chores(&layout, &layout.copy_of(&engine, Some((c(4), Some(crate::ids::m(9))))), None));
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
        let layout = Layout::within("/srv/space");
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
        assert_eq!(short_path("/workspace/engine/src/a.rs"), "engine/src/a.rs");
        assert_eq!(short_path("/workspace/AGENTS.md"), "AGENTS.md");
        assert_eq!(short_path("/home/claude/tmp/x"), "/home/claude/tmp/x");
        assert_eq!(short_path("/workspace"), "/workspace");
        assert_eq!(short_command("ls /workspace/engine /workspace/design ~/tmp"), "ls engine design ~/tmp");
    }
}
