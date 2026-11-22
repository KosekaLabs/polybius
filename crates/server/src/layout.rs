//! Where Polybius keeps everything on disk: one `Layout`, the single source of every path the server uses (the
//! database, the repositories, the attachments, the agent's folders, the sockets, the update's record, the program and
//! its web client). Nothing else in the server joins a name onto a folder of its own to find one of these: it asks the
//! layout, so a new layout changes them all in one place.
//!
//! Two layouts:
//!
//! - `Layout::Legacy`, as every version before the new folders kept a workspace: everything in one data folder
//!   (`POLYBIUS_DATA`), its database at the top, everything else in folders beside it, the program and its web client
//!   wherever they were installed.
//! - `Layout::V2`, the new folders: the program in its own folder, `~/.polybius/` (`bin/`, `web/`,
//!   `env`, `keys/`, `logs/`, `build/`, `run/`, `terminals/`: see `program`), and the data in another, `~/polybius/`,
//!   each workspace in `workspaces/<workspace>/` there: its `workspace.db`, `AGENTS.md`, `instructions-history/`,
//!   `files/`, `avatars/`, `folders/`, `.removed/`, each agent's folder in `agents/<agent>/` (`home/`, `sessions/`,
//!   `inbox/`, `outgoing/`, `claude-settings.json`) and each channel's in `channels/<slug>/` (`repository.git`, `data/`,
//!   `copies/<agent>`, its resident sessions' own `copies/<agent>@<channel>-<thread>`, their build cache
//!   `copies/<agent>@cache`). The data folder's `layout.json` says so (see `Recorded`).
//!
//! Which one a data folder has is found from what is in it (`Layout::found_in`); a workspace in the legacy layout is
//! moved to the new one by `migrate`, once its new version has served on the old folders.

pub mod migrate;
pub mod program;
pub mod systemd;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use polybius_protocol::{Channel, Id};
use serde::{Deserialize, Serialize};

use crate::jobs::{Place, Seat};

/// The data folder, unless `POLYBIUS_DATA` says otherwise (and Polybius is not installed: see `program::default_data`).
pub const DEFAULT_DATA: &str = "data";
/// The web client's build (`trunk build` in `crates/web`), unless `POLYBIUS_WEB` says otherwise.
const DEFAULT_WEB: &str = "crates/web/dist";
/// The file in a data folder in the new layout that says so (see `Recorded`).
pub const RECORD: &str = "layout.json";
/// The file an old data folder keeps once its workspace moved: the new data folder's path.
pub const MOVED: &str = "MOVED";
/// The version of the layout `RECORD` names.
const VERSION: u32 = 2;
/// A workspace's folder name when nothing names it (a new workspace with no `POLYBIUS_WORKSPACE_NAME`).
const DEFAULT_WORKSPACE: &str = "main";
/// The agent's folder name when nothing names it (its username's default, see `agents::USERNAME`).
const DEFAULT_AGENT: &str = "claude";

/// The server's binary, as it was started.
static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Where a workspace and the program that serves it are on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Everything in one data folder, as every version before the new folders kept it: the database at its top, the
    /// repositories, attachments, pictures, the agent's folders and the sockets beside it; the program and its web
    /// client where they were installed (`POLYBIUS_WEB`), the updates built in `POLYBIUS_BUILD` (else
    /// `~/polybius-build`).
    Legacy {
        /// The data folder.
        data: PathBuf,
        /// Another agent's folder name, for that agent's own paths (`agents/<other>/` in the data folder, laid out as
        /// in the new layout); none for the workspace's first agent, whose folders stay where they always were.
        other: Option<String>,
    },
    /// The new folders: the program in `home`, the data in `data`, the workspace in `root`.
    V2 {
        /// The program's folder (`~/.polybius`).
        home: PathBuf,
        /// The data folder (`~/polybius`).
        data: PathBuf,
        /// The workspace's folder, `workspaces/<workspace>` in the data folder.
        root: PathBuf,
        /// The workspace's folder name.
        workspace: String,
        /// The agent's folder name (its username when it was laid out).
        agent: String,
        /// The data folder the workspace was in before it moved, if it moved (the paths the agent's container showed
        /// before its fixed view are that folder's: see `shown_before`).
        before: Option<PathBuf>,
        /// Another agent's folder name, for that agent's own paths (`agents/<other>/`); none for the workspace's first
        /// agent (`agent`).
        other: Option<String>,
    },
}

/// What a data folder in the new layout says of itself (`layout.json` in it), written once its workspace's database is
/// there (so a data folder that says so and has no database is never given an empty one: see `guard`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    /// The layout's version (2).
    pub version: u32,
    /// The program's folder.
    pub home: PathBuf,
    /// The workspace's folder name.
    pub workspace: String,
    /// The agent's folder name.
    pub agent: String,
    /// The data folder the workspace moved from, if it moved.
    #[serde(default)]
    pub moved_from: Option<PathBuf>,
    /// When it moved, in milliseconds since 1970.
    #[serde(default)]
    pub moved_at: Option<i64>,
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

