//! Where Polybius keeps everything on disk: one `Layout`, the single source of every path the server uses (the
//! database, the repositories, the attachments, the agent's folders, the sockets, the update's record, the program and
//! its web client). Nothing else in the server joins a name onto a folder of its own to find one of these: it asks the
//! layout, so a new layout changes them all in one place.
//!
//! Every version so far keeps a workspace in one data folder (`Layout::Legacy`, `POLYBIUS_DATA` in `README.md`): its
//! database at the top, everything else in folders beside it, the program and its web client wherever they were
//! installed.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use polybius_protocol::{Channel, Id};

use crate::jobs::Place;

/// The data folder, unless `POLYBIUS_DATA` says otherwise.
const DEFAULT_DATA: &str = "data";
/// The web client's build (`trunk build` in `crates/web`), unless `POLYBIUS_WEB` says otherwise.
const DEFAULT_WEB: &str = "crates/web/dist";

/// The server's binary, as it was started.
static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Where a workspace and the program that serves it are on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Everything in one data folder, as every version so far keeps it: the database at its top, the repositories,
    /// attachments, pictures, the agent's folders and the sockets beside it; the program and its web client where they
    /// were installed (`POLYBIUS_WEB`), the updates built in `POLYBIUS_BUILD` (else `~/polybius-build`).
    Legacy {
        /// The data folder.
        data: PathBuf,
    },
}

impl Layout {
    /// The layout of the workspace in the data folder `data`.
    pub fn legacy(data: impl Into<PathBuf>) -> Self {
        Self::Legacy { data: data.into() }
    }

    /// The layout of the workspace in the folder given, else in `POLYBIUS_DATA`, else in `data`.
    pub fn from_folder(given: Option<PathBuf>) -> Self {
        Self::legacy(
            given.unwrap_or_else(|| PathBuf::from(std::env::var("POLYBIUS_DATA").unwrap_or_else(|_| DEFAULT_DATA.into()))),
        )
    }

    /// The same layout with its folders made absolute and their links resolved (they must exist), so the paths handed
    /// to other programs (the transcription command, the agent's container) work wherever they run.
    pub fn resolved(&self) -> std::io::Result<Self> {
        match self {
            Self::Legacy { data } => Ok(Self::legacy(std::fs::canonicalize(data)?)),
        }
    }

    /// The workspace's root: the folder that holds it all (the data folder). Every folder of the workspace is made real
    /// from it down (see `work::real_folders`), and the agent's files are opened from it (the agent's container shows
    /// a view of its own instead: see `work::view`).
    pub fn root(&self) -> &Path {
        match self {
            Self::Legacy { data } => data,
        }
    }

    /// The data folder whose own paths the agent's container showed before it showed a fixed view (`work::view`): the
    /// paths it showed there lead to their new places for a while, so what the agent wrote before still resolves.
    pub fn shown_before(&self) -> &Path {
        match self {
            Self::Legacy { data } => data,
        }
    }

    /// Whether the folder `path` is one of the workspace's own, lies in one, or holds one: no import, backup, build or
    /// folder given to an agent may be there.
    pub fn overlaps(&self, path: &Path) -> bool {
        match self {
            Self::Legacy { data } => path.starts_with(data) || data.starts_with(path),
        }
    }

    // The workspace.

