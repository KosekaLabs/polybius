//! Where Polybius keeps everything on disk: one `Layout`, the single source of every path the server uses (the
//! database, the repositories, the attachments, the agent's folders, the sockets, the update's record, the program and
//! its web client). Nothing else in the server joins a name onto a folder of its own to find one of these: it asks the
//! layout, so a change of layout changes them all in one place.
//!
//! The program and the installation's own things are in the roots its mark gives (see `program`): installed, the program
//! in `/opt/polybius` (`bin/`, `web/`, `build-slot/`, `tools/`), its settings in `/etc/polybius` (`env`), its caches in
//! `/var/cache/polybius` (`build/`, `models/`, `browser/`), its logs in `/var/log/polybius`, its sockets in
//! `/run/polybius`, and its keys, terminals and update record in the data folder; a program folder whose mark says
//! nothing more (`~/.polybius`) keeps all of those in itself. The data is in the data folder (`/var/lib/polybius`, or
//! `~/polybius`), each workspace in `workspaces/<workspace>/` there: its `workspace.db`, `AGENTS.md`, `instructions-history/`, `files/`, `avatars/`, each agent's folder in
//! `agents/<agent>/` (`home/`, `session/`, `inbox/session/`, `outgoing/`, `claude-settings.json`) and each channel's in
//! `channels/<folder>/` (`repository.git`, `data/`, `copies/<agent>`, its resident sessions' own
//! `copies/<agent>@<channel>-<thread>`, their build cache `copies/<agent>@cache`). The data folder's `layout.json` says
//! which workspace and which program's folder are its own (see `Recorded`).
//!
//! A workspace's folder and a channel's are named by an identifier of twelve lowercase letters and digits that never
//! changes (`ids`: drawn for a workspace as it is made, `channel_folder` for a channel), whatever the workspace or the
//! channel is called and however often it is renamed: names and slugs live only in the database, and nothing on disk
//! moves when they change. No one is ever shown these identifiers.
//!
//! A data folder's layout is found from what is in it (`Layout::found_in`).

pub mod program;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use polybius_protocol::{Channel, Id};
use serde::{Deserialize, Serialize};

use crate::jobs::Place;

pub use program::Roots;

/// The data folder, unless `POLYBIUS_DATA` says otherwise (and Polybius is not installed: see `program::default_data`).
pub const DEFAULT_DATA: &str = "data";
/// The web client's build (`trunk build` in `crates/web`), unless `POLYBIUS_WEB` says otherwise.
const DEFAULT_WEB: &str = "crates/web/dist";
/// The file in a data folder that says what it holds (see `Recorded`).
pub const RECORD: &str = "layout.json";
/// The version `RECORD` gives the layout of a program folder that keeps everything in itself (read by every version).
const VERSION_SINGLE: u32 = 2;
/// The version `RECORD` gives the layout of an installation with six roots (which a version before them never reads as
/// its own: it would look for the keys in the program's folder).
const VERSION_INSTALLED: u32 = 3;
/// The workspace's folder name in a test's layout and the self-test's (`Layout::within`).
const TEST_WORKSPACE: &str = "main";
/// The agent's folder name when nothing names it (its username's default, see `agents::USERNAME`).
const DEFAULT_AGENT: &str = "claude";

/// The server's binary, as it was started.
static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Where a workspace and the program that serves it are on disk: the program and the installation's own things in
/// `roots`, the data in `data`, the workspace in `root`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The installation's roots (`/opt/polybius` and the others, or all in `~/.polybius`).
    roots: Roots,
    /// The data folder (`~/polybius`).
    data: PathBuf,
    /// The workspace's folder, `workspaces/<workspace>` in the data folder.
    root: PathBuf,
    /// The workspace's folder name.
    workspace: String,
    /// The first agent's folder name (its username when it was laid out).
    agent: String,
    /// Another agent's folder name, for that agent's own paths (`agents/<other>/`); none for the workspace's first
    /// agent (`agent`).
    other: Option<String>,
}

/// What a data folder says of itself (`layout.json` in it), written once its workspace's database is there (so a data
/// folder that says so and has no database is never given an empty one: see `guard`). It names the program's folder
/// only: the mark there says where the installation's other roots are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "OnDisk", into = "OnDisk")]
pub struct Recorded {
    /// The layout's version: 2 for a program folder that keeps everything, 3 for an installation's six roots.
    pub version: u32,
    /// The program's folder.
    pub program: PathBuf,
    /// The workspace's folder name.
    pub workspace: String,
    /// The first agent's folder name.
    pub agent: String,
}

/// `Recorded` as the file has it: version 2 names the program's folder `home` (as every version before reads it),
/// version 3 `program`.
#[derive(Serialize, Deserialize)]
struct OnDisk {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<PathBuf>,
    workspace: String,
    agent: String,
}

impl From<OnDisk> for Recorded {
    fn from(disk: OnDisk) -> Self {
        Recorded {
            version: disk.version,
            program: disk.program.or(disk.home).unwrap_or_default(),
            workspace: disk.workspace,
            agent: disk.agent,
        }
    }
}

impl From<Recorded> for OnDisk {
    fn from(recorded: Recorded) -> Self {
        let installed = recorded.version >= VERSION_INSTALLED;
        OnDisk {
            version: recorded.version,
            home: (!installed).then(|| recorded.program.clone()),
            program: installed.then_some(recorded.program),
            workspace: recorded.workspace,
            agent: recorded.agent,
        }
    }
}

/// A channel's folder name: its identifier (which a channel from before identifiers had its folder named by already,
/// see `renumber::channels`), so it never changes and nothing needs to keep it.
pub fn channel_folder(id: Id) -> String {
    id.as_str().to_owned()
}

/// The agent's folder name: its username (`POLYBIUS_AGENT_USERNAME`), if it can name a folder, else `claude`.
pub fn default_agent() -> String {
    std::env::var("POLYBIUS_AGENT_USERNAME")
        .ok()
        .map(|name| name.trim().to_lowercase())
        .filter(|name| {
            (1..=32).contains(&name.len())
                && !name.starts_with('.')
                && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
        })
        .unwrap_or_else(|| DEFAULT_AGENT.to_owned())
}

/// Whether a path is a folder with nothing in it, or nothing at all.
pub fn empty_or_absent(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Whether one of two paths holds the other (or they are the same).
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// A path made absolute, its links resolved if it is there.
fn absolute(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::path::absolute(path),
        Err(e) => Err(e),
    }
}

impl Layout {
    /// The layout with the program and everything of the installation's own in the one folder `home`, the data in
    /// `data`, the workspace in its folder `workspace` there, and the first agent's folder named `agent`.
    pub fn new(home: impl Into<PathBuf>, data: impl Into<PathBuf>, workspace: &str, agent: &str) -> Self {
        Self::with_roots(Roots::single(home), data, workspace, agent)
    }

    /// The layout with the installation's things in `roots`, the data in `data`, the workspace in its folder
    /// `workspace` there, and the first agent's folder named `agent`.
    pub fn with_roots(roots: Roots, data: impl Into<PathBuf>, workspace: &str, agent: &str) -> Self {
        let data = data.into();
        let root = data.join("workspaces").join(workspace);
        Self { roots, data, root, workspace: workspace.to_owned(), agent: agent.to_owned(), other: None }
    }

    /// The same installation, for another workspace (its folder `workspace`, its first agent `agent`).
    pub fn sibling(&self, workspace: &str, agent: &str) -> Self {
        Self::with_roots(self.roots.clone(), &self.data, workspace, agent)
    }

    /// The layout of a workspace kept whole in the one folder `data`, as a development checkout's is (and a test's):
    /// the program's folder `.polybius` in it, the workspace `main`, the agent `claude` (the tests', and the
    /// self-test's).
    pub fn within(data: impl Into<PathBuf>) -> Self {
        let data = data.into();
        Self::new(data.join(program::FOLDER), data, TEST_WORKSPACE, DEFAULT_AGENT)
    }

    /// The layout as a data folder's `layout.json` records it: the installation's roots as the mark in the program's
    /// folder it names says.
    pub fn from_record(data: impl Into<PathBuf>, recorded: &Recorded) -> Self {
        Self::with_roots(Roots::at(&recorded.program), data, &recorded.workspace, &recorded.agent)
    }

    /// The layout of the workspace in the folder given, else in `POLYBIUS_DATA`, else in the default data folder
    /// (`~/polybius` once installed, `./data` otherwise: see `program::default_data`), as found there (`found_in`).
    pub fn from_folder(given: Option<PathBuf>) -> Self {
        let named = std::env::var("POLYBIUS_DATA").ok().filter(|d| !d.trim().is_empty()).map(PathBuf::from);
        Self::found_in(given.or(named).unwrap_or_else(program::default_data))
    }