/// Whether `POLYBIUS_LAYOUT=legacy` holds the workspace in the legacy layout (no move, and a new one laid out so).
pub fn held() -> bool {
    std::env::var("POLYBIUS_LAYOUT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legacy"))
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
    /// The layout of the workspace in the data folder `data`, as every version before the new folders kept it.
    pub fn legacy(data: impl Into<PathBuf>) -> Self {
        Self::Legacy { data: data.into(), other: None }
    }

    /// The new layout: the program in `home`, the data in `data`, the workspace in its folder `workspace` there, the
    /// agent's folder named `agent`, moved from the data folder `before` (if it moved).
    pub fn v2(
        home: impl Into<PathBuf>,
        data: impl Into<PathBuf>,
        workspace: &str,
        agent: &str,
        before: Option<PathBuf>,
    ) -> Self {
        let data = data.into();
        let root = data.join("workspaces").join(workspace);
        Self::V2 {
            home: home.into(),
            data,
            root,
            workspace: workspace.to_owned(),
            agent: agent.to_owned(),
            before,
            other: None,
        }
    }

    /// The new layout as a data folder's `layout.json` records it.
    pub fn from_record(data: impl Into<PathBuf>, recorded: &Recorded) -> Self {
        Self::v2(&recorded.home, data, &recorded.workspace, &recorded.agent, recorded.moved_from.clone())
    }

    /// The layout of the workspace in the folder given, else in `POLYBIUS_DATA`, else in the default data folder
    /// (`~/polybius` once installed, `./data` otherwise: see `program::default_data`), as found there (`found_in`).
    pub fn from_folder(given: Option<PathBuf>) -> Self {
        let named = std::env::var("POLYBIUS_DATA").ok().filter(|d| !d.trim().is_empty()).map(PathBuf::from);
        Self::found_in(given.or(named).unwrap_or_else(program::default_data))
    }

    /// The layout of the workspace in the data folder `data`, from what is in it:
    /// - a move under way (its journal there, or the mark naming the folder it moves from): that folder's legacy layout;
    /// - a `layout.json`: the new layout it records;
    /// - a `MOVED` file (an old data folder whose workspace moved): the layout of the folder it names;
    /// - a database at its top (`polybius.db`): the legacy layout;
    /// - a `workspaces/` folder (restored from a backup, say, without its `layout.json`): the new layout, with its one
    ///   workspace and its one agent;
    /// - nothing at all (a new workspace): the new layout, unless `POLYBIUS_LAYOUT=legacy` holds the legacy one, with the
    ///   program's folder given (`program::home_given`), else `.polybius` in the data folder (a development checkout);
    /// - anything else: the legacy layout.
    pub fn found_in(data: impl Into<PathBuf>) -> Self {
        Self::found_with(data.into(), program::home_given(), true)
    }

    /// `found_in`, with the program's folder given (if any), following a `MOVED` file if `follow`.
    pub fn found_with(data: PathBuf, home: Option<PathBuf>, follow: bool) -> Self {
        // (A move under way: the legacy layout of the folder it moves from, where its journal is, to go on with it.)
        if data.join(migrate::JOURNAL).exists() {
            return Self::legacy(data);
        }
        if let Some(from) = std::fs::read_to_string(data.join(migrate::UNDER_WAY)).ok().map(|f| PathBuf::from(f.trim())) {
            return Self::legacy(from);
        }
        if let Some(recorded) = read_record(&data) {
            return Self::from_record(data, &recorded);
        }
        if follow && let Some(moved) = read_moved(&data) {
            tracing::info!("The workspace in {} moved to {}.", data.display(), moved.display());
            return Self::found_with(moved, home, false);
        }
        if data.join("polybius.db").is_file() {
            return Self::legacy(data);
        }
        let home = || home.clone().unwrap_or_else(|| data.join(".polybius"));
        if data.join("workspaces").is_dir() {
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
                return Self::v2(home(), data, &workspace, &agent, None);
            }
        }
        if empty_or_absent(&data) && !held() {
            return Self::v2(home(), data, &default_workspace(), &default_agent(), None);
        }
        Self::legacy(data)
    }

    /// The same layout with its folders made absolute and their links resolved where they are there, so the paths
    /// handed to other programs (the transcription command, the agent's container) work wherever they run. The legacy
    /// data folder must be there.
    pub fn resolved(&self) -> std::io::Result<Self> {
        match self {
            Self::Legacy { data, other } => Ok(Self::legacy(std::fs::canonicalize(data)?).for_agent(other.as_deref())),
            Self::V2 { home, data, workspace, agent, before, other, .. } => {
                let before = before.as_deref().map(absolute).transpose()?;
                Ok(Self::v2(absolute(home)?, absolute(data)?, workspace, agent, before).for_agent(other.as_deref()))
            }
        }
    }

    /// Whether this is the new layout.
    pub fn is_v2(&self) -> bool {
        matches!(self, Self::V2 { .. })
    }

    /// The folder `--data` names: the legacy data folder, or the new layout's data folder (`~/polybius`).
    pub fn data(&self) -> &Path {
        match self {
            Self::Legacy { data, .. } | Self::V2 { data, .. } => data,
        }
    }

    /// The program's folder, in the new layout (`~/.polybius`).
    pub fn home(&self) -> Option<&Path> {
        match self {
            Self::Legacy { .. } => None,
            Self::V2 { home, .. } => Some(home),
        }
    }

    /// What the new layout's `layout.json` says of it (none for the legacy layout).
    pub fn record(&self) -> Option<Recorded> {
        match self {
            Self::Legacy { .. } => None,
            Self::V2 { home, workspace, agent, before, .. } => Some(Recorded {
                version: VERSION,
                home: home.clone(),
                workspace: workspace.clone(),
                agent: agent.clone(),
                moved_from: before.clone(),
                moved_at: None,
            }),
        }
    }

    /// The workspace's root: the folder that holds it all (the legacy data folder; the new layout's
    /// `workspaces/<workspace>`). Every folder of the workspace is made real from it down (see `work::real_folders`),
    /// and the agent's files are opened from it (the agent's container shows a view of its own instead: see
    /// `work::view`).
    pub fn root(&self) -> &Path {
        match self {
            Self::Legacy { data, .. } => data,
            Self::V2 { root, .. } => root,
        }
    }

    /// The folder of Polybius's own that holds `path`, to make its folders real from (see `work::real_folders`): the
    /// workspace's root, else the program's folder, else the data folder.
    pub fn base_of(&self, path: &Path) -> &Path {
        match self {
            Self::Legacy { data, .. } => data,
            Self::V2 { home, data, root, .. } => {
                if path.starts_with(root) {
                    root
                } else if path.starts_with(home) {
                    home
                } else {
                    data
                }
            }
        }
    }

    /// The folders that must be there before the workspace opens: the data folder, and in the new layout the
    /// workspace's and the program's, with the program's `run`, `logs` and `keys` (the program's folder and the keys'
    /// only its user may open).
    pub fn establish(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        match self {
            Self::Legacy { data, .. } => std::fs::create_dir_all(data),
            Self::V2 { home, data, root, .. } => {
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
        }
    }

    /// The folder the container showed the paths of before it showed a fixed view (`work::view`): the paths it showed
    /// there lead to their new places for a while, so what the agent wrote before still resolves. The legacy data
    /// folder; in the new layout, the data folder the workspace moved from (else its own root, for a workspace that
    /// never was in the legacy layout).
    pub fn shown_before(&self) -> &Path {
        match self {
            Self::Legacy { data, .. } => data,
            Self::V2 { before, root, .. } => before.as_deref().unwrap_or(root),
        }
    }

    /// Where the workspace was kept by the legacy layout: the legacy layout itself, or the one of the data folder the
    /// new layout's workspace moved from (where what an earlier version kept is looked for).
    pub fn before(&self) -> Layout {
        Layout::legacy(self.shown_before())
    }

    /// Whether the folder `path` is one of the workspace's own, lies in one, or holds one: no import, backup, build or
    /// folder given to an agent may be there. In the new layout, the data folder and the program's folder (but where it
    /// builds its updates).
    pub fn overlaps(&self, path: &Path) -> bool {
        match self {
            Self::Legacy { data, .. } => overlap(path, data),
            Self::V2 { home, data, .. } => {
                overlap(path, data) || (overlap(path, home) && !path.starts_with(home.join("build")))
            }
        }
    }

    /// The folders no tool of the agent's that reads the server may read (see `server_read`): the legacy data folder;
    /// the new layout's data folder and program's folder.
    pub fn private_folders(&self) -> Vec<PathBuf> {
        match self {
            Self::Legacy { data, .. } => vec![data.clone()],
            Self::V2 { home, data, .. } => vec![data.clone(), home.clone()],
        }
    }

    // The workspace.

    /// The lock a process holds while it uses the workspace (see `lock_workspace`).
    pub fn lock(&self) -> PathBuf {
        self.data().join(".lock")
    }

    /// The file that keeps the data folder out of git, should it lie in a checkout.
    pub fn ignore_file(&self) -> PathBuf {
        self.data().join(".gitignore")
    }

    /// The workspace's database.
    pub fn database(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("polybius.db"),
            Self::V2 { root, .. } => root.join("workspace.db"),
        }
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

    /// Where the installation keeps the models it runs itself (the speech-to-text model's files, `whisper-base/`): the
    /// program's folder in the new layout, the data folder in the legacy one.
    pub fn models(&self) -> PathBuf {
        self.home().unwrap_or_else(|| self.data()).join("models")
    }

    /// Where the installation keeps the headless browser its agents browse with (`engine/`, downloaded on first use)
    /// and its profile while it runs (`profile/`, emptied at each start): beside the models, for all its workspaces.
    pub fn browser(&self) -> PathBuf {
        self.home().unwrap_or_else(|| self.data()).join("browser")
    }

    /// Where the workspace keeps its agents' browser tabs.
    pub fn browser_tabs(&self) -> PathBuf {
        self.root().join("browser-tabs.json")
    }

    /// Where attachments are kept, each named by its id.
    pub fn files(&self) -> PathBuf {
        self.root().join("files")
    }

    /// Where pictures are kept: each person's by their id, each channel's (`channel-{id}`), the workspace's icon.
    pub fn avatars(&self) -> PathBuf {
        self.root().join("avatars")
    }

    /// Where the installation keeps people's and agents' pictures, each by their id (a person is one across the
    /// workspaces): the workspace's own `avatars/` in the legacy layout (it holds a single workspace), the data folder's
    /// `avatars/` in the new one (a picture set before stays in its workspace's, and is read there until replaced).
    pub fn people_avatars(&self) -> PathBuf {
        match self {
            Self::Legacy { .. } => self.avatars(),
            Self::V2 { data, .. } => data.join("avatars"),
        }
    }

    /// The installation's accounts (see `accounts`): the data folder's `accounts.db`.
    pub fn accounts(&self) -> PathBuf {
        self.data().join(crate::accounts::FILE)
    }

    /// Where the conversations' project folders from before every channel was a repository are kept, each named by its
    /// channel's id (brought into their repositories at the start, then set aside in `.migrated/`).
    pub fn folders(&self) -> PathBuf {
        self.root().join("folders")
    }

    /// The folder that holds the hosted repositories: the legacy `repositories/`; in the new layout, the channels'
    /// folders (each repository in its channel's).
    pub fn repositories(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("repositories"),
            Self::V2 { .. } => self.channels(),
        }
    }

    /// Where the channel `id` (its slug `slug`) has its hosted repository: `repositories/<id>.git` in the legacy
    /// layout, `channels/<slug>/repository.git` in the new one.
    pub fn repository(&self, id: Id, slug: &str) -> PathBuf {
        match self {
            // (Named by the channel's id alone: its slug names nothing here.)
            Self::Legacy { .. } => self.repositories().join(format!("{id}.git")),
            Self::V2 { .. } => self.channels().join(channel_folder_name(id, slug)).join("repository.git"),
        }
    }

    /// The hosted repositories found on disk by their names alone, each with its channel's id: those of the legacy
    /// layout (each `{channel id}.git`). The new layout names each by its channel's slug, so its repositories are known
    /// from the channels instead (see `repos::Git::repositories`): none here.
    pub fn repositories_on_disk(&self) -> Vec<(Id, PathBuf)> {
        match self {
            Self::Legacy { .. } => {
                let entries = std::fs::read_dir(self.repositories()).into_iter().flatten().flatten();
                let mut found: Vec<(Id, PathBuf)> = entries
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let id = name.strip_suffix(".git")?.parse::<Id>().ok()?;
                        Some((id, entry.path()))
                    })
                    .collect();
                found.sort();
                found
            }
            Self::V2 { .. } => Vec::new(),
        }
    }

    /// Where repositories that are no longer a channel's are set aside, for an admin of the server to find.
    pub fn removed(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("repositories").join(".removed"),
            Self::V2 { root, .. } => root.join(".removed"),
        }
    }

    /// The folder of the channels' own directories.
    pub fn channels(&self) -> PathBuf {
        self.root().join(crate::channel_data::CHANNELS)
    }

    /// A channel's own directory, meant to hold everything about it outside the database (none for a direct
    /// conversation): in the new layout, its repository, its data folder and the agent's copies of it.
    pub fn channel(&self, channel: &Channel) -> Option<PathBuf> {
        crate::channel_data::channel_folder(self.root(), channel)
    }

    /// A channel's data folder, for its large, changing files outside git (none for a direct conversation).
    pub fn channel_data(&self, channel: &Channel) -> Option<PathBuf> {
        self.channel(channel).map(|own| own.join(crate::channel_data::DATA))
    }

    /// The workspace's instructions for agents.
    pub fn instructions(&self) -> PathBuf {
        self.root().join(crate::work::INSTRUCTIONS)
    }

    /// Where the versions of the instructions an approved proposal replaced are kept.
    pub fn instructions_history(&self) -> PathBuf {
        self.root().join("instructions-history")
    }

    /// The key that signs notifications to people's devices: in the data folder, or the new layout's `keys/`.
    pub fn push_key(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("push.key"),
            Self::V2 { .. } => self.keys().join("push.key"),
        }
    }

    /// The folder of Polybius's own keys besides the push key (kept in the backups, never shown to an agent); in the new
    /// layout, the program's `keys/`, the push key in it.
    pub fn keys(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("keys"),
            Self::V2 { home, .. } => home.join("keys"),
        }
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
        match self {
            Self::Legacy { data, .. } => data.join("env"),
            Self::V2 { home, .. } => home.join(program::ENV),
        }
    }

    /// The command line's socket, while the server runs.
    pub fn command_socket(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("polybius.sock"),
            Self::V2 { home, .. } => home.join("run").join("polybius.sock"),
        }
    }

    /// What an update leaves for the server that comes after it.
    pub fn update_record(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("update.json"),
            Self::V2 { home, .. } => home.join("update.json"),
        }
    }

    /// Where an earlier version kept the update's record (read when the new one is not there yet).
    pub fn earlier_update_record(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("deploy.json"),
            Self::V2 { home, .. } => home.join("deploy.json"),
        }
    }

    /// The workspace's error log, one Markdown file a day (`2026-11-22.md`, see `faults`).
    pub fn error_logs(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("logs").join("errors"),
            Self::V2 { root, .. } => root.join("logs").join("errors"),
        }
    }

    /// The last update's log.
    pub fn update_log(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("update.log"),
            Self::V2 { home, .. } => home.join("logs").join("update.log"),
        }
    }

    /// Where the web client's previews are served from, each in a folder of its own (see `previews`).
    pub fn previews(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("previews"),
            Self::V2 { home, .. } => home.join("previews"),
        }
    }

    /// The log of the last preview built.
    pub fn preview_log(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("preview.log"),
            Self::V2 { home, .. } => home.join("logs").join("preview.log"),
        }
    }

    /// Where an earlier version kept the update's log.
    pub fn earlier_update_log(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("deploy.log"),
            Self::V2 { home, .. } => home.join("logs").join("deploy.log"),
        }
    }

    /// Where an update copies the database before it installs, when backups go nowhere.
    pub fn database_copies(&self) -> PathBuf {
        self.root().join("backups")
    }

    /// Where the admins' terminals are kept while the server is stopped, and those that ended until an admin deletes
    /// them: each its scrollback and what is known of it (they may show secrets, so the folder is the server user's
    /// alone, and never in a backup). The admins' terminals are the server's, not a workspace's: in the new layout, in
    /// the program's folder.
    pub fn terminals(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("terminals"),
            Self::V2 { home, .. } => home.join("terminals"),
        }
    }

    // The agent.

    /// The same layout, for the agent whose own folder is `other` (made in the settings, see `agents::create`), or for
    /// the workspace's first agent (none): the paths of the workspace are the same, those of the agent its own.
    pub fn for_agent(&self, other: Option<&str>) -> Layout {
        let mut layout = self.clone();
        match &mut layout {
            Self::Legacy { other: own, .. } | Self::V2 { other: own, .. } => *own = other.map(str::to_owned),
        }
        layout
    }

    /// The folder name of the agent this layout is for, if it is not the workspace's first agent.
    pub fn other_agent(&self) -> Option<&str> {
        match self {
            Self::Legacy { other, .. } | Self::V2 { other, .. } => other.as_deref(),
        }
    }

    /// Whether the agent's folders are laid out as the new layout lays them out (all in its folder, its copies in the
    /// channels' folders): in the new layout, and for every agent but the first in the legacy one.
    fn own_folders(&self) -> bool {
        matches!(self, Self::V2 { .. } | Self::Legacy { other: Some(_), .. })
    }

    /// The agent's folder name, as its copies are named in the channels' folders (only where `own_folders`).
    fn agent_name(&self) -> &str {
        match self {
            Self::V2 { agent, other, .. } => other.as_deref().unwrap_or(agent),
            Self::Legacy { other, .. } => other.as_deref().unwrap_or(DEFAULT_AGENT),
        }
    }

    /// The folder that holds the agents' own folders (each agent's but the first's in the legacy layout): `agents/`.
    pub fn agents(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("agents"),
            Self::V2 { root, .. } => root.join("agents"),
        }
    }

    /// The agent's folder: its home, its proposals, its own files, its places' sessions and inboxes in the new layout
    /// (each shown where its view says, see `work::view`); its shared copies too for the legacy layout's first agent.
    pub fn agent(&self) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join("agent"),
            _ => self.agents().join(self.agent_name()),
        }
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

    /// The agent's own files, kept between pieces of work (its home's `tmp` in its container): beside its home for the
    /// legacy layout's first agent, in it otherwise.
    pub fn agent_tmp(&self) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join("agent").join("tmp"),
            _ => self.agent_home().join("tmp"),
        }
    }

    /// Where the agent writes what it proposes (the workspace's instructions): beside its home for the legacy layout's
    /// first agent, in it otherwise.
    pub fn proposals(&self) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join("agent").join("proposals"),
            _ => self.agent_home().join("proposals"),
        }
    }

    /// Where the agent writes its proposal for the workspace's instructions.
    pub fn proposal(&self) -> PathBuf {
        self.proposals().join(crate::work::INSTRUCTIONS)
    }

    /// The shared inbox earlier versions gave the agent in its folder, emptied at the start (see `inbox::empty`): only
    /// the legacy layout's first agent had one; each place has its own now.
    pub fn agent_inbox(&self) -> Option<PathBuf> {
        match self {
            Self::Legacy { data, other: None } => Some(data.join("agent").join("inbox")),
            _ => None,
        }
    }

    /// Where the commits of a copy leave its container, as the bundle numbered `n`.
    pub fn outgoing(&self, n: u64) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join("agent").join(format!("outgoing-{n}.bundle")),
            _ => self.agent().join("outgoing").join(format!("{n}.bundle")),
        }
    }

    /// The agent's folders made real before it works (see `work::ready_folders`): its home, its proposals, its own
    /// files, where its bundles go; the shared copies' folder for the legacy layout's first agent, its places' sessions
    /// and inboxes otherwise.
    pub fn agent_folders(&self) -> Vec<PathBuf> {
        let mut folders = vec![self.agent_home(), self.proposals(), self.agent_tmp()];
        if self.own_folders() {
            folders.extend([self.agent().join("outgoing"), self.sessions(), self.session_inboxes()]);
        } else {
            folders.push(self.copies());
        }
        folders
    }

    // The agent's copies of the channels' repositories.

    /// Where the agent's copy of `channel` (named `name`, see `work::view::name`) is: its shared one (`session` none),
    /// or a resident session's own, for that session's place. For the legacy layout's first agent,
    /// `agent/work/<name>` and `agent-sessions-work/<channel>-<thread>/<name>`; otherwise, in the channel's folder,
    /// `copies/<agent>` and `copies/<agent>@<channel>-<thread>`.
    pub fn copy_of(&self, channel: &Channel, name: &str, session: Option<Place>) -> PathBuf {
        match (self.own_folders(), session) {
            (false, None) => self.copy(name),
            (false, Some(place)) => self.session_copies_of(place).join(name),
            (true, None) => self.channel_copies(channel).join(self.agent_name()),
            (true, Some(place)) => self.channel_copies(channel).join(format!("{}@{}", self.agent_name(), place_name(place))),
        }
    }

    /// Where such a copy is set aside as it was, at `at`, when what it held could not be kept on a branch.
    pub fn copy_aside(&self, channel: &Channel, name: &str, session: Option<Place>, at: i64) -> PathBuf {
        let agent = self.agent_name();
        match (self.own_folders(), session) {
            (false, None) => self.kept_copy(name, at),
            (false, Some(place)) => self.session_copies_aside().join(format!("{}-{name}-kept-{at}", place_name(place))),
            (true, None) => self.channel_copies(channel).join(format!("{agent}@kept-{at}")),
            (true, Some(place)) => self.channel_copies(channel).join(format!("{agent}@{}-kept-{at}", place_name(place))),
        }
    }

    /// The build cache the resident sessions share for their copies of `channel` (named `name`): `agent-targets/<name>`
    /// for the legacy layout's first agent, `copies/<agent>@cache` in the channel's folder otherwise.
    pub fn cache_of(&self, channel: &Channel, name: &str) -> PathBuf {
        if self.own_folders() {
            self.channel_copies(channel).join(format!("{}@cache", self.agent_name()))
        } else {
            self.target(name)
        }
    }

    /// The folder of the agents' copies of a channel, in its channel folder (by its number, should it have none of its
    /// own).
    fn channel_copies(&self, channel: &Channel) -> PathBuf {
        let own = self.channel(channel).unwrap_or_else(|| self.channels().join(channel.id.to_string()));
        own.join("copies")
    }

    /// Every copy of `channel` (named `name`) on disk, every agent's, with its build caches and those set aside, for its
    /// deletion (see `work::forget_copies`): its channel folder's `copies/` whole (where every agent's are but the
    /// legacy layout's first agent's), and the legacy layout's first agent's own.
    pub fn copies_of_channel(&self, channel: &Channel, name: &str) -> Vec<PathBuf> {
        let entries = |folder: &Path| -> Vec<(String, PathBuf)> {
            std::fs::read_dir(folder)
                .map(|list| list.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect())
                .unwrap_or_default()
        };
        match self {
            Self::V2 { .. } => vec![self.channel_copies(channel)],
            Self::Legacy { .. } => {
                let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
                // A copy set aside is `<name>-kept-<time>`; a session's, `<channel>-<thread>-<name>-kept-<time>`.
                let set_aside =
                    |file: &str| file.rsplit_once("-kept-").is_some_and(|(copy, time)| copy == name && digits(time));
                let of_session = |file: &str| {
                    let parts: Vec<&str> = file.splitn(3, '-').collect();
                    matches!(parts.as_slice(), [channel, thread, copy] if digits(channel) && digits(thread) && set_aside(copy))
                };
                let shared = self.copies();
                let mut found = vec![shared.join(name), self.target(name)];
                found.extend(entries(&shared).into_iter().filter(|(file, _)| set_aside(file)).map(|(_, path)| path));
                let aside = self.session_copies_aside();
                for (_, path) in entries(&self.session_copies()) {
                    if path == aside {
                        found.extend(entries(&path).into_iter().filter(|(file, _)| of_session(file)).map(|(_, path)| path));
                    } else {
                        found.push(path.join(name));
                    }
                }
                // (The other agents' copies, in the channel's folder.)
                found.push(self.channel_copies(channel));
                found
            }
        }
    }

    /// A resident session's own copies on disk, for its place, each to be removed whole once the session closes: the
    /// legacy layout's first agent's folder of them (`agent-sessions-work/<channel>-<thread>`); otherwise, each
    /// channel's `copies/<agent>@<channel>-<thread>` that is there (a real folder).
    pub fn session_own_copies(&self, place: Place) -> Vec<PathBuf> {
        let real = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        if !self.own_folders() {
            return Some(self.session_copies_of(place)).filter(|p| real(p)).into_iter().collect();
        }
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

    /// The build folders the agents' copies may have, by name (their copy's, or their channel's folder's), for their
    /// clean (see `builds`): every agent's, whatever agent this layout is for. The resident sessions' build caches, then
    /// each shared copy's own `target`: the legacy layout's first agent's in its own places, and in each channel's
    /// folder, every other agent's (`copies/<agent>@cache`, `copies/<agent>/target`). Folders only, not followed through
    /// a link; whether each is a real folder and a Cargo target is checked there.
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
        if let Self::Legacy { .. } = self {
            found.extend(folders_in(&self.targets()));
            found.extend(folders_in(&self.copies()).into_iter().map(|(name, copy)| (name, copy.join("target"))));
        }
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
    /// `work::view::chores`), for a chore in `dir`: the agent's folder; for the legacy layout's first agent, when `dir`
    /// is in one resident session's own copies, those (never the others'); otherwise, when `dir` is in a channel's
    /// copies, that channel's copies (the agents' alone: a channel's repository and data folder are never there).
    pub fn chore_folders(&self, dir: &Path) -> Vec<PathBuf> {
        let mut folders = vec![self.agent()];
        let first_inside = |base: &Path| -> Option<PathBuf> {
            match dir.strip_prefix(base).ok()?.components().next()? {
                std::path::Component::Normal(own) => Some(base.join(own)),
                _ => None,
            }
        };
        if !self.own_folders() {
            folders.extend(first_inside(&self.session_copies()));
        } else if let Some(channel) = first_inside(&self.channels())
            && dir.starts_with(channel.join("copies"))
        {
            folders.push(channel.join("copies"));
        }
        folders
    }

    /// The shared copies' folder, in the legacy layout (`agent/work`), where each copy is named after its repository;
    /// in the new layout, where the legacy one kept it in the folder the workspace moved from (each copy is in its
    /// channel's folder now: see `copy_of`).
    pub fn copies(&self) -> PathBuf {
        self.shown_before().join("agent").join("work")
    }

    /// The legacy shared copy named `name` (see `copies`).
    pub fn copy(&self, name: &str) -> PathBuf {
        self.copies().join(name)
    }

    /// A legacy shared copy set aside as it was, at `at` (see `copies`).
    pub fn kept_copy(&self, name: &str, at: i64) -> PathBuf {
        self.copies().join(format!("{name}-kept-{at}"))
    }

    /// The legacy resident sessions' own copies (see `copies`), outside the agent's folder, so a container sees only
    /// those bound into it.
    pub fn session_copies(&self) -> PathBuf {
        self.shown_before().join("agent-sessions-work")
    }

    /// A legacy resident session's own copies, for its place (see `copies`).
    pub fn session_copies_of(&self, place: Place) -> PathBuf {
        self.session_copies().join(place_name(place))
    }

    /// Where a legacy resident session's own copies are set aside (see `copies`).
    pub fn session_copies_aside(&self) -> PathBuf {
        self.session_copies().join("aside")
    }

    /// The build caches the legacy resident sessions share, one per copy (see `copies`).
    pub fn targets(&self) -> PathBuf {
        self.shown_before().join("agent-targets")
    }

    /// The legacy build cache for the copy named `name` (see `copies`).
    pub fn target(&self, name: impl AsRef<Path>) -> PathBuf {
        self.targets().join(name)
    }

    /// The places' own Claude Code sessions, outside the agent's home.
    pub fn sessions(&self) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join("agent-sessions"),
            _ => self.agent().join("sessions"),
        }
    }

    /// A place's own Claude Code sessions.
    pub fn session(&self, place: Place) -> PathBuf {
        self.sessions().join(place_name(place))
    }

    /// The places' own inboxes, outside the agent's home.
    pub fn session_inboxes(&self) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join("agent-inbox"),
            _ => self.agent().join("inbox"),
        }
    }

    /// A place's own inbox, given read only to the work there.
    pub fn session_inbox(&self, place: Place) -> PathBuf {
        self.session_inboxes().join(place_name(place))
    }

    /// The server's settings for Claude Code, outside the agent's reach (read only in its containers).
    pub fn claude_settings(&self) -> PathBuf {
        match self {
            Self::Legacy { data, other: None } => data.join(".agent-settings.json"),
            _ => self.agent().join("claude-settings.json"),
        }
    }

    /// The build slot's programs, outside the agent's folder (read only in the containers).
    pub fn build_slot(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("agent-tools"),
            Self::V2 { home, .. } => home.join("build-slot"),
        }
    }

    /// The build slot's lock, outside the agent's folder (read only in the containers: a lock needs no more).
    pub fn build_lock(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join("agent-locks").join("build.lock"),
            Self::V2 { home, .. } => home.join("run").join("build.lock"),
        }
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
        match self {
            Self::Legacy { data, .. } => data.join(".agent-requests"),
            Self::V2 { home, .. } => home.join("run").join("agent"),
        }
    }

    /// The server's private folder of the sockets of the keepers that hold the agents' jobs (see `agent_jobs`): apart
    /// from the sessions' (`request_sockets`), whose keepers a start sweeps.
    pub fn job_sockets(&self) -> PathBuf {
        match self {
            Self::Legacy { data, .. } => data.join(".agent-jobs"),
            Self::V2 { home, .. } => home.join("run").join("jobs"),
        }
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

    /// Where the web client is served from, as given: `POLYBIUS_WEB`; else, in the new layout, the program's `web/` if
    /// it is there; else `crates/web/dist`.
    pub fn web(&self) -> PathBuf {
        if let Ok(given) = std::env::var("POLYBIUS_WEB")
            && !given.trim().is_empty()
        {
            return PathBuf::from(given);
        }
        match self {
            Self::V2 { home, .. } if home.join("web").is_dir() => home.join("web"),
            _ => PathBuf::from(DEFAULT_WEB),
        }
    }

    /// Where Polybius builds its updates: `POLYBIUS_BUILD`; else the new layout's `build/` in the program's folder (when
    /// that is not in the data folder, as in a development checkout), else `polybius-build` in the home folder (for the
    /// tests, a folder of their own, which never touches the server's). None if there is no home folder.
    pub fn build(&self) -> Option<PathBuf> {
        match self {
            Self::V2 { home, data, .. } if !cfg!(test) && !home.starts_with(data) => {
                let given = std::env::var_os("POLYBIUS_BUILD").filter(|b| !b.is_empty()).map(PathBuf::from);
                std::path::absolute(given.unwrap_or_else(|| home.join("build"))).ok()
            }
            _ => build_folder(),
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

/// The folder an old data folder's `MOVED` names, if it has one.
pub fn read_moved(data: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(data.join(MOVED)).ok()?;
    let path = text.lines().find(|line| line.starts_with('/'))?.trim();
    Some(PathBuf::from(path))
}

/// Guards a workspace before it opens: a data folder whose `layout.json` says its workspace is there, but whose database
/// is not, is never given a new, empty one (it was moved, or lost: it is restored from a backup instead).
pub fn guard(layout: &Layout) -> Result<(), String> {
    // (The record names the installation's first workspace: one made after it has no database until it is made.)
    let recorded = match layout {
        Layout::V2 { workspace, .. } => read_record(layout.data()).is_some_and(|r| r.workspace == *workspace),
        Layout::Legacy { .. } => false,
    };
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

/// Notes in the new layout's data folder that its workspace is there, once its database is (see `guard`).
pub fn note_established(layout: &Layout) -> std::io::Result<()> {
    let Some(recorded) = layout.record() else { return Ok(()) };
    if read_record(layout.data()).is_none() && layout.database().exists() {
        write_record(layout.data(), &recorded)?;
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
    fn the_legacy_layout_keeps_every_path_where_it_was() {
        let data = PathBuf::from("/srv/workspace");
        let layout = Layout::legacy(&data);
        let at = |name: &str| data.join(name);
        let design = channel(7, "design", ChannelKind::Channel);
        assert_eq!(layout.root(), data.as_path());
        assert_eq!(layout.shown_before(), data.as_path());
        for (path, expected) in [
            (layout.lock(), at(".lock")),
            (layout.ignore_file(), at(".gitignore")),
            (layout.database(), at("polybius.db")),
            (layout.database_log(), at("polybius.db-wal")),
            (layout.database_index(), at("polybius.db-shm")),
            (layout.files(), at("files")),
            (layout.avatars(), at("avatars")),
            (layout.folders(), at("folders")),
            (layout.repositories(), at("repositories")),
            (layout.repository(7, "design"), at("repositories/7.git")),
            (layout.removed(), at("repositories/.removed")),
            (layout.channels(), at("channels")),
            (layout.instructions(), at("AGENTS.md")),
            (layout.instructions_history(), at("instructions-history")),
            (layout.push_key(), at("push.key")),
            (layout.keys(), at("keys")),
            (layout.signing_keys(), at("keys/signing")),
            (layout.environment(), at("env")),
            (layout.command_socket(), at("polybius.sock")),
            (layout.update_record(), at("update.json")),
            (layout.earlier_update_record(), at("deploy.json")),
            (layout.update_log(), at("update.log")),
            (layout.earlier_update_log(), at("deploy.log")),
            (layout.database_copies(), at("backups")),
            (layout.terminals(), at("terminals")),
            (layout.agent(), at("agent")),
            (layout.agent_home(), at("agent/home")),
            (layout.agent_tmp(), at("agent/tmp")),
            (layout.proposals(), at("agent/proposals")),
            (layout.proposal(), at("agent/proposals/AGENTS.md")),
            (layout.agent_inbox().unwrap(), at("agent/inbox")),
            (layout.outgoing(3), at("agent/outgoing-3.bundle")),
            (layout.copies(), at("agent/work")),
            (layout.copy("notes"), at("agent/work/notes")),
            (layout.kept_copy("notes", 19), at("agent/work/notes-kept-19")),
            (layout.copy_of(&design, "notes", None), at("agent/work/notes")),
            (layout.copy_of(&design, "notes", Some((4, Some(9)))), at("agent-sessions-work/4-9/notes")),
            (layout.copy_aside(&design, "notes", None, 19), at("agent/work/notes-kept-19")),
            (layout.copy_aside(&design, "notes", Some((4, None)), 19), at("agent-sessions-work/aside/4-0-notes-kept-19")),
            (layout.cache_of(&design, "notes"), at("agent-targets/notes")),
            (layout.session_copies(), at("agent-sessions-work")),
            (layout.session_copies_of((4, Some(9))), at("agent-sessions-work/4-9")),
            (layout.session_copies_of((4, None)), at("agent-sessions-work/4-0")),
            (layout.session_copies_aside(), at("agent-sessions-work/aside")),
            (layout.targets(), at("agent-targets")),
            (layout.target("notes"), at("agent-targets/notes")),
            (layout.sessions(), at("agent-sessions")),
            (layout.session((1, None)), at("agent-sessions/1-0")),
            (layout.session_inboxes(), at("agent-inbox")),
            (layout.session_inbox((4, Some(9))), at("agent-inbox/4-9")),
            (layout.claude_settings(), at(".agent-settings.json")),
            (layout.build_slot(), at("agent-tools")),
            (layout.build_lock(), at("agent-locks/build.lock")),
            (layout.request_sockets(), at(".agent-requests")),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(layout.channel(&design), Some(at("channels/design")));
        assert_eq!(layout.channel_data(&design), Some(at("channels/design/data")));
        assert_eq!(layout.channel(&channel(8, "direct", ChannelKind::Direct)), None);
        assert_eq!(layout.channel_data(&channel(9, ".hidden", ChannelKind::Channel)), Some(at("channels/9/data")));
        // (`POLYBIUS_AGENT_CLAUDE_CONFIG` aside, which no test sets.)
        if std::env::var("POLYBIUS_AGENT_CLAUDE_CONFIG").is_err() {
            assert_eq!(layout.claude_config(), at("agent/home/.claude"));
        }
        assert_eq!(layout.build(), Some(std::env::temp_dir().join(format!("polybius-build-test-{}", std::process::id()))));
        assert!(layout.overlaps(&at("agent/work")) && layout.overlaps(&data) && layout.overlaps(Path::new("/srv")));
        assert!(!layout.overlaps(Path::new("/srv/other")) && !layout.overlaps(Path::new("/srv/workspace-2")));
        assert_eq!(layout.chore_folders(&at("agent/work/notes")), vec![at("agent")]);
        assert_eq!(
            layout.chore_folders(&at("agent-sessions-work/4-9/notes")),
            vec![at("agent"), at("agent-sessions-work/4-9")]
        );
        assert_eq!(layout.home(), None);
        assert_eq!(layout.base_of(&at("agent-tools")), data.as_path());
    }

    #[test]
    fn the_new_layout_puts_each_thing_in_its_place() {
        let (home, data) = (PathBuf::from("/home/ada/.polybius"), PathBuf::from("/home/ada/polybius"));
        let before = PathBuf::from("/home/ada/polybius-data");
        let layout = Layout::v2(&home, &data, "atlas", "claude", Some(before.clone()));
        let w = |name: &str| data.join("workspaces/atlas").join(name);
        let h = |name: &str| home.join(name);
        let design = channel(7, "design", ChannelKind::Channel);
        assert_eq!(layout.root(), data.join("workspaces/atlas"));
        assert_eq!(layout.shown_before(), before.as_path());
        assert_eq!(layout.before(), Layout::legacy(&before));
        for (path, expected) in [
            (layout.lock(), data.join(".lock")),
            (layout.ignore_file(), data.join(".gitignore")),
            (layout.database(), w("workspace.db")),
            (layout.database_log(), w("workspace.db-wal")),
            (layout.database_index(), w("workspace.db-shm")),
            (layout.files(), w("files")),
            (layout.avatars(), w("avatars")),
            (layout.folders(), w("folders")),
            (layout.repositories(), w("channels")),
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
            (layout.agent(), w("agents/claude")),
            (layout.agent_home(), w("agents/claude/home")),
            (layout.agent_tmp(), w("agents/claude/home/tmp")),
            (layout.proposals(), w("agents/claude/home/proposals")),
            (layout.proposal(), w("agents/claude/home/proposals/AGENTS.md")),
            (layout.outgoing(3), w("agents/claude/outgoing/3.bundle")),
            (layout.copy_of(&design, "notes", None), w("channels/design/copies/claude")),
            (layout.copy_of(&design, "notes", Some((4, Some(9)))), w("channels/design/copies/claude@4-9")),
            (layout.copy_aside(&design, "notes", None, 19), w("channels/design/copies/claude@kept-19")),
            (layout.copy_aside(&design, "notes", Some((4, None)), 19), w("channels/design/copies/claude@4-0-kept-19")),
            (layout.cache_of(&design, "notes"), w("channels/design/copies/claude@cache")),
            (layout.sessions(), w("agents/claude/sessions")),
            (layout.session((1, None)), w("agents/claude/sessions/1-0")),
            (layout.session_inboxes(), w("agents/claude/inbox")),
            (layout.session_inbox((4, Some(9))), w("agents/claude/inbox/4-9")),
            (layout.claude_settings(), w("agents/claude/claude-settings.json")),
            (layout.build_slot(), h("build-slot")),
            (layout.build_lock(), h("run/build.lock")),
            (layout.request_sockets(), h("run/agent")),
            // (The legacy places, where the workspace was before.)
            (layout.copies(), before.join("agent/work")),
            (layout.session_copies(), before.join("agent-sessions-work")),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(layout.agent_inbox(), None);
        assert_eq!(layout.copies_of_channel(&design, "notes"), vec![w("channels/design/copies")]);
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
        assert!(!layout.overlaps(Path::new("/home/ada/polybius-2")) && !layout.overlaps(&before));
        assert_eq!(layout.private_folders(), vec![data.clone(), home.clone()]);
        assert_eq!(layout.home(), Some(home.as_path()));
        assert_eq!(layout.data(), data.as_path());
        let recorded = layout.record().unwrap();
        assert_eq!(Layout::from_record(&data, &recorded), layout);
    }

    #[test]
    fn another_agent_has_its_own_folders_in_both_layouts() {
        let data = PathBuf::from("/srv/workspace");
        let at = |name: &str| data.join(name);
        let design = channel(7, "design", ChannelKind::Channel);
        let first = Layout::legacy(&data);
        let aria = first.for_agent(Some("aria"));
        assert_eq!(aria.other_agent(), Some("aria"));
        assert_eq!(aria.for_agent(None), first);
        for (path, expected) in [
            (aria.agent(), at("agents/aria")),
            (aria.agent_home(), at("agents/aria/home")),
            (aria.claude_config(), at("agents/aria/home/.claude")),
            (aria.agent_tmp(), at("agents/aria/home/tmp")),
            (aria.proposals(), at("agents/aria/home/proposals")),
            (aria.outgoing(3), at("agents/aria/outgoing/3.bundle")),
            (aria.copy_of(&design, "notes", None), at("channels/design/copies/aria")),
            (aria.copy_of(&design, "notes", Some((4, Some(9)))), at("channels/design/copies/aria@4-9")),
            (aria.copy_aside(&design, "notes", None, 19), at("channels/design/copies/aria@kept-19")),
            (aria.cache_of(&design, "notes"), at("channels/design/copies/aria@cache")),
            (aria.sessions(), at("agents/aria/sessions")),
            (aria.session((1, None)), at("agents/aria/sessions/1-0")),
            (aria.session_inbox((4, Some(9))), at("agents/aria/inbox/4-9")),
            (aria.claude_settings(), at("agents/aria/claude-settings.json")),
            // (What is the workspace's is the same for every agent: the build slot is shared.)
            (aria.database(), first.database()),
            (aria.repository(7, "design"), first.repository(7, "design")),
            (aria.build_slot(), first.build_slot()),
            (aria.build_lock(), first.build_lock()),
            (aria.request_sockets(), first.request_sockets()),
            (aria.instructions(), first.instructions()),
        ] {
            assert_eq!(path, expected);
        }
        assert_eq!(aria.agent_inbox(), None);
        assert_eq!(
            aria.agent_folders(),
            vec![
                at("agents/aria/home"),
                at("agents/aria/home/proposals"),
                at("agents/aria/home/tmp"),
                at("agents/aria/outgoing"),
                at("agents/aria/sessions"),
                at("agents/aria/inbox")
            ]
        );
        assert_eq!(
            aria.chore_folders(&at("channels/design/copies/aria")),
            vec![at("agents/aria"), at("channels/design/copies")]
        );
        // The first agent's folders are where they always were, and a channel's deletion finds the others' copies too.
        assert_eq!(first.agent(), at("agent"));
        assert_eq!(first.copy_of(&design, "notes", None), at("agent/work/notes"));
        assert!(first.copies_of_channel(&design, "notes").contains(&at("channels/design/copies")));
        // In the new layout, beside the first agent's folder.
        let (home, root) = (PathBuf::from("/home/ada/.polybius"), PathBuf::from("/home/ada/polybius"));
        let v2 = Layout::v2(&home, &root, "atlas", "claude", None);
        let w = |name: &str| root.join("workspaces/atlas").join(name);
        let bo = v2.for_agent(Some("bo"));
        assert_eq!(bo.agent(), w("agents/bo"));
        assert_eq!(bo.copy_of(&design, "notes", Some((4, None))), w("channels/design/copies/bo@4-0"));
        assert_eq!(bo.claude_settings(), w("agents/bo/claude-settings.json"));
        assert_eq!(v2.agent(), w("agents/claude"));
        assert_eq!(bo.record(), v2.record(), "the record names the first agent");
    }

    #[test]
    fn every_agents_build_folders_are_found() {
        let data = std::env::temp_dir().join(format!("polybius-layout-builds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = Layout::legacy(&data);
        let design = channel(7, "design", ChannelKind::Channel);
        let aria = layout.for_agent(Some("aria"));
        for folder in [
            layout.target("notes"),
            layout.copy("notes"),
            aria.cache_of(&design, "notes"),
            aria.copy_of(&design, "notes", None),
            aria.copy_of(&design, "notes", Some((4, None))),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let found: Vec<PathBuf> = aria.copy_build_folders().into_iter().map(|(_, path)| path).collect();
        assert_eq!(
            found,
            vec![
                layout.target("notes"),
                layout.copy("notes").join("target"),
                aria.cache_of(&design, "notes"),
                aria.copy_of(&design, "notes", None).join("target"),
            ]
        );
        assert_eq!(layout.copy_build_folders().len(), 4, "the same, whichever agent asks");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_data_folder_says_which_layout_it_has() {
        let root = std::env::temp_dir().join(format!("polybius-layout-found-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Some(root.join("home"));
        // A new data folder: the new layout, its program in the folder given.
        let new = root.join("new");
        match Layout::found_with(new.clone(), home.clone(), true) {
            Layout::V2 { home: found, data, agent, .. } => {
                assert_eq!((found, data), (root.join("home"), new.clone()));
                assert_eq!(agent, default_agent());
            }
            other => panic!("{other:?}"),
        }
        // A legacy one: its database at its top.
        let old = root.join("old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("polybius.db"), b"").unwrap();
        assert_eq!(Layout::found_with(old.clone(), home.clone(), true), Layout::legacy(&old));
        // Something else: legacy too.
        let other = root.join("other");
        std::fs::create_dir_all(other.join("files")).unwrap();
        assert_eq!(Layout::found_with(other.clone(), home.clone(), true), Layout::legacy(&other));
        // Recorded: as it says (its program's folder recorded, not the one given).
        let recorded = root.join("recorded");
        let layout = Layout::v2(root.join("elsewhere"), &recorded, "atlas", "claude", Some(old.clone()));
        std::fs::create_dir_all(&recorded).unwrap();
        write_record(&recorded, &layout.record().unwrap()).unwrap();
        assert_eq!(Layout::found_with(recorded.clone(), home.clone(), true), layout);
        // Moved: the folder it names (once).
        std::fs::write(old.join(MOVED), format!("Moved to:\n{}\n", recorded.display())).unwrap();
        assert_eq!(Layout::found_with(old.clone(), home.clone(), true), layout);
        // A data folder with its workspace and no record (restored, say): its one workspace and agent.
        let restored = root.join("restored");
        std::fs::create_dir_all(restored.join("workspaces/atlas/agents/ada")).unwrap();
        assert_eq!(
            Layout::found_with(restored.clone(), home.clone(), true),
            Layout::v2(root.join("home"), &restored, "atlas", "ada", None)
        );
        // No program's folder given: `.polybius` in the data folder.
        assert_eq!(Layout::found_with(new.clone(), None, true).home(), Some(new.join(".polybius").as_path()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_recorded_workspace_without_its_database_is_never_made_anew() {
        let root = std::env::temp_dir().join(format!("polybius-layout-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::v2(root.join("home"), root.join("data"), "main", "claude", None);
        layout.establish().unwrap();
        // New: nothing recorded yet, so it opens (and makes its database).
        assert!(guard(&layout).is_ok());
        note_established(&layout).unwrap();
        assert!(read_record(layout.data()).is_none(), "not recorded before its database is there");
        std::fs::write(layout.database(), b"").unwrap();
        note_established(&layout).unwrap();
        assert_eq!(read_record(layout.data()), layout.record());
        assert!(guard(&layout).is_ok());
        std::fs::remove_file(layout.database()).unwrap();
        assert!(guard(&layout).unwrap_err().contains("does not make an empty one"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_repositories_on_disk_are_found_by_their_channel() {
        let data = std::env::temp_dir().join(format!("polybius-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = Layout::legacy(&data);
        assert!(layout.repositories_on_disk().is_empty());
        for name in ["2.git", "10.git", "notes.git", ".removed"] {
            std::fs::create_dir_all(layout.repositories().join(name)).unwrap();
        }
        assert_eq!(layout.repositories_on_disk(), vec![(2, layout.repository(2, "")), (10, layout.repository(10, ""))]);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn names_make_folder_names() {
        assert_eq!(folder_slug("Atlas").as_deref(), Some("atlas"));
        assert_eq!(folder_slug("  My team / 2026 ").as_deref(), Some("my-team-2026"));
        assert_eq!(folder_slug("…"), None);
    }
}