    /// The lock a process holds while it uses the workspace (see `lock_workspace`).
    pub fn lock(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join(".lock"),
        }
    }

    /// The file that keeps the data folder out of git, should it lie in a checkout.
    pub fn ignore_file(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join(".gitignore"),
        }
    }

    /// The workspace's database.
    pub fn database(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("polybius.db"),
        }
    }

    /// The database's write-ahead log.
    pub fn database_log(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("polybius.db-wal"),
        }
    }

    /// The database's shared memory index.
    pub fn database_index(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("polybius.db-shm"),
        }
    }

    /// Where attachments are kept, each named by its id.
    pub fn files(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("files"),
        }
    }

    /// Where pictures are kept: each person's by their id, each channel's (`channel-{id}`), the workspace's icon.
    pub fn avatars(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("avatars"),
        }
    }

    /// Where the conversations' project folders from before every channel was a repository are kept, each named by its
    /// channel's id (brought into their repositories at the start, then set aside in `.migrated/`).
    pub fn folders(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("folders"),
        }
    }

    /// The folder of the hosted repositories.
    pub fn repositories(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("repositories"),
        }
    }

    /// Where the channel `id` (its slug `slug`) has its hosted repository.
    pub fn repository(&self, id: Id, slug: &str) -> PathBuf {
        match self {
            // (Named by the channel's id alone: its slug names nothing here.)
            Self::Legacy { .. } => {
                let _ = slug;
                self.repositories().join(format!("{id}.git"))
            }
        }
    }

    /// The hosted repositories there are on disk, each with its channel's id.
    pub fn repositories_on_disk(&self) -> Vec<(Id, PathBuf)> {
        match self {
            // (Each named `{channel id}.git` in their folder.)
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
        }
    }

    /// Where repositories that are no longer a channel's are set aside, for an admin of the server to find.
    pub fn removed(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("repositories").join(".removed"),
        }
    }

    /// The folder of the channels' own directories.
    pub fn channels(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join(crate::channel_data::CHANNELS),
        }
    }

    /// A channel's own directory, meant to hold everything about it outside the database (none for a direct
    /// conversation).
    pub fn channel(&self, channel: &Channel) -> Option<PathBuf> {
        match self {
            Self::Legacy { data } => crate::channel_data::channel_folder(data, channel),
        }
    }

    /// A channel's data folder, for its large, changing files outside git (none for a direct conversation).
    pub fn channel_data(&self, channel: &Channel) -> Option<PathBuf> {
        self.channel(channel).map(|own| own.join(crate::channel_data::DATA))
    }

    /// The workspace's instructions for agents.
    pub fn instructions(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join(crate::work::INSTRUCTIONS),
        }
    }

    /// Where the versions of the instructions an approved proposal replaced are kept.
    pub fn instructions_history(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("instructions-history"),
        }
    }

    /// The key that signs notifications to people's devices.
    pub fn push_key(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("push.key"),
        }
    }

    /// The folder of Polybius's own keys besides the push key (kept in the backups, never shown to an agent).
    pub fn keys(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("keys"),
        }
    }

    /// The keys that sign the commits Polybius brings in, one per person and per agent (see `signing`).
    pub fn signing_keys(&self) -> PathBuf {
        self.keys().join("signing")
    }

    /// The server's environment file, which its service reads (kept in the backups).
    pub fn environment(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("env"),
        }
    }

    /// The command line's socket, while the server runs.
    pub fn command_socket(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("polybius.sock"),
        }
    }

    /// What an update leaves for the server that comes after it.
    pub fn update_record(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("update.json"),
        }
    }

    /// Where an earlier version kept the update's record (read when the new one is not there yet).
    pub fn earlier_update_record(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("deploy.json"),
        }
    }

    /// The last update's log.
    pub fn update_log(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("update.log"),
        }
    }

    /// Where an earlier version kept the update's log.
    pub fn earlier_update_log(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("deploy.log"),
        }
    }

    /// Where an update copies the database before it installs, when backups go nowhere.
    pub fn database_copies(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("backups"),
        }
    }

    /// Where the admins' terminals are kept while the server is stopped, and those that ended until an admin deletes
    /// them: each its scrollback and what is known of it (they may show secrets, so the folder is the server user's
    /// alone, and never in a backup).
    pub fn terminals(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("terminals"),
        }
    }

    // The agent.

    /// The agent's folder: its home, its copies, its proposals, its own files (each shown where its view says, see
    /// `work::view`).
    pub fn agent(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent"),
        }
    }

    /// The agent's home, where it keeps what is its own (its memory, its tools).
    pub fn agent_home(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent").join("home"),
        }
    }

    /// Where Claude Code keeps the agent's sign-in, settings and memory: in its home, unless
    /// `POLYBIUS_AGENT_CLAUDE_CONFIG` says otherwise.
    pub fn claude_config(&self) -> PathBuf {
        match std::env::var("POLYBIUS_AGENT_CLAUDE_CONFIG") {
            Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
            _ => self.agent_home().join(".claude"),
        }
    }

    /// The agent's own files beside its home, kept between pieces of work (its home's `tmp` in its container).
    pub fn agent_tmp(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent").join("tmp"),
        }
    }

    /// Where the agent writes what it proposes (the workspace's instructions).
    pub fn proposals(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent").join("proposals"),
        }
    }

    /// Where the agent writes its proposal for the workspace's instructions.
    pub fn proposal(&self) -> PathBuf {
        self.proposals().join(crate::work::INSTRUCTIONS)
    }

    /// The shared inbox earlier versions gave the agent in its folder, emptied at the start (see `inbox::empty`).
    pub fn agent_inbox(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent").join("inbox"),
        }
    }

    /// Where the commits of a copy leave its container, as the bundle numbered `n`.
    pub fn outgoing(&self, n: u64) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent").join(format!("outgoing-{n}.bundle")),
        }
    }

    /// The agent's shared copies of the channels' repositories, each named after its repository (see `work`).
    pub fn copies(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent").join("work"),
        }
    }

    /// The shared copy named `name`.
    pub fn copy(&self, name: &str) -> PathBuf {
        self.copies().join(name)
    }

    /// A shared copy set aside as it was, at `at`, when what it held could not be kept on a branch.
    pub fn kept_copy(&self, name: &str, at: i64) -> PathBuf {
        self.copies().join(format!("{name}-kept-{at}"))
    }

    /// The resident sessions' own copies, outside the agent's folder, so a container sees only those bound into it.
    pub fn session_copies(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-sessions-work"),
        }
    }

    /// A resident session's own copies, for its place.
    pub fn session_copies_of(&self, place: Place) -> PathBuf {
        self.session_copies().join(place_name(place))
    }

    /// Where a resident session's own copies are set aside as they were, when what they held could not be kept.
    pub fn session_copies_aside(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-sessions-work").join("aside"),
        }
    }

    /// The build caches the resident sessions share, one per copy, outside the agent's folder.
    pub fn targets(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-targets"),
        }
    }

    /// The build cache the resident sessions share for the copy named `name`.
    pub fn target(&self, name: impl AsRef<Path>) -> PathBuf {
        self.targets().join(name)
    }

    /// The places' own Claude Code sessions, outside the agent's folder.
    pub fn sessions(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-sessions"),
        }
    }

    /// A place's own Claude Code sessions.
    pub fn session(&self, place: Place) -> PathBuf {
        self.sessions().join(place_name(place))
    }

    /// The places' own inboxes, outside the agent's folder.
    pub fn session_inboxes(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-inbox"),
        }
    }

    /// A place's own inbox, given read only to the work there.
    pub fn session_inbox(&self, place: Place) -> PathBuf {
        self.session_inboxes().join(place_name(place))
    }

    /// The server's settings for Claude Code, outside the agent's reach (read only in its containers).
    pub fn claude_settings(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join(".agent-settings.json"),
        }
    }

    /// The build slot's programs, outside the agent's folder (read only in the containers).
    pub fn build_slot(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-tools"),
        }
    }

    /// The build slot's lock, outside the agent's folder (read only in the containers: a lock needs no more).
    pub fn build_lock(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join("agent-locks").join("build.lock"),
        }
    }

    /// The server's private folder of the sockets each piece of work asks it through (approvals, workspace tools).
    pub fn request_sockets(&self) -> PathBuf {
        match self {
            Self::Legacy { data } => data.join(".agent-requests"),
        }
    }

    // The program.

    /// The server's binary, as it was started (once an update renames it, the system names it by its new name, so it
    /// is remembered at the start). None if the system cannot tell.
    pub fn program(&self) -> Option<PathBuf> {
        match self {
            Self::Legacy { .. } => PROGRAM
                .get_or_init(|| {
                    let exe = std::env::current_exe().ok()?;
                    // (Replaced by hand while it ran, the system calls it deleted.)
                    let shown = exe.to_string_lossy().into_owned();
                    Some(shown.strip_suffix(" (deleted)").map_or(exe, PathBuf::from))
                })
                .clone(),
        }
    }

    /// Where the web client is served from (`POLYBIUS_WEB`, else `crates/web/dist`), as given.
    pub fn web(&self) -> PathBuf {
        match self {
            Self::Legacy { .. } => PathBuf::from(std::env::var("POLYBIUS_WEB").unwrap_or_else(|_| DEFAULT_WEB.to_owned())),
        }
    }

    /// Where Polybius builds its updates: `POLYBIUS_BUILD`, else `polybius-build` in the home folder (for the tests, a
    /// folder of their own, which never touches the server's). None if there is no home folder.
    pub fn build(&self) -> Option<PathBuf> {
        match self {
            Self::Legacy { .. } => build_folder(),
        }
    }
}

/// How a place's own folders are named: `<channel>-<thread, or 0>`.
fn place_name(place: Place) -> String {
    format!("{}-{}", place.0, place.1.unwrap_or(0))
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
mod tests {
    use polybius_protocol::ChannelKind;

    use super::*;

    fn channel(id: Id, slug: &str, kind: ChannelKind) -> Channel {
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
            (layout.agent_inbox(), at("agent/inbox")),
            (layout.outgoing(3), at("agent/outgoing-3.bundle")),
            (layout.copies(), at("agent/work")),
            (layout.copy("notes"), at("agent/work/notes")),
            (layout.kept_copy("notes", 19), at("agent/work/notes-kept-19")),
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
        let design = channel(7, "design", ChannelKind::Channel);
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
}