    /// The layout of the workspace in the data folder `data`, from what is in it:
    /// - a `layout.json`: what it records;
    /// - a `workspaces/` folder holding one workspace (restored from a backup, say, without its `layout.json`): that
    ///   workspace, and its one agent;
    /// - anything else (a new workspace): a new folder for the workspace (an identifier drawn now, `ids::random`), and
    ///   the agent named as a new one is (`POLYBIUS_AGENT_USERNAME`).
    ///
    /// In the last two, the installation's roots are those given (`program::roots_given`), else all in `.polybius` in
    /// the data folder (a development checkout).
    pub fn found_in(data: impl Into<PathBuf>) -> Self {
        Self::found_with(data.into(), program::roots_given())
    }

    /// `found_in`, with the installation's roots given (if any).
    pub fn found_with(data: PathBuf, roots: Option<Roots>) -> Self {
        if let Some(recorded) = read_record(&data) {
            return Self::from_record(data, &recorded);
        }
        let roots = roots.unwrap_or_else(|| Roots::single(data.join(program::FOLDER)));
        let only = |folder: PathBuf| -> Option<String> {
            let mut names = std::fs::read_dir(folder)
                .ok()?
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'));
            let first = names.next()?;
            names.next().is_none().then_some(first)
        };
        if let Some(workspace) = only(data.join("workspaces")) {
            let agent = only(data.join("workspaces").join(&workspace).join("agents")).unwrap_or_else(default_agent);
            return Self::with_roots(roots, data, &workspace, &agent);
        }
        Self::with_roots(roots, data, &crate::ids::random(), &default_agent())
    }

    /// The same layout with its folders made absolute and their links resolved where they are there, so the paths
    /// handed to other programs (the transcription command, the agent's container) work wherever they run.
    pub fn resolved(&self) -> std::io::Result<Self> {
        let r = &self.roots;
        let roots = Roots {
            program: absolute(&r.program)?,
            config: absolute(&r.config)?,
            installed: r.installed,
            cache: absolute(&r.cache)?,
            logs: absolute(&r.logs)?,
            run: absolute(&r.run)?,
        };
        Ok(Self::with_roots(roots, absolute(&self.data)?, &self.workspace, &self.agent).for_agent(self.other.as_deref()))
    }

    /// The data folder, which `--data` names (`~/polybius`).
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// The program's folder (`/opt/polybius`, or `~/.polybius`).
    pub fn home(&self) -> &Path {
        &self.roots.program
    }

    /// The installation's roots.
    pub fn roots(&self) -> &Roots {
        &self.roots
    }

    /// The settings' folder (`/etc/polybius`, or the program's folder).
    pub fn config(&self) -> &Path {
        &self.roots.config
    }

    /// Where the installation keeps its own state (its keys, terminals and update record): the data folder, installed
    /// with six roots; the program's folder otherwise.
    fn state(&self) -> &Path {
        if self.roots.installed { &self.data } else { &self.roots.program }
    }

    /// The caches' folder (`/var/cache/polybius`, or the program's folder).
    pub fn cache(&self) -> &Path {
        &self.roots.cache
    }

    /// The sockets' folder (`/run/polybius`, or the program's `run/`).
    pub fn run(&self) -> &Path {
        &self.roots.run
    }

    /// The installation's roots besides the data folder, the program's first: each a folder of Polybius's own.
    fn own_roots(&self) -> [&Path; 5] {
        let r = &self.roots;
        [&r.program, &r.config, &r.cache, &r.logs, &r.run]
    }

    /// The workspace's folder name, in the data folder's `workspaces/`.
    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    /// The first agent's folder name, in the workspace's `agents/`.
    pub fn first_agent(&self) -> &str {
        &self.agent
    }

    /// What the data folder's `layout.json` says of the layout.
    pub fn record(&self) -> Recorded {
        Recorded {
            version: if self.roots.installed { VERSION_INSTALLED } else { VERSION_SINGLE },
            program: self.roots.program.clone(),
            workspace: self.workspace.clone(),
            agent: self.agent.clone(),
        }
    }

    /// The workspace's root: the folder that holds it all (`workspaces/<workspace>` in the data folder). Every folder
    /// of the workspace is made real from it down (see `work::real_folders`), and the agent's files are opened from it
    /// (the agent's container shows a view of its own instead: see `work::view`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder of Polybius's own that holds `path`, to make its folders real from (see `work::real_folders`): the
    /// workspace's root, else the outermost of the installation's roots that holds it (the program's, the settings',
    /// the caches', the logs', the sockets'), else the data folder.
    pub fn base_of(&self, path: &Path) -> &Path {
        if path.starts_with(&self.root) {
            return &self.root;
        }
        let holding = self.own_roots().into_iter().filter(|own| path.starts_with(own));
        holding.min_by_key(|own| own.components().count()).unwrap_or(&self.data)
    }

