//! Where Polybius keeps everything on disk: one `Layout`, the single source of every path the server uses (the
//! database, the repositories, the attachments, the agent's folders, the sockets, the update's record, the program and
//! its web client). Nothing else in the server joins a name onto a folder of its own to find one of these: it asks the
//! layout, so a change of layout changes them all in one place.
//!
//! The program is in its own folder, `~/.polybius/` (`bin/`, `web/`, `env`, `keys/`, `logs/`, `build/`, `run/`,
//! `terminals/`: see `program`), and the data in another, `~/polybius/`, each workspace in `workspaces/<workspace>/`
//! there: its `workspace.db`, `AGENTS.md`, `instructions-history/`, `files/`, `avatars/`, `folders/`, `.removed/`, each
//! agent's folder in `agents/<agent>/` (`home/`, `sessions/`, `inbox/`, `outgoing/`, `claude-settings.json`) and each
//! channel's in `channels/<slug>/` (`repository.git`, `data/`, `copies/<agent>`, its resident sessions' own
//! `copies/<agent>@<channel>-<thread>`, their build cache `copies/<agent>@cache`). The data folder's `layout.json` says
//! which workspace and which program's folder are its own (see `Recorded`).
//!
//! A data folder's layout is found from what is in it (`Layout::found_in`).

pub mod program;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use polybius_protocol::{Channel, Id};
use serde::{Deserialize, Serialize};

use crate::jobs::{Place, Seat};

/// The data folder, unless `POLYBIUS_DATA` says otherwise (and Polybius is not installed: see `program::default_data`).
pub const DEFAULT_DATA: &str = "data";
/// The web client's build (`trunk build` in `crates/web`), unless `POLYBIUS_WEB` says otherwise.
const DEFAULT_WEB: &str = "crates/web/dist";
/// The file in a data folder that says what it holds (see `Recorded`).
pub const RECORD: &str = "layout.json";
/// The version `RECORD` gives the layout.
const VERSION: u32 = 2;
/// The database a data folder kept at its top before workspaces had folders of their own: never opened (see
/// `Layout::found_in`).
const FORMER_DATABASE: &str = "polybius.db";
/// A workspace's folder name when nothing names it (a new workspace with no `POLYBIUS_WORKSPACE_NAME`).
const DEFAULT_WORKSPACE: &str = "main";
/// The agent's folder name when nothing names it (its username's default, see `agents::USERNAME`).
const DEFAULT_AGENT: &str = "claude";

/// The server's binary, as it was started.
static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Where a workspace and the program that serves it are on disk: the program in `home`, the data in `data`, the
/// workspace in `root`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The program's folder (`~/.polybius`).
    home: PathBuf,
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
/// folder that says so and has no database is never given an empty one: see `guard`). Anything else an earlier
/// `layout.json` holds is left unread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    /// The layout's version (2).
    pub version: u32,
    /// The program's folder.
    pub home: PathBuf,
    /// The workspace's folder name.
    pub workspace: String,
    /// The first agent's folder name.
    pub agent: String,
}

/// A name as a folder's: lowercase letters, digits and hyphens, at most 48 characters (none if nothing is left).
pub fn folder_slug(name: &str) -> Option<String> {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(48).collect();
    let slug = slug.trim_end_matches('-').to_owned();
    (!slug.is_empty()).then_some(slug)
}

/// A new workspace's folder name: its name's (`POLYBIUS_WORKSPACE_NAME`, or `POLYBIUS_SPACE_NAME`), else `main`.
fn default_workspace() -> String {
    std::env::var("POLYBIUS_WORKSPACE_NAME")
        .or_else(|_| std::env::var("POLYBIUS_SPACE_NAME"))
        .ok()
        .and_then(|name| folder_slug(&name))
        .unwrap_or_else(|| DEFAULT_WORKSPACE.to_owned())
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

/// The folder name a channel's slug gives (every slug made from a display name can), else its number.
pub fn channel_folder_name(id: Id, slug: &str) -> String {
    let fits = !slug.is_empty() && !slug.starts_with('.') && !slug.contains(['/', '\0']) && slug.len() <= 255;
    if fits { slug.to_owned() } else { id.to_string() }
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
    /// The layout with the program in `home`, the data in `data`, the workspace in its folder `workspace` there, and
    /// the first agent's folder named `agent`.
    pub fn new(home: impl Into<PathBuf>, data: impl Into<PathBuf>, workspace: &str, agent: &str) -> Self {
        let data = data.into();
        let root = data.join("workspaces").join(workspace);
        Self { home: home.into(), data, root, workspace: workspace.to_owned(), agent: agent.to_owned(), other: None }
    }

    /// The layout of a workspace kept whole in the one folder `data`, as a development checkout's is (and a test's):
    /// the program's folder `.polybius` in it, the workspace `main`, the agent `claude`.
    #[cfg(test)]
    pub fn within(data: impl Into<PathBuf>) -> Self {
        let data = data.into();
        Self::new(data.join(program::FOLDER), data, DEFAULT_WORKSPACE, DEFAULT_AGENT)
    }

    /// The layout as a data folder's `layout.json` records it.
    pub fn from_record(data: impl Into<PathBuf>, recorded: &Recorded) -> Self {
        Self::new(&recorded.home, data, &recorded.workspace, &recorded.agent)
    }

    /// The layout of the workspace in the folder given, else in `POLYBIUS_DATA`, else in the default data folder
    /// (`~/polybius` once installed, `./data` otherwise: see `program::default_data`), as found there (`found_in`).
    pub fn from_folder(given: Option<PathBuf>) -> Result<Self, String> {
        let named = std::env::var("POLYBIUS_DATA").ok().filter(|d| !d.trim().is_empty()).map(PathBuf::from);
        Self::found_in(given.or(named).unwrap_or_else(program::default_data))
    }

    /// The layout of the workspace in the data folder `data`, from what is in it:
    /// - a `layout.json`: what it records;
    /// - a `workspaces/` folder holding one workspace (restored from a backup, say, without its `layout.json`): that
    ///   workspace, and its one agent;
    /// - anything else (a new workspace): the workspace and the agent named as new ones are (`POLYBIUS_WORKSPACE_NAME`,
    ///   `POLYBIUS_AGENT_USERNAME`).
    ///
    /// In the last two, the program's folder is the one given (`program::home_given`), else `.polybius` in the data
    /// folder (a development checkout). A data folder with a database at its top (`polybius.db`, as workspaces were
    /// once kept) and no `layout.json` is refused: nothing reads it any more, and no workspace is made beside it.
    pub fn found_in(data: impl Into<PathBuf>) -> Result<Self, String> {
        Self::found_with(data.into(), program::home_given())
    }

    /// `found_in`, with the program's folder given (if any).
    pub fn found_with(data: PathBuf, home: Option<PathBuf>) -> Result<Self, String> {
        if let Some(recorded) = read_record(&data) {
            return Ok(Self::from_record(data, &recorded));
        }
        if data.join(FORMER_DATABASE).is_file() {
            return Err(format!(
                "{} holds a database at its top ({FORMER_DATABASE}) and no {RECORD}: a workspace as Polybius once kept it, \
                 which this version does not read. Polybius does not start on it, nor make a new workspace beside it: \
                 name the data folder that holds `workspaces/` (--data, or POLYBIUS_DATA), or an empty one to restore a \
                 backup into (`polybius restore`).",
                data.display()
            ));
        }
        let home = home.unwrap_or_else(|| data.join(program::FOLDER));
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
            return Ok(Self::new(home, data, &workspace, &agent));
        }
        Ok(Self::new(home, data, &default_workspace(), &default_agent()))
    }

    /// The same layout with its folders made absolute and their links resolved where they are there, so the paths
    /// handed to other programs (the transcription command, the agent's container) work wherever they run.
    pub fn resolved(&self) -> std::io::Result<Self> {
        Ok(Self::new(absolute(&self.home)?, absolute(&self.data)?, &self.workspace, &self.agent).for_agent(self.other.as_deref()))
    }

    /// The data folder, which `--data` names (`~/polybius`).
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// The program's folder (`~/.polybius`).
    pub fn home(&self) -> &Path {
        &self.home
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
        Recorded { version: VERSION, home: self.home.clone(), workspace: self.workspace.clone(), agent: self.agent.clone() }
    }

    /// The workspace's root: the folder that holds it all (`workspaces/<workspace>` in the data folder). Every folder
    /// of the workspace is made real from it down (see `work::real_folders`), and the agent's files are opened from it
    /// (the agent's container shows a view of its own instead: see `work::view`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder of Polybius's own that holds `path`, to make its folders real from (see `work::real_folders`): the
    /// workspace's root, else the program's folder, else the data folder.
    pub fn base_of(&self, path: &Path) -> &Path {
        if path.starts_with(&self.root) {
            &self.root
        } else if path.starts_with(&self.home) {
            &self.home
        } else {
            &self.data
        }
    }

    /// The folders that must be there before the workspace opens: the data folder, the workspace's and the program's,
    /// with the program's `run`, `logs` and `keys` (the program's folder and the keys' only its user may open).
    pub fn establish(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let (home, data, root) = (&self.home, &self.data, &self.root);
        for (folder, private) in
            [(data, false), (root, false), (home, true), (&home.join("run"), true), (&home.join("logs"), false)]
        {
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
    /// folder given to an agent may be there. The data folder and the program's folder (but where it builds its
    /// updates).
    pub fn overlaps(&self, path: &Path) -> bool {
        overlap(path, &self.data) || (overlap(path, &self.home) && !path.starts_with(self.home.join("build")))
    }

    /// The folders no tool of the agent's that reads the server may read (see `server_read`): the data folder and the
    /// program's folder.
    pub fn private_folders(&self) -> Vec<PathBuf> {
        vec![self.data.clone(), self.home.clone()]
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

    /// Where the installation keeps the models it runs itself (the speech-to-text model's files, `whisper-base/`): in
    /// the program's folder.
    pub fn models(&self) -> PathBuf {
        self.home.join("models")
    }

    /// Where the installation keeps the headless browser its agents browse with (`engine/`, downloaded on first use)
    /// and its profile while it runs (`profile/`, emptied at each start): beside the models, for all its workspaces.
    pub fn browser(&self) -> PathBuf {
        self.home.join("browser")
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

    /// Where the conversations' project folders from before every channel was a repository are kept, each named by its
    /// channel's id (brought into their repositories at the start, then set aside in `.migrated/`).
    pub fn folders(&self) -> PathBuf {
        self.root.join("folders")
    }

    /// Where the channel `id` (its slug `slug`) has its hosted repository: `channels/<slug>/repository.git`.
    pub fn repository(&self, id: Id, slug: &str) -> PathBuf {
        self.channels().join(channel_folder_name(id, slug)).join("repository.git")
    }

    /// Where repositories that are no longer a channel's are set aside, for an admin of the server to find.
    pub fn removed(&self) -> PathBuf {
        self.root.join(".removed")
    }

    /// The folder of the channels' own directories (each holds its channel's repository).
    pub fn channels(&self) -> PathBuf {
        self.root.join(crate::channel_data::CHANNELS)
    }

    /// A channel's own directory, which holds everything about it outside the database (none for a direct
    /// conversation): its repository, its data folder and the agents' copies of it.
    pub fn channel(&self, channel: &Channel) -> Option<PathBuf> {
        crate::channel_data::channel_folder(&self.root, channel)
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

    /// The folder of Polybius's own keys (kept in the backups, never shown to an agent): the program's `keys/`.
    pub fn keys(&self) -> PathBuf {
        self.home.join("keys")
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

    /// The server's environment file, which its service reads (kept in the backups).
    pub fn environment(&self) -> PathBuf {
        self.home.join(program::ENV)
    }

    /// The command line's socket, while the server runs.
    pub fn command_socket(&self) -> PathBuf {
        self.home.join("run").join("polybius.sock")
    }

    /// What an update leaves for the server that comes after it.
    pub fn update_record(&self) -> PathBuf {
        self.home.join("update.json")
    }

    /// Where an earlier version kept the update's record (read when the new one is not there yet).
    pub fn earlier_update_record(&self) -> PathBuf {
        self.home.join("deploy.json")
    }

    /// The workspace's log, one Markdown file a day (`2026-11-22.md`, see `logbook`).
    pub fn logs(&self) -> PathBuf {
        self.root.join(crate::logbook::FOLDER)
    }

    /// The last update's log.
    pub fn update_log(&self) -> PathBuf {
        self.home.join("logs").join("update.log")
    }

    /// Where the web client's previews are served from, each in a folder of its own (see `previews`).
    pub fn previews(&self) -> PathBuf {
        self.home.join("previews")
    }

    /// The log of the last preview built.
    pub fn preview_log(&self) -> PathBuf {
        self.home.join("logs").join("preview.log")
    }

    /// Where an earlier version kept the update's log.
    pub fn earlier_update_log(&self) -> PathBuf {
        self.home.join("logs").join("deploy.log")
    }

    /// Where an update copies the database before it installs, when backups go nowhere.
    pub fn database_copies(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// Where the admins' terminals are kept while the server is stopped, and those that ended until an admin deletes
    /// them: each its scrollback and what is known of it (they may show secrets, so the folder is the server user's
    /// alone, and never in a backup). The admins' terminals are the server's, not a workspace's: in the program's
    /// folder.
    pub fn terminals(&self) -> PathBuf {
        self.home.join("terminals")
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

    /// The agent's folder: its home, its places' sessions and inboxes, where its bundles go (each shown where its view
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
    /// files, where its bundles go, its places' sessions and inboxes.
    pub fn agent_folders(&self) -> Vec<PathBuf> {
        vec![
            self.agent_home(),
            self.proposals(),
            self.agent_tmp(),
            self.agent().join("outgoing"),
            self.sessions(),
            self.session_inboxes(),
        ]
    }

    // The agent's copies of the channels' repositories.

    /// Where the agent's copy of `channel` is, in the channel's folder: its shared one (`session` none), `copies/<agent>`,
    /// or a resident session's own, for that session's place, `copies/<agent>@<channel>-<thread>`.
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

    /// The folder of the agents' copies of a channel, in its channel folder (by its number, should it have none of its
    /// own): every agent's, with their build caches and those set aside (removed whole when the channel is deleted,
    /// see `work::forget_copies`).
    pub fn channel_copies(&self, channel: &Channel) -> PathBuf {
        let own = self.channel(channel).unwrap_or_else(|| self.channels().join(channel.id.to_string()));
        own.join("copies")
    }

    /// A resident session's own copies on disk, for its place, each to be removed whole once the session closes: each
    /// channel's `copies/<agent>@<channel>-<thread>` that is there (a real folder).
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

    /// The places' own Claude Code sessions, outside the agent's home.
    pub fn sessions(&self) -> PathBuf {
        self.agent().join("sessions")
    }

    /// A place's own Claude Code sessions.
    pub fn session(&self, place: Place) -> PathBuf {
        self.sessions().join(place_name(place))
    }

    /// The places' own inboxes, outside the agent's home.
    pub fn session_inboxes(&self) -> PathBuf {
        self.agent().join("inbox")
    }

    /// A place's own inbox, given read only to the work there.
    pub fn session_inbox(&self, place: Place) -> PathBuf {
        self.session_inboxes().join(place_name(place))
    }

    /// The server's settings for Claude Code, outside the agent's reach (read only in its containers).
    pub fn claude_settings(&self) -> PathBuf {
        self.agent().join("claude-settings.json")
    }

    /// The build slot's programs, outside the agent's folder (read only in the containers).
    pub fn build_slot(&self) -> PathBuf {
        self.home.join("build-slot")
    }

    /// The build slot's lock, outside the agent's folder (read only in the containers: a lock needs no more).
    pub fn build_lock(&self) -> PathBuf {
        self.home.join("run").join("build.lock")
    }

    /// A resident session's own folder of sockets, in `request_sockets` (which every agent shares): its workspace tools',
    /// its approvals' and its keeper's, at fixed names, so the server back from a restart opens them again where the
    /// session reaches them. Named after its seat, `session-<agent>-<channel>-<thread, or 0>` (each agent's session in a
    /// place apart; those kept before were `session-<channel>-<thread, or 0>`, see `keeper::seat_named`).
    pub fn session_sockets(&self, seat: Seat) -> PathBuf {
        self.request_sockets().join(format!("session-{}-{}", seat.agent, place_name(seat.place)))
    }

    /// The server's private folder of the sockets each piece of work asks it through (approvals, workspace tools).
    pub fn request_sockets(&self) -> PathBuf {
        self.home.join("run").join("agent")
    }

    /// The server's private folder of the sockets of the keepers that hold the agents' jobs (see `agent_jobs`): apart
    /// from the sessions' (`request_sockets`), whose keepers a start sweeps.
    pub fn job_sockets(&self) -> PathBuf {
        self.home.join("run").join("jobs")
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
        let web = self.home.join("web");
        if web.is_dir() { web } else { PathBuf::from(DEFAULT_WEB) }
    }

    /// Where Polybius builds its updates: `POLYBIUS_BUILD`, else `build/` in the program's folder; when the program's
    /// folder is in the data folder (a development checkout), `POLYBIUS_BUILD`, else `polybius-build` in the home
    /// folder (for the tests, a folder of their own, which never touches the server's). None if there is no home folder.
    pub fn build(&self) -> Option<PathBuf> {
        if !cfg!(test) && !self.home.starts_with(&self.data) {
            let given = std::env::var_os("POLYBIUS_BUILD").filter(|b| !b.is_empty()).map(PathBuf::from);
            std::path::absolute(given.unwrap_or_else(|| self.home.join("build"))).ok()
        } else {
            build_folder()
        }
    }
}

/// How a place's own folders are named: `<channel>-<thread, or 0>`.
pub fn place_name(place: Place) -> String {
    format!("{}-{}", place.0, place.1.unwrap_or(0))
}

/// What a data folder's `layout.json` says, if it has one that can be read.
pub fn read_record(data: &Path) -> Option<Recorded> {
    let bytes = std::fs::read(data.join(RECORD)).ok()?;
    let recorded: Recorded = serde_json::from_slice(&bytes).ok()?;
    (recorded.version == VERSION).then_some(recorded)
}

/// Writes a data folder's `layout.json` (a temporary file beside it first, then renamed over it).
pub fn write_record(data: &Path, recorded: &Recorded) -> std::io::Result<()> {
    let part = data.join(format!(".{RECORD}.part"));
    std::fs::write(&part, serde_json::to_vec_pretty(recorded).map_err(std::io::Error::other)?)?;
    std::fs::rename(&part, data.join(RECORD))
}

/// The layout in words, for `polybius layout`: where the workspace's data and the program are.
pub fn described(layout: &Layout) -> String {
    format!(
        "The workspace's data is in {} (the workspace in {}).\nIts program, keys, settings and logs are in {}.",
        layout.data().display(),
        layout.root().display(),
        layout.home().display()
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
    use polybius_protocol::ChannelKind;

    use super::*;

    pub(crate) fn channel(id: Id, slug: &str, kind: ChannelKind) -> Channel {
        let mut channel: Channel = serde_json::from_value(serde_json::json!({
            "id": id, "kind": "channel", "name": slug, "topic": "", "created_by": 1, "created_at": 0, "members": [],
        }))
        .unwrap();
        channel.kind = kind;
        channel
    }

    #[test]
    fn the_layout_puts_each_thing_in_its_place() {
        let (home, data) = (PathBuf::from("/home/ada/.polybius"), PathBuf::from("/home/ada/polybius"));
        let layout = Layout::new(&home, &data, "atlas", "claude");
        let w = |name: &str| data.join("workspaces/atlas").join(name);
        let h = |name: &str| home.join(name);
        let design = channel(7, "design", ChannelKind::Channel);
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
            (layout.folders(), w("folders")),
            (layout.repository(7, "design"), w("channels/design/repository.git")),
            (layout.repository(7, ""), w("channels/7/repository.git")),
            (layout.removed(), w(".removed")),
            (layout.channels(), w("channels")),
            (layout.channel(&design).unwrap(), w("channels/design")),
            (layout.channel_data(&design).unwrap(), w("channels/design/data")),
            (layout.instructions(), w("AGENTS.md")),
            (layout.instructions_history(), w("instructions-history")),
            (layout.push_key(), h("keys/push.key")),
            (layout.keys(), h("keys")),
            (layout.signing_keys(), h("keys/signing")),
            (layout.environment(), h("env")),
            (layout.command_socket(), h("run/polybius.sock")),
            (layout.update_record(), h("update.json")),
            (layout.earlier_update_record(), h("deploy.json")),
            (layout.update_log(), h("logs/update.log")),
            (layout.earlier_update_log(), h("logs/deploy.log")),
            (layout.database_copies(), w("backups")),
            (layout.terminals(), h("terminals")),
            (layout.models(), h("models")),
            (layout.agent(), w("agents/claude")),
            (layout.agent_home(), w("agents/claude/home")),
            (layout.agent_tmp(), w("agents/claude/home/tmp")),
            (layout.proposals(), w("agents/claude/home/proposals")),
            (layout.proposal(), w("agents/claude/home/proposals/AGENTS.md")),
            (layout.outgoing(3), w("agents/claude/outgoing/3.bundle")),
            (layout.copy_of(&design, None), w("channels/design/copies/claude")),
            (layout.copy_of(&design, Some((4, Some(9)))), w("channels/design/copies/claude@4-9")),
            (layout.copy_aside(&design, None, 19), w("channels/design/copies/claude@kept-19")),
            (layout.copy_aside(&design, Some((4, None)), 19), w("channels/design/copies/claude@4-0-kept-19")),
            (layout.cache_of(&design), w("channels/design/copies/claude@cache")),
            (layout.channel_copies(&design), w("channels/design/copies")),
            (layout.sessions(), w("agents/claude/sessions")),
            (layout.session((1, None)), w("agents/claude/sessions/1-0")),
            (layout.session_inboxes(), w("agents/claude/inbox")),
            (layout.session_inbox((4, Some(9))), w("agents/claude/inbox/4-9")),
            (layout.claude_settings(), w("agents/claude/claude-settings.json")),
            (layout.build_slot(), h("build-slot")),
            (layout.build_lock(), h("run/build.lock")),
            (layout.request_sockets(), h("run/agent")),
            (layout.job_sockets(), h("run/jobs")),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(layout.channel(&channel(8, "direct", ChannelKind::Direct)), None);
        assert_eq!(layout.channel_data(&channel(9, ".hidden", ChannelKind::Channel)), Some(w("channels/9/data")));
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
                w("agents/claude/sessions"),
                w("agents/claude/inbox")
            ]
        );
        assert_eq!(
            layout.chore_folders(&w("channels/design/copies/claude")),
            vec![w("agents/claude"), w("channels/design/copies")]
        );
        assert_eq!(layout.chore_folders(&w("channels/design/copies")), vec![w("agents/claude"), w("channels/design/copies")]);
        assert_eq!(layout.chore_folders(&w("channels/design/data")), vec![w("agents/claude")]);
        assert_eq!(layout.chore_folders(&w("agents/claude/home")), vec![w("agents/claude")]);
        assert_eq!(layout.base_of(&h("build-slot")), home.as_path());
        assert_eq!(layout.base_of(&w("files")), layout.root());
        assert_eq!(layout.base_of(&data.join(".lock")), data.as_path());
        assert!(layout.overlaps(&data) && layout.overlaps(&w("files")) && layout.overlaps(Path::new("/home/ada")));
        assert!(layout.overlaps(&h("keys")) && layout.overlaps(&home));
        assert!(!layout.overlaps(&h("build")) && !layout.overlaps(&h("build/target")));
        assert!(!layout.overlaps(Path::new("/home/ada/polybius-2")) && !layout.overlaps(Path::new("/home/ada/other")));
        assert_eq!(layout.private_folders(), vec![data.clone(), home.clone()]);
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
            (aria.copy_of(&design, None), w("channels/design/copies/aria")),
            (aria.copy_of(&design, Some((4, Some(9)))), w("channels/design/copies/aria@4-9")),
            (aria.copy_aside(&design, None, 19), w("channels/design/copies/aria@kept-19")),
            (aria.cache_of(&design), w("channels/design/copies/aria@cache")),
            (aria.sessions(), w("agents/aria/sessions")),
            (aria.session((1, None)), w("agents/aria/sessions/1-0")),
            (aria.session_inbox((4, Some(9))), w("agents/aria/inbox/4-9")),
            (aria.claude_settings(), w("agents/aria/claude-settings.json")),
            // (What is the workspace's is the same for every agent: the build slot is shared.)
            (aria.database(), first.database()),
            (aria.repository(7, "design"), first.repository(7, "design")),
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
                w("agents/aria/sessions"),
                w("agents/aria/inbox")
            ]
        );
        assert_eq!(aria.chore_folders(&w("channels/design/copies/aria")), vec![w("agents/aria"), w("channels/design/copies")]);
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
            aria.copy_of(&design, Some((4, None))),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let found: Vec<(String, PathBuf)> = aria.copy_build_folders();
        assert_eq!(
            found,
            vec![
                ("design".to_owned(), aria.cache_of(&design)),
                ("notes".to_owned(), layout.cache_of(&notes)),
                ("design".to_owned(), aria.copy_of(&design, None).join("target")),
                ("notes".to_owned(), layout.copy_of(&notes, None).join("target")),
            ]
        );
        assert_eq!(layout.copy_build_folders(), found, "the same, whichever agent asks");
        // A resident session's own copies are found by its place, for its agent alone.
        assert_eq!(aria.session_own_copies((4, None)), vec![aria.copy_of(&design, Some((4, None)))]);
        assert!(layout.session_own_copies((4, None)).is_empty());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_data_folder_says_what_it_holds() {
        let root = std::env::temp_dir().join(format!("polybius-layout-found-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Some(root.join("home"));
        // A new data folder: its program in the folder given, its workspace and agent named as new ones are.
        let new = root.join("new");
        let found = Layout::found_with(new.clone(), home.clone()).unwrap();
        assert_eq!((found.home(), found.data()), (root.join("home").as_path(), new.as_path()));
        assert_eq!((found.workspace(), found.first_agent()), (default_workspace().as_str(), default_agent().as_str()));
        // One with something else in it (its lock, say): a new one all the same.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(".lock"), b"").unwrap();
        assert_eq!(Layout::found_with(other.clone(), home.clone()).unwrap().data(), other.as_path());
        // Recorded: as it says (its program's folder recorded, not the one given).
        let recorded = root.join("recorded");
        let layout = Layout::new(root.join("elsewhere"), &recorded, "atlas", "claude");
        std::fs::create_dir_all(&recorded).unwrap();
        write_record(&recorded, &layout.record()).unwrap();
        assert_eq!(Layout::found_with(recorded.clone(), home.clone()), Ok(layout.clone()));
        // A record that says where its workspace moved from, as an earlier version wrote it: read all the same.
        let earlier = serde_json::json!({
            "version": 2, "home": root.join("elsewhere"), "workspace": "atlas", "agent": "claude",
            "moved_from": "/home/ada/polybius-data", "moved_at": 1_794_000_000_000_i64,
        });
        std::fs::write(recorded.join(RECORD), serde_json::to_vec_pretty(&earlier).unwrap()).unwrap();
        assert_eq!(Layout::found_with(recorded.clone(), home.clone()), Ok(layout));
        // A data folder with its workspace and no record (restored, say): its one workspace and agent.
        let restored = root.join("restored");
        std::fs::create_dir_all(restored.join("workspaces/atlas/agents/ada")).unwrap();
        assert_eq!(
            Layout::found_with(restored.clone(), home.clone()),
            Ok(Layout::new(root.join("home"), &restored, "atlas", "ada"))
        );
        // No program's folder given: `.polybius` in the data folder.
        assert_eq!(Layout::found_with(new.clone(), None).unwrap().home(), new.join(".polybius").as_path());
        // A database at its top, as a workspace was once kept, and no record: refused, and nothing made there.
        let former = root.join("former");
        std::fs::create_dir_all(&former).unwrap();
        std::fs::write(former.join("polybius.db"), b"").unwrap();
        let refused = Layout::found_with(former.clone(), home.clone()).unwrap_err();
        assert!(refused.contains("polybius.db") && refused.contains("does not read it"), "{refused}");
        assert_eq!(std::fs::read_dir(&former).unwrap().count(), 1);
        // (A folder of that name beside a record is nothing to it.)
        std::fs::create_dir_all(recorded.join("polybius.db")).unwrap();
        assert!(Layout::found_with(recorded.clone(), home).is_ok());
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
    fn names_make_folder_names() {
        assert_eq!(folder_slug("Atlas").as_deref(), Some("atlas"));
        assert_eq!(folder_slug("  My team / 2026 ").as_deref(), Some("my-team-2026"));
        assert_eq!(folder_slug("…"), None);
    }
}