    /// The folders that must be there before the workspace opens: the data folder, the workspace's, the program's (only
    /// its user may open it when it keeps everything), the sockets' (its user's alone), the logs' and the keys' (its
    /// user's alone). The settings' folder is never made: installed, it is root's.
    pub fn establish(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let (data, root) = (&self.data, &self.root);
        let single = !self.roots.installed;
        for (folder, private) in [
            (data, false),
            (root, false),
            (&self.roots.program, single),
            (&self.roots.run, true),
            (&self.roots.logs, false),
        ] {
            let made = !folder.exists();
            std::fs::create_dir_all(folder)?;
            if made && private {
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        let keys = self.keys();
        if !keys.exists() {
            std::fs::create_dir_all(&keys)?;
            std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// Whether the folder `path` is one of Polybius's own, lies in one, or holds one: no import, backup, build or
    /// folder given to an agent may be there. The data folder and each of the installation's roots (but where it builds
    /// its updates, in the caches).
    pub fn overlaps(&self, path: &Path) -> bool {
        let build = self.roots.cache.join("build");
        overlap(path, &self.data) || (self.own_roots().iter().any(|own| overlap(path, own)) && !path.starts_with(build))
    }

    /// The folders no tool of the agent's that reads the server may read (see `server_read`): the data folder and each
    /// of the installation's roots (each once: one inside another is in it).
    pub fn private_folders(&self) -> Vec<PathBuf> {
        let mut folders = vec![self.data.clone()];
        for own in self.own_roots() {
            if !folders.iter().any(|folder| own.starts_with(folder)) {
                folders.push(own.to_path_buf());
            }
        }
        folders
    }

    /// The folders of Polybius's own no container may see, should one lie in a tree of the system it shows (see
    /// `work::hide_from_containers`): every private one (`private_folders`), but an installation's program folder,
    /// which holds only its programs and the tools containers are given.
    pub fn hidden_folders(&self) -> Vec<PathBuf> {
        let mut folders = self.private_folders();
        if self.roots.installed {
            folders.retain(|folder| *folder != self.roots.program);
        }
        folders
    }

    // The workspace.

    /// The lock a process holds while it uses the workspace (see `lock_workspace`).
    pub fn lock(&self) -> PathBuf {
        self.data.join(".lock")
    }

    /// The file that keeps the data folder out of git, should it lie in a checkout.
    pub fn ignore_file(&self) -> PathBuf {
        self.data.join(".gitignore")
    }

    /// The workspace's database.
    pub fn database(&self) -> PathBuf {
        self.root.join("workspace.db")
    }

    /// The database's write-ahead log.
    pub fn database_log(&self) -> PathBuf {
        let mut name = self.database().into_os_string();
        name.push("-wal");
        name.into()
    }

    /// The database's shared memory index.
    pub fn database_index(&self) -> PathBuf {
        let mut name = self.database().into_os_string();
        name.push("-shm");
        name.into()
    }

    /// Where the installation keeps the models it runs itself (the speech-to-text model's files, `parakeet-redux/`): in
    /// its caches.
    pub fn models(&self) -> PathBuf {
        self.roots.cache.join("models")
    }

    /// Where the installation keeps the headless browser its agents browse with (`engine/`, downloaded on first use)
    /// and its profile while it runs (`profile/`, emptied at each start): beside the models, for all its workspaces.
    pub fn browser(&self) -> PathBuf {
        self.roots.cache.join("browser")
    }

    /// Where the workspace keeps its agents' browser tabs.
    pub fn browser_tabs(&self) -> PathBuf {
        self.root.join("browser-tabs.json")
    }

    /// Where attachments are kept, each named by its id.
    pub fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    /// Where the workspace's pictures are kept: each channel's (`channel-{id}`), the workspace's icon.
    pub fn avatars(&self) -> PathBuf {
        self.root.join("avatars")
    }

    /// Where the installation keeps people's and agents' pictures, each by their id (a person is one across the
    /// workspaces): the data folder's `avatars/`.
    pub fn people_avatars(&self) -> PathBuf {
        self.data.join("avatars")
    }

    /// The installation's accounts (see `accounts`): the data folder's `accounts.db`.
    pub fn accounts(&self) -> PathBuf {
        self.data.join(crate::accounts::FILE)
    }

    /// Where the channel `id` has its hosted repository: `channels/<folder>/repository.git`.
    pub fn repository(&self, id: Id) -> PathBuf {
        self.channels().join(channel_folder(id)).join("repository.git")
    }

    /// The folder of the channels' own directories (each holds its channel's repository).
    pub fn channels(&self) -> PathBuf {
        self.root.join(crate::channel_data::CHANNELS)
    }

    /// A channel's own directory, `channels/<folder>/` (see `channel_folder`), which holds everything about it outside
    /// the database (none for a direct conversation): its repository, its data folder and the agents' copies of it.
    pub fn channel(&self, channel: &Channel) -> Option<PathBuf> {
        (channel.kind == polybius_protocol::ChannelKind::Channel).then(|| self.channels().join(channel_folder(channel.id)))
    }

    /// A channel's data folder, for its large, changing files outside git (none for a direct conversation).
    pub fn channel_data(&self, channel: &Channel) -> Option<PathBuf> {
        self.channel(channel).map(|own| own.join(crate::channel_data::DATA))
    }

    /// The workspace's instructions for agents.
    pub fn instructions(&self) -> PathBuf {
        self.root.join(crate::work::INSTRUCTIONS)
    }

    /// Where the versions of the instructions an approved proposal replaced are kept.
    pub fn instructions_history(&self) -> PathBuf {
        self.root.join("instructions-history")
    }

    /// The key that signs notifications to people's devices, among Polybius's keys.
    pub fn push_key(&self) -> PathBuf {
        self.keys().join("push.key")
    }

    /// The folder of Polybius's own keys (kept in the backups, never shown to an agent): `keys/` in the installation's
    /// state (the data folder, or the program's folder).
    pub fn keys(&self) -> PathBuf {
        self.state().join("keys")
    }

    /// The keys that sign the commits Polybius brings in, one per person and per agent (see `signing`).
    pub fn signing_keys(&self) -> PathBuf {
        self.keys().join("signing")
    }

    /// The deploy keys that push channels' published copies, one per channel (`<channel id>` and `.pub`), and the hosts'
    /// keys they trust (see `mirror`).
    pub fn mirror_keys(&self) -> PathBuf {
        self.keys().join("mirror")
    }

    /// The key that seals the secrets Polybius keeps (the model providers' API keys, see `secrets`).
    pub fn secrets_key(&self) -> PathBuf {
        self.keys().join("secrets.key")
    }

    /// Where a channel's published copy is made before it is pushed (see `mirror`): a repository of its own in the
    /// channel's directory, beside its data folder, never given to an agent. It is made again from the channel's
    /// repository if it goes, so it is not in the backups.
    pub fn mirror_repository(&self, channel: &Channel) -> Option<PathBuf> {
        self.channel(channel).map(|own| own.join("mirror.git"))
    }

    /// The server's environment file, which its service reads (kept in the backups): in the settings' folder.
    pub fn environment(&self) -> PathBuf {
        self.roots.config.join(program::ENV)
    }

    /// The command line's socket, while the server runs.
    pub fn command_socket(&self) -> PathBuf {
        self.roots.run.join("polybius.sock")
    }

    /// What an update leaves for the server that comes after it.
    pub fn update_record(&self) -> PathBuf {
        self.state().join("update.json")
    }

    /// The workspace's log, one Markdown file a day (`2026-11-22.md`, see `logbook`).
    pub fn logs(&self) -> PathBuf {
        self.root.join(crate::logbook::FOLDER)
    }

    /// The last update's log.
    pub fn update_log(&self) -> PathBuf {
        self.roots.logs.join("update.log")
    }

    /// Where an update copies the database before it installs, when backups go nowhere.
    pub fn database_copies(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// Where the admins' terminals are kept while the server is stopped, and those that ended until an admin deletes
    /// them: each its scrollback and what is known of it (they may show secrets, so the folder is the server user's
    /// alone, and never in a backup). The admins' terminals are the server's, not a workspace's: in the installation's
    /// state (the data folder, or the program's folder).
    pub fn terminals(&self) -> PathBuf {
        self.state().join("terminals")
    }

    // The agent.

    /// The same layout, for the agent whose own folder is `other` (made in the settings, see `agents::create`), or for
    /// the workspace's first agent (none): the paths of the workspace are the same, those of the agent its own.
    pub fn for_agent(&self, other: Option<&str>) -> Layout {
        Layout { other: other.map(str::to_owned), ..self.clone() }
    }

    /// The folder name of the agent this layout is for, if it is not the workspace's first agent.
    pub fn other_agent(&self) -> Option<&str> {
        self.other.as_deref()
    }

    /// The folder name of the agent this layout is for, as its copies are named in the channels' folders.
    fn agent_name(&self) -> &str {
        self.other.as_deref().unwrap_or(&self.agent)
    }

    /// The folder that holds the agents' own folders: `agents/`.
    pub fn agents(&self) -> PathBuf {
        self.root.join("agents")
    }

    /// The agent's folder: its home, its session's folders and inbox, where its bundles go (each shown where its view
    /// says, see `work::view`).
    pub fn agent(&self) -> PathBuf {
        self.agents().join(self.agent_name())
    }

    /// The agent's home, where it keeps what is its own (its memory, its tools).
    pub fn agent_home(&self) -> PathBuf {
        self.agent().join("home")
    }

    /// Where Claude Code keeps the agent's sign-in, settings and memory: in its home, unless
    /// `POLYBIUS_AGENT_CLAUDE_CONFIG` says otherwise for the workspace's first agent.
    pub fn claude_config(&self) -> PathBuf {
        match std::env::var("POLYBIUS_AGENT_CLAUDE_CONFIG") {
            Ok(dir) if !dir.trim().is_empty() && self.other_agent().is_none() => PathBuf::from(dir.trim()),
            _ => self.agent_home().join(".claude"),
        }
    }

    /// The agent's own files, kept between pieces of work: its home's `tmp`.
    pub fn agent_tmp(&self) -> PathBuf {
        self.agent_home().join("tmp")
    }

    /// Where the agent writes what it proposes (the workspace's instructions): its home's `proposals`.
    pub fn proposals(&self) -> PathBuf {
        self.agent_home().join("proposals")
    }

    /// Where the agent writes its proposal for the workspace's instructions.
    pub fn proposal(&self) -> PathBuf {
        self.proposals().join(crate::work::INSTRUCTIONS)
    }

    /// Where the commits of a copy leave its container, as the bundle numbered `n`.
    pub fn outgoing(&self, n: u64) -> PathBuf {
        self.agent().join("outgoing").join(format!("{n}.bundle"))
    }

    /// The agent's folders made real before it works (see `work::ready_folders`): its home, its proposals, its own
    /// files, where its bundles go, its session's inbox.
    pub fn agent_folders(&self) -> Vec<PathBuf> {
        vec![self.agent_home(), self.proposals(), self.agent_tmp(), self.agent().join("outgoing"), self.agent_inbox()]
    }

    // The agent's copies of the channels' repositories.

    /// Where the agent's copy of `channel` is, in the channel's folder: its shared one (`session` none), `copies/<agent>`,
    /// or its session's own, named after the place that session's process began in, `copies/<agent>@<channel>-<thread>`
    /// (removed as that process closes, its lanes kept for the next: see `lanes`).
    pub fn copy_of(&self, channel: &Channel, session: Option<Place>) -> PathBuf {
        match session {
            None => self.channel_copies(channel).join(self.agent_name()),
            Some(place) => self.channel_copies(channel).join(format!("{}@{}", self.agent_name(), place_name(place))),
        }
    }

    /// Where such a copy is set aside as it was, at `at`, when what it held could not be kept on a branch.
    pub fn copy_aside(&self, channel: &Channel, session: Option<Place>, at: i64) -> PathBuf {
        let agent = self.agent_name();
        match session {
            None => self.channel_copies(channel).join(format!("{agent}@kept-{at}")),
            Some(place) => self.channel_copies(channel).join(format!("{agent}@{}-kept-{at}", place_name(place))),
        }
    }

    /// The build cache the resident sessions share for their copies of `channel`: `copies/<agent>@cache` in the
    /// channel's folder.
    pub fn cache_of(&self, channel: &Channel) -> PathBuf {
        self.channel_copies(channel).join(format!("{}@cache", self.agent_name()))
    }

    /// The folder of the agents' copies of a channel, in its channel folder: every agent's, with their build caches and
    /// those set aside (removed whole when the channel is deleted, see `work::forget_copies`).
    pub fn channel_copies(&self, channel: &Channel) -> PathBuf {
        self.channels().join(channel_folder(channel.id)).join("copies")
    }

    /// A session's own copies on disk, for the place its process began in, each to be removed whole once that process
    /// closes: each channel's `copies/<agent>@<channel>-<thread>` that is there (a real folder).
    pub fn session_own_copies(&self, place: Place) -> Vec<PathBuf> {
        let real = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        let own = format!("{}@{}", self.agent_name(), place_name(place));
        let mut found: Vec<PathBuf> = std::fs::read_dir(self.channels())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path().join("copies").join(&own))
            .filter(|path| real(path))
            .collect();
        found.sort();
        found
    }

    /// The build folders the agents' copies may have, by their channel's folder's name, for their clean (see
    /// `builds`): every agent's, whatever agent this layout is for. In each channel's folder, the resident sessions'
    /// build caches (`copies/<agent>@cache`), then each shared copy's own `target` (`copies/<agent>/target`). Folders
    /// only, not followed through a link; whether each is a real folder and a Cargo target is checked there.
    pub fn copy_build_folders(&self) -> Vec<(String, PathBuf)> {
        // (The real folders in a real folder, by name: no link followed, nothing hidden.)
        let folders_in = |folder: &Path| -> Vec<(String, PathBuf)> {
            if !std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
                return Vec::new();
            }
            let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .filter(|(name, _)| !name.starts_with('.'))
                .collect();
            found.sort();
            found
        };
        let mut found = Vec::new();
        // In each channel's folder, the agents' copies: their caches, then the shared copies' own builds.
        let channels = folders_in(&self.channels());
        let copies: Vec<(String, Vec<(String, PathBuf)>)> =
            channels.iter().map(|(name, folder)| (name.clone(), folders_in(&folder.join("copies")))).collect();
        for (channel, in_it) in &copies {
            found.extend(
                in_it.iter().filter(|(copy, _)| copy.ends_with("@cache")).map(|(_, path)| (channel.clone(), path.clone())),
            );
        }
        for (channel, in_it) in &copies {
            found.extend(
                in_it.iter().filter(|(copy, _)| !copy.contains('@')).map(|(_, path)| (channel.clone(), path.join("target"))),
            );
        }
        found
    }

    /// The folders a server chore in the agent's folders needs bound, each at its own path, written to (see
    /// `work::view::chores`), for a chore in `dir`: the agent's folder; and, when `dir` is in a channel's copies, that
    /// channel's copies (the agents' alone: a channel's repository and data folder are never there).
    pub fn chore_folders(&self, dir: &Path) -> Vec<PathBuf> {
        let mut folders = vec![self.agent()];
        let channels = self.channels();
        let channel = match dir.strip_prefix(&channels).ok().and_then(|inside| inside.components().next()) {
            Some(std::path::Component::Normal(own)) => Some(channels.join(own)),
            _ => None,
        };
        if let Some(channel) = channel
            && dir.starts_with(channel.join("copies"))
        {
            folders.push(channel.join("copies"));
        }
        folders
    }

    /// The agent's one session's own Claude Code folders (its conversation, among them), whichever place it is asked in.
    pub fn agent_session(&self) -> PathBuf {
        self.agent().join("session")
    }

    /// The agent's inbox, outside its home, given read only to its session: the files of what it reads, whichever
    /// place they are in.
    pub fn agent_inbox(&self) -> PathBuf {
        self.agent().join("inbox").join("session")
    }

    /// The server's settings for Claude Code, outside the agent's reach (read only in its containers).
    pub fn claude_settings(&self) -> PathBuf {
        self.agent().join("claude-settings.json")
    }

    /// The build slot's programs, outside the agent's folder (read only in the containers).
    pub fn build_slot(&self) -> PathBuf {
        self.roots.program.join("build-slot")
    }

    /// The build slot's lock, outside the agent's folder (read only in the containers: a lock needs no more).
    pub fn build_lock(&self) -> PathBuf {
        self.roots.run.join("build.lock")
    }

    /// The agent's session's own folder of sockets, in `request_sockets` (which every agent shares): its workspace
    /// tools', its approvals' and its keeper's, at fixed names, so the server back from a restart opens them again where
    /// the session reaches them. Named after its agent, `session-<agent>` (see `keeper::agent_named`).
    pub fn session_sockets(&self, agent: Id) -> PathBuf {
        self.request_sockets().join(format!("session-{agent}"))
    }

    /// The server's private folder of the sockets each piece of work asks it through (approvals, workspace tools).
    pub fn request_sockets(&self) -> PathBuf {
        self.roots.run.join("agent")
    }

    /// The server's private folder of the sockets of the keepers that hold the agents' jobs (see `agent_jobs`): apart
    /// from the sessions' (`request_sockets`), whose keepers a start sweeps.
    pub fn job_sockets(&self) -> PathBuf {
        self.roots.run.join("jobs")
    }

    // The program.

    /// The server's binary, as it was started (once an update renames it, the system names it by its new name, so it
    /// is remembered at the start). None if the system cannot tell.
    pub fn program(&self) -> Option<PathBuf> {
        PROGRAM
            .get_or_init(|| {
                let exe = std::env::current_exe().ok()?;
                // (Replaced by hand while it ran, the system calls it deleted.)
                let shown = exe.to_string_lossy().into_owned();
                Some(shown.strip_suffix(" (deleted)").map_or(exe, PathBuf::from))
            })
            .clone()
    }

    /// Where the web client is served from, as given: `POLYBIUS_WEB`; else the program's `web/` if it is there; else
    /// `crates/web/dist`.
    pub fn web(&self) -> PathBuf {
        if let Ok(given) = std::env::var("POLYBIUS_WEB")
            && !given.trim().is_empty()
        {
            return PathBuf::from(given);
        }
        let web = self.roots.program.join("web");
        if web.is_dir() { web } else { PathBuf::from(DEFAULT_WEB) }
    }

    /// Where Polybius builds its updates: `POLYBIUS_BUILD`, else `build/` in the caches; when the program's folder is
    /// in the data folder (a development checkout), `POLYBIUS_BUILD`, else `polybius-build` in the home folder (for the
    /// tests, a folder of their own, which never touches the server's). None if there is no home folder.
    pub fn build(&self) -> Option<PathBuf> {
        if !cfg!(test) && !self.roots.program.starts_with(&self.data) {
            let given = std::env::var_os("POLYBIUS_BUILD").filter(|b| !b.is_empty()).map(PathBuf::from);
            std::path::absolute(given.unwrap_or_else(|| self.roots.cache.join("build"))).ok()
        } else {
            build_folder()
        }
    }
}

/// How a place's own folders are named: `<channel>-<thread>`, the thread by its first message's identifier, or `0` for
/// the conversation outside threads.
pub fn place_name(place: Place) -> String {
    match place.1 {
        Some(thread) => format!("{}-{thread}", place.0),
        None => format!("{}-0", place.0),
    }
}

/// `name` (a session's own copy's folder, `<agent>@<channel>-<thread>`, one set aside, `…-kept-<at>`, or what notes
/// for whom it works, `agent_copy_for:<channel>@<channel>-<thread>`) with its conversation and its thread (by its
/// first message; `0` for none) named by their identifiers where they still have the numbers they had before
/// identifiers (see `renumber`); none if it has none, or is no such name.
pub fn place_named_by_identifier(name: &str) -> Option<String> {
    use polybius_protocol::{Kind, Named};
    let (before, place) = name.rsplit_once('@')?;
    let mut parts = place.splitn(3, '-');
    let (channel, thread) = (parts.next()?, parts.next()?);
    let rest = parts.next().map(|r| format!("-{r}")).unwrap_or_default();
    if !(rest.is_empty() || rest.starts_with("-kept-")) {
        return None;
    }
    let named = |part: &str, kind| Named::parse(part).filter(|n| !matches!(n, Named::Number(0))).map(|n| n.id(kind).to_string());
    let thread = if thread == "0" { thread.to_owned() } else { named(thread, Kind::Message)? };
    let renamed = format!("{before}@{}-{thread}{rest}", named(channel, Kind::Channel)?);
    (renamed != name).then_some(renamed)
}

/// Gives the sessions' own copies (and those set aside) in every channel's folder of `channels` the names of their
/// threads' identifiers where they still have the numbers they had before identifiers (see
/// `place_named_by_identifier`), so that their sessions find them, and remove them as they close. A link keeps the old
/// name, for the version before this one, should the server be rolled back (it puts back no copy): its sessions find
/// their copies as they left them. Run as the server starts; never writes over a folder.
pub fn name_copies_by_identifier(channels: &Path) {
    let Ok(folders) = std::fs::read_dir(channels) else { return };
    for folder in folders.flatten() {
        rename_keeping_links(&folder.path().join("copies"), place_named_by_identifier, |kind| kind.is_dir());
    }
}

/// `name` (a file of `prefix`, then the number of a record of `kind`, then what follows it: `channel-4`, `4.pub`) with
/// the record named by its identifier where it still has the number it had before identifiers (see `renumber`); none if
/// it has none, or is no such name.
pub fn file_named_by_identifier(name: &str, prefix: &str, kind: polybius_protocol::Kind) -> Option<String> {
    let rest = name.strip_prefix(prefix)?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let number: i64 = rest[..digits].parse().ok().filter(|n| *n != 0)?;
    let id = polybius_protocol::Id::of_number(kind, number);
    Some(format!("{prefix}{id}{}", &rest[digits..]))
}

/// Gives what the workspace keeps of each channel by its number outside its folder the name of its identifier (see
/// `file_named_by_identifier`): its picture (`avatars/channel-<n>`), its publication's deploy key and the hosts
/// it trusts (`keys/mirror/<n>`, `<n>.pub`, `<n>.known_hosts`), and each agent's lanes kept in it (`agents/<agent>/lanes/<n>`:
/// its local branches and worktrees' records, see `work::lanes`). A link keeps each old name, for the version before
/// this one, should the server be rolled back. Run as the server starts; never writes over a file.
pub fn name_channel_files_by_identifier(layout: &Layout) {
    use polybius_protocol::Kind::Channel;
    let file = |kind: &std::fs::FileType| kind.is_file();
    rename_keeping_links(&layout.avatars(), |name| file_named_by_identifier(name, "channel-", Channel), file);
    rename_keeping_links(&layout.mirror_keys(), |name| file_named_by_identifier(name, "", Channel), file);
    let Ok(agents) = std::fs::read_dir(layout.agents()) else { return };
    for agent in agents.flatten().filter(|a| a.file_type().is_ok_and(|t| t.is_dir())) {
        let folder = |kind: &std::fs::FileType| kind.is_dir();
        rename_keeping_links(&agent.path().join("lanes"), |name| file_named_by_identifier(name, "", Channel), folder);
    }
}

/// Gives what the installation keeps of each person and agent, and of each workspace, by its number the name of its
/// identifier (see `file_named_by_identifier`): their pictures (`avatars/<n>` in the data folder), their keys for
/// signing commits (`keys/signing/<n>`, `<n>.pub`, and those rotated away, `retired/<n>-<when>.pub`), and each
/// workspace's key for its publications (`keys/mirror/workspace-<n>`). A link keeps each old name, for the version
/// before this one, should the server be rolled back. Run as the server starts; never writes over a file.
pub fn name_people_files_by_identifier(layout: &Layout) {
    use polybius_protocol::Kind::{User, Workspace};
    let file = |kind: &std::fs::FileType| kind.is_file();
    rename_keeping_links(&layout.people_avatars(), |name| file_named_by_identifier(name, "", User), file);
    let signing = layout.signing_keys();
    rename_keeping_links(&signing, |name| file_named_by_identifier(name, "", User), file);
    rename_keeping_links(&signing.join("retired"), |name| file_named_by_identifier(name, "", User), file);
    rename_keeping_links(&layout.mirror_keys(), |name| file_named_by_identifier(name, "workspace-", Workspace), file);
}

/// Renames each entry of `folder` that `real` takes (never a link) to the name `renamed` gives it, unless something has
/// that name already, leaving a link at its old name (for the version before this one).
pub(crate) fn rename_keeping_links(folder: &Path, renamed: impl Fn(&str) -> Option<String>, real: impl Fn(&std::fs::FileType) -> bool) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_real = entry.file_type().is_ok_and(|t| !t.is_symlink() && real(&t));
        let Some(renamed) = renamed(&name).filter(|_| is_real) else { continue };
        let to = folder.join(&renamed);
        if std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        match std::fs::rename(entry.path(), &to) {
            Ok(()) => {
                if let Err(e) = std::os::unix::fs::symlink(&renamed, entry.path()) {
                    tracing::warn!("Could not keep {}'s old name as a link: {e}", to.display());
                }
            }
            Err(e) => tracing::warn!("Could not name {} by its identifier: {e}", entry.path().display()),
        }
    }
}

/// What a data folder's `layout.json` says, if it has one that can be read.
pub fn read_record(data: &Path) -> Option<Recorded> {
    let bytes = std::fs::read(data.join(RECORD)).ok()?;
    let recorded: Recorded = serde_json::from_slice(&bytes).ok()?;
    let known = [VERSION_SINGLE, VERSION_INSTALLED].contains(&recorded.version) && !recorded.program.as_os_str().is_empty();
    known.then_some(recorded)
}

/// Writes a data folder's `layout.json` (a temporary file beside it first, then renamed over it).
pub fn write_record(data: &Path, recorded: &Recorded) -> std::io::Result<()> {
    let part = data.join(format!(".{RECORD}.part"));
    std::fs::write(&part, serde_json::to_vec_pretty(recorded).map_err(std::io::Error::other)?)?;
    std::fs::rename(&part, data.join(RECORD))
}

/// The layout in words, for `polybius layout`: where the workspace's data and the program are.
pub fn described(layout: &Layout) -> String {
    let data = format!("The workspace's data is in {} (the workspace in {}).", layout.data().display(), layout.root().display());
    let r = layout.roots();
    if !r.installed {
        return format!("{data}\nIts program, keys, settings and logs are in {}.", layout.home().display());
    }
    format!(
        "{data}\nIts keys and terminals are in the data folder too.\nIts program is in {}, its settings in {}, its caches \
         in {}, its logs in {}, its sockets in {}.",
        r.program.display(),
        r.config.display(),
        r.cache.display(),
        r.logs.display(),
        r.run.display()
    )
}

/// Guards a workspace before it opens: a data folder whose `layout.json` says its workspace is there, but whose database
/// is not, is never given a new, empty one (it was moved, or lost: it is restored from a backup instead).
pub fn guard(layout: &Layout) -> Result<(), String> {
    // (The record names the installation's first workspace: one made after it has no database until it is made.)
    let recorded = read_record(layout.data()).is_some_and(|r| r.workspace == layout.workspace());
    if recorded && !layout.database().exists() {
        return Err(format!(
            "The workspace's database is not in {}, though {} says the workspace is there: Polybius does not make an \
             empty one. Put it back, or restore a backup (`polybius restore`).",
            layout.database().display(),
            layout.data().join(RECORD).display()
        ));
    }
    Ok(())
}

/// Notes in the data folder that its workspace is there, once its database is (see `guard`).
pub fn note_established(layout: &Layout) -> std::io::Result<()> {
    if read_record(layout.data()).is_none() && layout.database().exists() {
        write_record(layout.data(), &layout.record())?;
    }
    Ok(())
}

#[cfg(test)]
fn build_folder() -> Option<PathBuf> {
    Some(std::env::temp_dir().join(format!("polybius-build-test-{}", std::process::id())))
}

#[cfg(not(test))]
fn build_folder() -> Option<PathBuf> {
    let given = std::env::var_os("POLYBIUS_BUILD").filter(|b| !b.is_empty()).map(PathBuf::from);
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    let folder = given.or_else(|| home.map(|h| h.join("polybius-build")))?;
    std::path::absolute(folder).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use polybius_protocol::{ChannelKind, Kind};

    use super::*;
    use crate::ids::{m, u};



    /// The channel the tests number `id` (see `ids::c`), named `slug`, of `kind`.
    pub(crate) fn channel(id: i64, slug: &str, kind: ChannelKind) -> Channel {
        let mut channel: Channel = serde_json::from_value(serde_json::json!({
            "id": crate::ids::c(id), "kind": "channel", "name": slug, "topic": "", "created_by": u(1), "created_at": 0,
            "members": [],
        }))
        .unwrap();
        channel.kind = kind;
        channel
    }

    #[test]
    fn copies_named_by_number_come_to_their_threads_identifiers() {
        use polybius_protocol::{Id, Kind};
        let (c, t) = (Id::of_number(Kind::Channel, 3), Id::of_number(Kind::Message, 42));
        let named = |name: &str| place_named_by_identifier(name);
        assert_eq!(named("claude@3-42"), Some(format!("claude@{c}-{t}")));
        assert_eq!(named("claude@3-42-kept-1700"), Some(format!("claude@{c}-{t}-kept-1700")));
        assert_eq!(named("agent_copy_for:3@3-42"), Some(format!("agent_copy_for:3@{c}-{t}")));
        assert_eq!(named("claude@3-0"), Some(format!("claude@{c}-0")));
        assert_eq!(named(&format!("claude@3-{t}")), Some(format!("claude@{c}-{t}")));
        // (The shared copy, its build cache, one set aside, what has its name, and what is no copy's.)
        for kept in ["claude", "claude@cache", "claude@kept-1700", &format!("claude@{c}-0"), &format!("claude@{c}-{t}"), "claude@3-42-x"] {
            assert_eq!(named(kept), None, "{kept}");
        }

        let channels = std::env::temp_dir().join(format!("polybius-copies-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&channels);
        let copies = channels.join("c1").join("copies");
        std::fs::create_dir_all(copies.join("claude@3-42")).unwrap();
        std::fs::create_dir_all(copies.join("claude@cache")).unwrap();
        name_copies_by_identifier(&channels);
        assert!(copies.join(format!("claude@{c}-{t}")).is_dir());
        // (Its old name a link to it, for the version before this one.)
        let kept = copies.join("claude@3-42");
        assert!(std::fs::symlink_metadata(&kept).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::canonicalize(&kept).unwrap(), std::fs::canonicalize(copies.join(format!("claude@{c}-{t}"))).unwrap());
        name_copies_by_identifier(&channels);
        assert!(std::fs::symlink_metadata(&kept).unwrap().file_type().is_symlink(), "and run again, nothing changes");
        assert!(copies.join("claude@cache").is_dir());
        let _ = std::fs::remove_dir_all(&channels);
    }

    /// What the workspace keeps of a channel by its number outside its folder (its picture, its publication's keys)
    /// takes its identifier's name as the server starts, its old name a link to it, once.
    #[test]
    fn a_channel_s_picture_and_keys_are_named_by_its_identifier() {
        let c4 = crate::ids::c(4);
        assert_eq!(file_named_by_identifier("channel-4", "channel-", Kind::Channel), Some(format!("channel-{c4}")));
        assert_eq!(file_named_by_identifier("4.known_hosts", "", Kind::Channel), Some(format!("{c4}.known_hosts")));
        for kept in ["channel-0", "workspace-1", &format!("channel-{c4}"), "channel-", ".new-4-77"] {
            assert_eq!(file_named_by_identifier(kept, "channel-", Kind::Channel), None, "{kept}");
            assert_eq!(file_named_by_identifier(kept, "", Kind::Channel), None, "{kept}");
        }

        let data = std::env::temp_dir().join(format!("polybius-channel-files-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = Layout::within(&data);
        std::fs::create_dir_all(layout.avatars()).unwrap();
        std::fs::create_dir_all(layout.mirror_keys()).unwrap();
        std::fs::write(layout.avatars().join("channel-4"), "picture").unwrap();
        for name in ["4", "4.pub", "workspace-1"] {
            std::fs::write(layout.mirror_keys().join(name), name).unwrap();
        }
        let lanes = layout.agents().join("claude/lanes");
        std::fs::create_dir_all(lanes.join("4")).unwrap();
        std::fs::write(lanes.join("4/lanes.bundle"), "branches").unwrap();
        name_channel_files_by_identifier(&layout);
        name_channel_files_by_identifier(&layout);
        assert_eq!(std::fs::read_to_string(layout.avatars().join(format!("channel-{c4}"))).unwrap(), "picture");
        assert_eq!(std::fs::read_to_string(layout.mirror_keys().join(format!("{c4}.pub"))).unwrap(), "4.pub");
        assert_eq!(std::fs::read_to_string(layout.mirror_keys().join(c4.as_str())).unwrap(), "4");
        // (Its old name a link to it, for the version before this one; what is no channel's stays as it is.)
        assert!(std::fs::symlink_metadata(layout.mirror_keys().join("4")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(layout.mirror_keys().join("4")).unwrap(), "4");
        assert!(std::fs::symlink_metadata(layout.mirror_keys().join("workspace-1")).unwrap().file_type().is_file());
        // An agent's lanes in it, the folder named by its identifier.
        assert_eq!(std::fs::read_to_string(lanes.join(c4.as_str()).join("lanes.bundle")).unwrap(), "branches");
        assert!(std::fs::symlink_metadata(lanes.join("4")).unwrap().file_type().is_symlink());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// What the installation keeps of a person or a workspace by its number (a picture, keys) takes its identifier's
    /// name as the server starts, its old name a link to it, once.
    #[test]
    fn a_person_s_picture_and_keys_and_a_workspace_s_key_are_named_by_their_identifiers() {
        let (ada, here) = (u(1), crate::ids::w(1));
        let data = std::env::temp_dir().join(format!("polybius-people-files-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = Layout::within(&data);
        let signing = layout.signing_keys();
        for folder in [layout.people_avatars(), signing.join("retired"), layout.mirror_keys()] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(layout.people_avatars().join("1"), "picture").unwrap();
        for name in ["1", "1.pub", "allowed_signers"] {
            std::fs::write(signing.join(name), name).unwrap();
        }
        std::fs::write(signing.join("retired/1-1700.pub"), "retired").unwrap();
        std::fs::write(layout.mirror_keys().join("workspace-1"), "deploy").unwrap();
        name_people_files_by_identifier(&layout);
        name_people_files_by_identifier(&layout);
        assert_eq!(std::fs::read_to_string(layout.people_avatars().join(ada.as_str())).unwrap(), "picture");
        assert_eq!(std::fs::read_to_string(signing.join(ada.as_str())).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(signing.join(format!("{ada}.pub"))).unwrap(), "1.pub");
        assert_eq!(std::fs::read_to_string(signing.join(format!("retired/{ada}-1700.pub"))).unwrap(), "retired");
        assert_eq!(std::fs::read_to_string(layout.mirror_keys().join(format!("workspace-{here}"))).unwrap(), "deploy");
        // (Each old name a link to it, for the version before this one; what is no one's stays as it is.)
        for old in [layout.people_avatars().join("1"), signing.join("1.pub"), layout.mirror_keys().join("workspace-1")] {
            assert!(std::fs::symlink_metadata(&old).unwrap().file_type().is_symlink(), "{}", old.display());
        }
        assert!(std::fs::symlink_metadata(signing.join("allowed_signers")).unwrap().file_type().is_file());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A channel's folder in the workspace's, followed by `rest`: `channels/<folder><rest>`.
    fn c(id: i64, rest: &str) -> String {
        format!("channels/{}{rest}", channel_folder(crate::ids::c(id)))
    }

    #[test]
    fn the_layout_puts_each_thing_in_its_place() {
        let (home, data) = (PathBuf::from("/home/ada/.polybius"), PathBuf::from("/home/ada/polybius"));
        let layout = Layout::new(&home, &data, "atlas", "claude");
        let w = |name: &str| data.join("workspaces/atlas").join(name);
        let h = |name: &str| home.join(name);
        let design = channel(7, "design", ChannelKind::Channel);
        let nine = m(9);
        assert_eq!(layout.root(), data.join("workspaces/atlas"));
        for (path, expected) in [
            (layout.lock(), data.join(".lock")),
            (layout.ignore_file(), data.join(".gitignore")),
            (layout.accounts(), data.join("accounts.db")),
            (layout.people_avatars(), data.join("avatars")),
            (layout.database(), w("workspace.db")),
            (layout.database_log(), w("workspace.db-wal")),
            (layout.database_index(), w("workspace.db-shm")),
            (layout.files(), w("files")),
            (layout.avatars(), w("avatars")),
            (layout.repository(crate::ids::c(7)), w(&c(7, "/repository.git"))),
            (layout.channels(), w("channels")),
            (layout.channel(&design).unwrap(), w(&c(7, ""))),
            (layout.channel_data(&design).unwrap(), w(&c(7, "/data"))),
            (layout.instructions(), w("AGENTS.md")),
            (layout.instructions_history(), w("instructions-history")),
            (layout.push_key(), h("keys/push.key")),
            (layout.keys(), h("keys")),
            (layout.signing_keys(), h("keys/signing")),
            (layout.environment(), h("env")),
            (layout.command_socket(), h("run/polybius.sock")),
            (layout.update_record(), h("update.json")),
            (layout.update_log(), h("logs/update.log")),
            (layout.database_copies(), w("backups")),
            (layout.terminals(), h("terminals")),
            (layout.models(), h("models")),
            (layout.agent(), w("agents/claude")),
            (layout.agent_home(), w("agents/claude/home")),
            (layout.agent_tmp(), w("agents/claude/home/tmp")),
            (layout.proposals(), w("agents/claude/home/proposals")),
            (layout.proposal(), w("agents/claude/home/proposals/AGENTS.md")),
            (layout.outgoing(3), w("agents/claude/outgoing/3.bundle")),
            (layout.copy_of(&design, None), w(&c(7, "/copies/claude"))),
            (layout.copy_of(&design, Some((crate::ids::c(4), Some(nine)))), w(&c(7, &format!("/copies/claude@{}-{nine}", crate::ids::c(4))))),
            (layout.copy_aside(&design, None, 19), w(&c(7, "/copies/claude@kept-19"))),
            (layout.copy_aside(&design, Some((crate::ids::c(4), None)), 19), w(&c(7, &format!("/copies/claude@{}-0-kept-19", crate::ids::c(4))))),
            (layout.cache_of(&design), w(&c(7, "/copies/claude@cache"))),
            (layout.channel_copies(&design), w(&c(7, "/copies"))),
            (layout.claude_settings(), w("agents/claude/claude-settings.json")),
            (layout.build_slot(), h("build-slot")),
            (layout.build_lock(), h("run/build.lock")),
            (layout.request_sockets(), h("run/agent")),
            (layout.session_sockets(u(5)), h(&format!("run/agent/session-{}", u(5)))),
            (layout.agent_session(), w("agents/claude/session")),
            (layout.agent_inbox(), w("agents/claude/inbox/session")),
            (layout.job_sockets(), h("run/jobs")),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(layout.channel(&channel(8, "direct", ChannelKind::Direct)), None);
        assert_eq!(layout.channel_data(&channel(9, "renamed", ChannelKind::Channel)), Some(w(&c(9, "/data"))));
        // (`POLYBIUS_AGENT_CLAUDE_CONFIG` aside, which no test sets.)
        if std::env::var("POLYBIUS_AGENT_CLAUDE_CONFIG").is_err() {
            assert_eq!(layout.claude_config(), w("agents/claude/home/.claude"));
        }
        assert_eq!(layout.build(), Some(std::env::temp_dir().join(format!("polybius-build-test-{}", std::process::id()))));
        assert_eq!(
            layout.agent_folders(),
            vec![
                w("agents/claude/home"),
                w("agents/claude/home/proposals"),
                w("agents/claude/home/tmp"),
                w("agents/claude/outgoing"),
                w("agents/claude/inbox/session")
            ]
        );
        assert_eq!(
            layout.chore_folders(&w(&c(7, "/copies/claude"))),
            vec![w("agents/claude"), w(&c(7, "/copies"))]
        );
        assert_eq!(layout.chore_folders(&w(&c(7, "/copies"))), vec![w("agents/claude"), w(&c(7, "/copies"))]);
        assert_eq!(layout.chore_folders(&w(&c(7, "/data"))), vec![w("agents/claude")]);
        assert_eq!(layout.chore_folders(&w("agents/claude/home")), vec![w("agents/claude")]);
        assert_eq!(layout.base_of(&h("build-slot")), home.as_path());
        assert_eq!(layout.base_of(&w("files")), layout.root());
        assert_eq!(layout.base_of(&data.join(".lock")), data.as_path());
        assert!(layout.overlaps(&data) && layout.overlaps(&w("files")) && layout.overlaps(Path::new("/home/ada")));
        assert!(layout.overlaps(&h("keys")) && layout.overlaps(&home));
        assert!(!layout.overlaps(&h("build")) && !layout.overlaps(&h("build/target")));
        assert!(layout.overlaps(&h("build-2")));
        assert!(!layout.overlaps(Path::new("/home/ada/polybius-2")) && !layout.overlaps(Path::new("/home/ada/other")));
        assert_eq!(layout.private_folders(), vec![data.clone(), home.clone()]);
        assert_eq!(layout.hidden_folders(), vec![data.clone(), home.clone()]);
        assert_eq!(layout.base_of(&h("logs/update.log")), home.as_path());
        assert_eq!(layout.home(), home.as_path());
        assert_eq!(layout.data(), data.as_path());
        assert_eq!((layout.workspace(), layout.first_agent()), ("atlas", "claude"));
        assert_eq!(Layout::from_record(&data, &layout.record()), layout);
        // A workspace kept whole in one folder (a development checkout's): its program's folder in it.
        let whole = Layout::within("/srv/space");
        assert_eq!(whole, Layout::new("/srv/space/.polybius", "/srv/space", "main", "claude"));
    }

    #[test]
    fn another_agent_has_its_own_folders() {
        let (home, data) = (PathBuf::from("/home/ada/.polybius"), PathBuf::from("/home/ada/polybius"));
        let w = |name: &str| data.join("workspaces/atlas").join(name);
        let design = channel(7, "design", ChannelKind::Channel);
        let nine = m(9);
        let first = Layout::new(&home, &data, "atlas", "claude");
        let aria = first.for_agent(Some("aria"));
        assert_eq!(aria.other_agent(), Some("aria"));
        assert_eq!(aria.for_agent(None), first);
        for (path, expected) in [
            (aria.agent(), w("agents/aria")),
            (aria.agent_home(), w("agents/aria/home")),
            (aria.claude_config(), w("agents/aria/home/.claude")),
            (aria.agent_tmp(), w("agents/aria/home/tmp")),
            (aria.proposals(), w("agents/aria/home/proposals")),
            (aria.outgoing(3), w("agents/aria/outgoing/3.bundle")),
            (aria.copy_of(&design, None), w(&c(7, "/copies/aria"))),
            (aria.copy_of(&design, Some((crate::ids::c(4), Some(nine)))), w(&c(7, &format!("/copies/aria@{}-{nine}", crate::ids::c(4))))),
            (aria.copy_aside(&design, None, 19), w(&c(7, "/copies/aria@kept-19"))),
            (aria.cache_of(&design), w(&c(7, "/copies/aria@cache"))),
            (aria.agent_session(), w("agents/aria/session")),
            (aria.agent_inbox(), w("agents/aria/inbox/session")),
            (aria.claude_settings(), w("agents/aria/claude-settings.json")),
            // (What is the workspace's is the same for every agent: the build slot is shared.)
            (aria.database(), first.database()),
            (aria.repository(crate::ids::c(7)), first.repository(crate::ids::c(7))),
            (aria.channel_copies(&design), first.channel_copies(&design)),
            (aria.build_slot(), first.build_slot()),
            (aria.build_lock(), first.build_lock()),
            (aria.request_sockets(), first.request_sockets()),
            (aria.instructions(), first.instructions()),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(
            aria.agent_folders(),
            vec![
                w("agents/aria/home"),
                w("agents/aria/home/proposals"),
                w("agents/aria/home/tmp"),
                w("agents/aria/outgoing"),
                w("agents/aria/inbox/session")
            ]
        );
        assert_eq!(aria.chore_folders(&w(&c(7, "/copies/aria"))), vec![w("agents/aria"), w(&c(7, "/copies"))]);
        // The first agent's folder is beside it, and the record names the first agent whichever agent the layout is for.
        assert_eq!(first.agent(), w("agents/claude"));
        assert_eq!(aria.record(), first.record());
    }

    #[test]
    fn every_agents_build_folders_are_found() {
        let data = std::env::temp_dir().join(format!("polybius-layout-builds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = Layout::within(&data);
        let (design, notes) = (channel(7, "design", ChannelKind::Channel), channel(8, "notes", ChannelKind::Channel));
        let aria = layout.for_agent(Some("aria"));
        for folder in [
            layout.cache_of(&notes),
            layout.copy_of(&notes, None),
            aria.cache_of(&design),
            aria.copy_of(&design, None),
            aria.copy_of(&design, Some((crate::ids::c(4), None))),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let found: Vec<(String, PathBuf)> = aria.copy_build_folders();
        assert_eq!(
            found,
            vec![
                // (By their folders' names: #notes's before #design's.)
                (channel_folder(crate::ids::c(8)), layout.cache_of(&notes)),
                (channel_folder(crate::ids::c(7)), aria.cache_of(&design)),
                (channel_folder(crate::ids::c(8)), layout.copy_of(&notes, None).join("target")),
                (channel_folder(crate::ids::c(7)), aria.copy_of(&design, None).join("target")),
            ]
        );
        assert_eq!(layout.copy_build_folders(), found, "the same, whichever agent asks");
        // A session's own copies are found by the place its process began in, for its agent alone.
        assert_eq!(aria.session_own_copies((crate::ids::c(4), None)), vec![aria.copy_of(&design, Some((crate::ids::c(4), None)))]);
        assert!(layout.session_own_copies((crate::ids::c(4), None)).is_empty());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_data_folder_says_what_it_holds() {
        let root = std::env::temp_dir().join(format!("polybius-layout-found-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Some(Roots::single(root.join("home")));
        // A new data folder: its program in the folder given, its workspace and agent named as new ones are.
        let new = root.join("new");
        let found = Layout::found_with(new.clone(), home.clone());
        assert_eq!((found.home(), found.data()), (root.join("home").as_path(), new.as_path()));
        assert!(crate::ids::is_id(found.workspace()) && found.first_agent() == default_agent());
        // One with something else in it (its lock, say): a new one all the same.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(".lock"), b"").unwrap();
        assert_eq!(Layout::found_with(other.clone(), home.clone()).data(), other.as_path());
        // Recorded: as it says (its program's folder recorded, not the one given).
        let recorded = root.join("recorded");
        let layout = Layout::new(root.join("elsewhere"), &recorded, "atlas", "claude");
        std::fs::create_dir_all(&recorded).unwrap();
        write_record(&recorded, &layout.record()).unwrap();
        assert_eq!(Layout::found_with(recorded.clone(), home.clone()), layout);
        // A data folder with its workspace and no record (restored, say): its one workspace and agent.
        let restored = root.join("restored");
        std::fs::create_dir_all(restored.join("workspaces/atlas/agents/ada")).unwrap();
        assert_eq!(Layout::found_with(restored.clone(), home), Layout::new(root.join("home"), &restored, "atlas", "ada"));
        // No program's folder given: `.polybius` in the data folder.
        assert_eq!(Layout::found_with(new.clone(), None).home(), new.join(".polybius").as_path());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// An installation's six roots under a prefix (`/tmp/pfx/opt/polybius` and the others), as its mark gives them.
    fn installed(prefix: &Path) -> program::Install {
        program::Install {
            program: prefix.join("opt/polybius"),
            config: prefix.join("etc/polybius"),
            data: prefix.join("var/lib/polybius"),
            cache: prefix.join("var/cache/polybius"),
            logs: prefix.join("var/log/polybius"),
            run: prefix.join("run/polybius"),
            user: Some("polybius".into()),
        }
    }

    #[test]
    fn an_installation_keeps_each_thing_in_its_root() {
        let prefix = PathBuf::from("/tmp/pfx");
        let install = installed(&prefix);
        let layout = Layout::with_roots(Roots::of(&install), &install.data, "atlas", "claude");
        let (p, data) = (|n: &str| install.program.join(n), install.data.clone());
        for (path, expected) in [
            (layout.environment(), install.config.join("env")),
            (layout.keys(), data.join("keys")),
            (layout.push_key(), data.join("keys/push.key")),
            (layout.secrets_key(), data.join("keys/secrets.key")),
            (layout.terminals(), data.join("terminals")),
            (layout.update_record(), data.join("update.json")),
            (layout.models(), install.cache.join("models")),
            (layout.browser(), install.cache.join("browser")),
            (layout.update_log(), install.logs.join("update.log")),
            (layout.command_socket(), install.run.join("polybius.sock")),
            (layout.request_sockets(), install.run.join("agent")),
            (layout.job_sockets(), install.run.join("jobs")),
            (layout.build_lock(), install.run.join("build.lock")),
            (layout.build_slot(), p("build-slot")),
            (layout.database(), data.join("workspaces/atlas/workspace.db")),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(layout.home(), install.program.as_path());
        // Every root is Polybius's own (but where it builds its updates), and private; containers never see one but the
        // program's, which holds only programs.
        for own in [&install.config, &install.cache, &install.logs, &install.run, &install.program, &data] {
            assert!(layout.overlaps(own) && layout.overlaps(&own.join("x")), "{}", own.display());
        }
        assert!(layout.overlaps(&prefix.join("etc")), "holds the settings");
        assert!(!layout.overlaps(&install.cache.join("build")) && !layout.overlaps(&prefix.join("etc/other")));
        let private = vec![data.clone(), install.program.clone(), install.config.clone(), install.cache.clone()];
        let private = [private, vec![install.logs.clone(), install.run.clone()]].concat();
        assert_eq!(layout.private_folders(), private);
        assert!(!layout.hidden_folders().contains(&install.program) && layout.hidden_folders().contains(&install.config));
        assert_eq!(layout.base_of(&install.config.join("env")), install.config.as_path());
        assert_eq!(layout.base_of(&data.join("keys/push.key")), data.as_path());
        // Its record says version 3, naming the program's folder only; version 2's names it `home`, as before.
        let record = layout.record();
        assert_eq!((record.version, record.program.as_path()), (3, install.program.as_path()));
        let written = serde_json::to_value(&record).unwrap();
        assert_eq!(written["program"], serde_json::json!(install.program));
        assert!(written.get("home").is_none());
        let single = Layout::new("/home/ada/.polybius", "/home/ada/polybius", "atlas", "claude").record();
        let written = serde_json::to_value(&single).unwrap();
        assert_eq!((written["version"].as_u64(), written["home"].as_str()), (Some(2), Some("/home/ada/.polybius")));
        assert!(written.get("program").is_none());
    }

    #[test]
    fn each_kind_of_installation_is_found_from_its_record() {
        let root = std::env::temp_dir().join(format!("polybius-layout-modes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Development: no mark, no record: everything in the data folder's `.polybius`.
        let dev = root.join("data");
        let found = Layout::found_with(dev.clone(), None);
        assert_eq!(found.roots(), &Roots::single(dev.join(".polybius")));
        assert_eq!(found.command_socket(), dev.join(".polybius/run/polybius.sock"));
        // Today's program folder, its mark empty, its record version 2: as it always was.
        let (home, data) = (root.join("user/.polybius"), root.join("user/polybius"));
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(home.join(program::MARK), b"").unwrap();
        std::fs::write(
            data.join(RECORD),
            serde_json::to_vec(&serde_json::json!({"version": 2, "home": home, "workspace": "atlas", "agent": "claude"}))
                .unwrap(),
        )
        .unwrap();
        let today = Layout::found_with(data.clone(), None);
        assert_eq!(today, Layout::new(&home, &data, "atlas", "claude"));
        assert_eq!((today.environment(), today.keys()), (home.join("env"), home.join("keys")));
        assert_eq!((today.update_log(), today.models()), (home.join("logs/update.log"), home.join("models")));
        assert_eq!(read_record(&data).unwrap().version, 2);
        // An installation under a prefix: the JSON mark gives its roots, its record (version 3) its program's folder.
        let install = installed(&root.join("pfx"));
        std::fs::create_dir_all(&install.program).unwrap();
        std::fs::create_dir_all(&install.data).unwrap();
        program::write_mark(&install).unwrap();
        let layout = Layout::with_roots(Roots::of(&install), &install.data, "atlas", "claude");
        write_record(&install.data, &layout.record()).unwrap();
        let found = Layout::found_with(install.data.clone(), None);
        assert_eq!(found, layout);
        assert_eq!(found.environment(), install.config.join("env"));
        // Not recorded yet: the roots given.
        let fresh = root.join("fresh");
        assert_eq!(Layout::found_with(fresh, Some(Roots::of(&install))).roots(), &Roots::of(&install));
        // A record of an unknown version, or naming no program, is not read.
        std::fs::write(data.join(RECORD), br#"{"version": 4, "program": "/x", "workspace": "a", "agent": "b"}"#).unwrap();
        assert!(read_record(&data).is_none());
        std::fs::write(data.join(RECORD), br#"{"version": 2, "workspace": "a", "agent": "b"}"#).unwrap();
        assert!(read_record(&data).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_recorded_workspace_without_its_database_is_never_made_anew() {
        let root = std::env::temp_dir().join(format!("polybius-layout-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::new(root.join("home"), root.join("data"), "main", "claude");
        layout.establish().unwrap();
        // New: nothing recorded yet, so it opens (and makes its database).
        assert!(guard(&layout).is_ok());
        note_established(&layout).unwrap();
        assert!(read_record(layout.data()).is_none(), "not recorded before its database is there");
        std::fs::write(layout.database(), b"").unwrap();
        note_established(&layout).unwrap();
        assert_eq!(read_record(layout.data()), Some(layout.record()));
        assert!(guard(&layout).is_ok());
        std::fs::remove_file(layout.database()).unwrap();
        assert!(guard(&layout).unwrap_err().contains("does not make an empty one"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folders_are_named_by_identifiers_that_never_change() {
        // A channel's: its identifier, which for a channel of before identifiers is the name its folder had then
        // (made from its number alone), so that no folder moves.
        let before = |n: i64| polybius_protocol::Id::made_from(&format!("polybius channel {n}")).to_string();
        assert_eq!(channel_folder(crate::ids::c(7)), before(7));
        assert_ne!(channel_folder(crate::ids::c(7)), channel_folder(crate::ids::c(8)));
        let drawn = crate::ids::new();
        for name in [channel_folder(drawn), channel_folder(crate::ids::c(1 << 40))] {
            assert!(crate::ids::is_id(&name), "{name}");
        }
        assert_eq!(channel_folder(drawn), drawn.as_str());
    }
}
