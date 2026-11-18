//! Moving a workspace from the legacy layout (everything in one data folder) to the new one (the program in
//! `~/.polybius/`, the data in `~/polybius/`: see `layout`), by itself, once.
//!
//! When: a version that knows the new layout first serves on the old folders (so an update can still be rolled back);
//! once it has served for a while, it restarts at the agent's safe point (as an update does), and its next start moves
//! the folders before it opens the workspace, then restarts into the program in its new folder. `polybius layout migrate`
//! asks for it at once (the server stopped: the command moves them itself), `--dry-run` only says what it would do.
//! `POLYBIUS_LAYOUT=legacy` holds the workspace where it is; a move that failed (and was undone) is not tried again by
//! itself.
//!
//! How: everything moves by renames on one filesystem (refused otherwise), each step recorded in a journal in the old
//! data folder (`.migrating-to`) as it is done, so a move cut short (the server killed, the power gone) goes on at the
//! next start, and a move that fails is undone, step by step, newest first. The program and its web client are copied
//! (a program folder of their own, marked as such), and the old binary becomes a link to the new one. The environment
//! file moves into the program's folder with its paths rewritten (its first version kept as `env.before-layout`), the
//! systemd unit is rewritten to run the new program with it (see `systemd`), and the backups' folder becomes
//! `polybius-backup/` in the folder that held it. The old data folder keeps what still finds the workspace from there: a
//! `MOVED` file naming the new folder, its `env` as a link to the new one, a link for each channel's data folder and
//! repository, and a folder named `polybius.db`, so an earlier version started on it stops rather than make an empty
//! workspace (the new data folder has one too). `polybius layout undo` (the server stopped) puts everything back from the
//! record kept in the new data folder; `polybius layout cleanup` removes what the old folder keeps, and the record.

use std::path::{Path, PathBuf};

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};

use super::{Layout, Recorded, folder_slug, program};

/// The journal of a move under way, in the old data folder: its plan and how far it went.
pub const JOURNAL: &str = ".migrating-to";
/// The mark in the new data folder while a move is under way: the old folder's path (its journal is there).
pub const UNDER_WAY: &str = ".migrating-from";
/// The mark that asks the next start to move the workspace (left by the restart that moves it).
pub const DUE: &str = ".migrate-at-start";
/// Left in the old data folder when a move failed and was undone: why. No move is tried again by itself until
/// `polybius layout migrate`.
pub const FAILED: &str = "layout-migration-failed";
/// Left in the old data folder by `polybius layout undo`: the workspace stays in the legacy layout until `polybius layout
/// migrate`.
pub const HELD: &str = "layout-held";
/// The record of the move done, in the new data folder, for `polybius layout undo` (until `polybius layout cleanup`).
pub const RECORD: &str = "layout-moves.json";
/// What a file replaced by the move is kept as, beside it.
pub const BEFORE: &str = ".before-layout";
/// The variables of the environment file whose paths the move changes.
const MOVED_VARIABLES: [&str; 6] =
    ["POLYBIUS_DATA", "POLYBIUS_WEB", "POLYBIUS_BUILD", "POLYBIUS_AGENT_CLAUDE_CONFIG", "CARGO_TARGET_DIR", "POLYBIUS_BACKUPS"];

/// What the workspace's database says that the move needs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Facts {
    /// Each channel: its id, its slug, and whether it is a channel (not a direct conversation).
    pub channels: Vec<(Id, String, bool)>,
    /// Each hosted repository's name (the agent's copies are named after it), with its channel.
    pub repositories: Vec<(String, Id)>,
    /// The workspace's name, if one is set.
    pub name: Option<String>,
    /// The folder backups go to, as set (none: `POLYBIUS_BACKUPS`, if anything).
    pub backup_folder: Option<String>,
}

impl Facts {
    /// Reads them from the workspace's database.
    pub async fn read(db: &crate::db::Db) -> crate::error::ApiResult<Facts> {
        let mut facts = Facts::default();
        {
            let conn = db.conn().await;
            let mut rows = conn.query("SELECT id, name, kind FROM channels", ()).await?;
            while let Some(row) = rows.next().await? {
                facts.channels.push((row.get(0)?, row.get(1)?, row.get::<String>(2)? == "channel"));
            }
            drop(rows);
            let mut rows = conn.query("SELECT name, channel_id FROM repositories WHERE name IS NOT NULL", ()).await?;
            while let Some(row) = rows.next().await? {
                facts.repositories.push((row.get(0)?, row.get(1)?));
            }
        }
        facts.name = crate::db::setting(db, "space_name").await?;
        facts.backup_folder = crate::db::setting(db, "backup_folder").await?.filter(|f| !f.trim().is_empty());
        Ok(facts)
    }

    /// The folder of the channel `id`'s own directory (its slug, else its number), if it is a channel.
    fn folder_of(&self, id: Id) -> Option<String> {
        let (_, slug, _) = self.channels.iter().find(|(known, _, is_channel)| *known == id && *is_channel)?;
        Some(super::channel_folder_name(id, slug))
    }

    /// The channel whose copies are named `name` (its repository's name, or its number).
    fn channel_of_copy(&self, name: &str) -> Option<Id> {
        let found = self.repositories.iter().find(|(repository, _)| repository == name).map(|(_, id)| *id);
        found.or_else(|| name.parse::<Id>().ok().filter(|id| self.channels.iter().any(|(known, _, _)| known == id)))
    }
}

/// What the running program says that the move needs: where its binary, its web client, its build folder and its
/// environment file are, and its systemd unit.
#[derive(Clone, Debug, Default)]
pub struct Installed {
    /// The user's home folder.
    pub user_home: PathBuf,
    /// The server's binary (its links resolved), if known.
    pub binary: Option<PathBuf>,
    /// The web client it serves, if it is a folder of its own (not a checkout's build).
    pub web: Option<PathBuf>,
    /// Where it builds its updates, if Polybius made that folder (marked).
    pub build: Option<PathBuf>,
    /// The systemd unit that runs it, if one does.
    pub unit: Option<PathBuf>,
    /// Whether systemd is told to read its units again once the unit is rewritten (not in the tests).
    pub reload: bool,
}

impl Installed {
    /// What the program running now says.
    pub fn now(layout: &Layout) -> Option<Installed> {
        let user_home = program::user_home()?;
        let real = |path: PathBuf| std::fs::canonicalize(&path).ok();
        let binary = layout.program().and_then(real);
        let web =
            real(crate::deploy::web(layout)).filter(|w| w.join("index.html").is_file() && !w.ends_with("crates/web/dist"));
        let build = layout.build().filter(|b| b.join(".git").join("polybius-build").is_file()).and_then(real);
        let unit = super::systemd::find(
            &super::systemd::units_folder(&user_home),
            &user_home,
            binary.as_deref(),
            &layout.environment(),
        );
        Some(Installed { user_home, binary, web, build, unit, reload: true })
    }
}

/// Where the move takes the workspace: the program's folder, the data folder, the workspace's and the agent's folder
/// names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub home: PathBuf,
    pub data: PathBuf,
    pub workspace: String,
    pub agent: String,
}

impl Target {
    /// The usual places: `POLYBIUS_HOME` else `~/.polybius`, `~/polybius`, the workspace named after its name (else
    /// `main`), the agent after its username.
    pub fn usual(facts: &Facts, user_home: &Path) -> Target {
        let home = std::env::var_os("POLYBIUS_HOME")
            .filter(|h| !h.is_empty())
            .map_or_else(|| user_home.join(program::FOLDER), PathBuf::from);
        let workspace = facts.name.as_deref().and_then(folder_slug).unwrap_or_else(super::default_workspace);
        Target { home, data: user_home.join(program::DATA), workspace, agent: super::default_agent() }
    }

    /// The new layout there, moved from `from`.
    pub fn layout(&self, from: &Path) -> Layout {
        Layout::v2(&self.home, &self.data, &self.workspace, &self.agent, Some(from.to_owned()))
    }
}

/// One step of a move, undone by its opposite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Makes a folder (and those above it that are missing), only its user's if `private`.
    Folder { path: PathBuf, private: bool },
    /// Moves a file or folder by renaming it (the folders above its new place made first). An empty folder in its
    /// place (a place the agent's container shows something over) is taken away first.
    Rename { from: PathBuf, to: PathBuf },
    /// Copies a file or folder (the program, its web client).
    Copy { from: PathBuf, to: PathBuf },
    /// Writes a file, made new (`MOVED`, `layout.json`, a note).
    Write { path: PathBuf, text: String },
    /// Makes a link at `at`, to `to`.
    Link { at: PathBuf, to: PathBuf },
    /// Replaces the file at `at` with a link to `to`, keeping it as `<at>.before-layout`.
    Relink { at: PathBuf, to: PathBuf },
    /// Rewrites an environment file's variables (`set`: each new value, or none to remove it), keeping it first as
    /// `<path>.before-layout`.
    Environment { path: PathBuf, set: Vec<(String, Option<String>)> },
    /// Rewrites the systemd unit at `path` to run `exec` with the environment file `environment` (which replaces
    /// `old_environment`), the old paths in it (`moved`) put as the new ones, keeping it as `<path>.before-layout`; and
    /// tells systemd (if `reload`).
    Unit {
        path: PathBuf,
        user_home: PathBuf,
        exec: String,
        old_environment: PathBuf,
        environment: String,
        moved: Vec<(PathBuf, PathBuf)>,
        reload: bool,
    },
}

impl Step {
    /// The step in words, for the dry run.
    fn said(&self) -> String {
        match self {
            Step::Folder { path, .. } => format!("make     {}", path.display()),
            Step::Rename { from, to } => format!("move     {}\n      to {}", from.display(), to.display()),
            Step::Copy { from, to } => format!("copy     {}\n      to {}", from.display(), to.display()),
            Step::Write { path, .. } => format!("write    {}", path.display()),
            Step::Link { at, to } => format!("link     {}\n      to {}", at.display(), to.display()),
            Step::Relink { at, to } => {
                format!("replace  {} (kept as {BEFORE})\n with a link to {}", at.display(), to.display())
            }
            Step::Environment { path, set } => {
                let changes: Vec<String> = set
                    .iter()
                    .map(|(name, value)| match value {
                        Some(value) => format!("{name}={value}"),
                        None => format!("{name} removed"),
                    })
                    .collect();
                format!("rewrite  {} ({})", path.display(), changes.join(", "))
            }
            Step::Unit { path, exec, environment, .. } => {
                format!("rewrite  {} (ExecStart={exec}, EnvironmentFile={environment}), then reload systemd", path.display())
            }
        }
    }
}

/// A move, planned: from the old data folder to the target, step by step; what it leaves where it is; and why it
/// cannot be made, if it cannot.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    /// The old data folder.
    pub from: PathBuf,
    pub to: Target,
    pub steps: Vec<Step>,
    /// What it leaves where it is, said.
    pub notes: Vec<String>,
    /// Why it cannot be made (none: it can).
    pub problems: Vec<String>,
    /// The settings that point at the old folders, as they were, put back by an undo.
    #[serde(default)]
    pub settings: Vec<(String, Option<String>)>,
}

/// The journal of a move: its plan, and each step done with the folders made for it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Journal {
    pub plan: Plan,
    pub done: Vec<Done>,
}

/// A step done: its number, and the folders made for it (outermost first), taken away when it is undone.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Done {
    pub step: usize,
    #[serde(default)]
    pub made: Vec<PathBuf>,
}

/// The device a path is on (its nearest folder that is there).
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    path.ancestors().find_map(|at| std::fs::metadata(at).ok()).map(|m| m.dev())
}

/// Whether this user may make and rename things in the folder `path`.
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: `name` is a string ended by a zero byte, alive for the call; access only reads it.
    unsafe { libc::access(name.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// Whether something is at `path` (a link too).
fn there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// The entries of a folder, by name, sorted (none if it is not a real folder).
fn entries(folder: &Path) -> Vec<(String, PathBuf)> {
    if !std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
        return Vec::new();
    }
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    found.sort();
    found
}

/// Plans the move of the workspace in the legacy data folder `from` to `to`, from what the database says (`facts`) and
/// the program running (`installed`). Reads only.
pub fn plan(from: &Path, to: &Target, facts: &Facts, installed: &Installed) -> Plan {
    let old = Layout::legacy(from);
    let new = to.layout(from);
    let mut plan = Plan {
        from: from.to_owned(),
        to: to.clone(),
        steps: Vec::new(),
        notes: Vec::new(),
        problems: Vec::new(),
        settings: vec![("backup_folder".to_owned(), facts.backup_folder.clone())],
    };
    // Where it may go: an empty or new data folder and program folder, on the same filesystem as the old one.
    for (folder, what) in [(&to.data, "data folder"), (&to.home, "program's folder")] {
        if !super::empty_or_absent(folder) {
            plan.problems
                .push(format!("The new {what}, {}, has something in it already: empty it or move it away.", folder.display()));
        }
        if device(folder) != device(from) {
            plan.problems.push(format!(
                "The new {what}, {}, is not on the same disk as {}: everything moves by renames, on one disk.",
                folder.display(),
                from.display()
            ));
        }
    }
    // (The agent's home has the places its container shows its proposals and own files over: empty, they make way.)
    for shown in ["proposals", "tmp"] {
        let place = old.agent_home().join(shown);
        if !super::empty_or_absent(&place) {
            plan.problems.push(format!(
                "{} has something in it, where the agent's {shown} are to go: move what it holds into {}.",
                place.display(),
                old.agent().join(shown).display()
            ));
        }
    }
    if !old.database().is_file() {
        plan.problems.push(format!("There is no workspace in {} (no polybius.db).", from.display()));
    }
    if from.starts_with(&to.data) || to.data.starts_with(from) || from.starts_with(&to.home) || to.home.starts_with(from) {
        plan.problems.push(format!("{} and {} must be apart.", from.display(), to.data.display()));
    }
    let mut steps: Vec<Step> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let rename = |steps: &mut Vec<Step>, from: PathBuf, to: PathBuf| {
        if there(&from) {
            steps.push(Step::Rename { from, to });
        }
    };
    // The folders first: under way, marked so in the new data folder.
    steps.push(Step::Folder { path: to.data.clone(), private: true });
    steps.push(Step::Write { path: to.data.join(UNDER_WAY), text: format!("{}\n", from.display()) });
    steps.push(Step::Folder { path: new.root().to_owned(), private: false });
    steps.push(Step::Folder { path: to.home.clone(), private: true });
    for folder in [to.home.join("run"), new.keys()] {
        steps.push(Step::Folder { path: folder, private: true });
    }
    steps.push(Step::Folder { path: to.home.join("logs"), private: false });
    // The installation's accounts (see `accounts`), in the new data folder.
    for suffix in ["", "-wal", "-shm"] {
        rename(&mut steps, beside(&old.accounts(), suffix), beside(&new.accounts(), suffix));
    }
    // The workspace's own files.
    for (old_path, new_path) in [
        (old.database(), new.database()),
        (old.database_log(), new.database_log()),
        (old.database_index(), new.database_index()),
        (old.files(), new.files()),
        (old.avatars(), new.avatars()),
        (old.folders(), new.folders()),
        (old.instructions(), new.instructions()),
        (old.instructions_history(), new.instructions_history()),
        (old.database_copies(), new.database_copies()),
        (old.removed(), new.removed()),
    ] {
        rename(&mut steps, old_path, new_path);
    }
    // Each channel's own folder whole (its data folder in it), then its repository into it; each followed at once by
    // a link at its old path, for what still names it there (the programs a channel's data folder serves, scripts).
    for (name, path) in entries(&old.channels()) {
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            let moved = new.channels().join(&name);
            steps.push(Step::Rename { from: path.clone(), to: moved.clone() });
            if moved.join(crate::channel_data::DATA).exists() || path.join(crate::channel_data::DATA).exists() {
                steps.push(Step::Folder { path: path.clone(), private: false });
                steps.push(Step::Link { at: path.join(crate::channel_data::DATA), to: moved.join(crate::channel_data::DATA) });
            }
        }
    }
    for (id, path) in old.repositories_on_disk() {
        match facts.folder_of(id) {
            Some(folder) => {
                let to = new.channels().join(folder).join("repository.git");
                steps.push(Step::Rename { from: path.clone(), to: to.clone() });
                steps.push(Step::Link { at: path, to });
            }
            None => {
                notes.push(format!("Repository {} is no channel's: it goes with those set aside.", path.display()));
                steps.push(Step::Rename { from: path, to: new.removed().join(format!("{id}.git")) });
            }
        }
    }
    // The agent's folders: its home (with its proposals and own files in it now), its places' sessions and inboxes, the
    // server's settings for Claude Code.
    rename(&mut steps, old.agent_home(), new.agent_home());
    rename(&mut steps, old.proposals(), new.proposals());
    rename(&mut steps, old.agent_tmp(), new.agent_tmp());
    rename(&mut steps, old.sessions(), new.sessions());
    rename(&mut steps, old.session_inboxes(), new.session_inboxes());
    rename(&mut steps, old.claude_settings(), new.claude_settings());
    // The other agents' folders (made in the settings), each whole: they are laid out as the new layout lays them out
    // already, and their copies are in the channels' folders. One named as the first agent's folder is now goes with the
    // leftovers.
    for (name, path) in entries(&old.agents()) {
        if name == to.agent {
            notes.push(format!("{} is named as the agent's folder: it goes with the leftovers.", path.display()));
            steps.push(Step::Rename { from: path, to: new.agent().join("leftovers").join("agents").join(&name) });
        } else {
            steps.push(Step::Rename { from: path, to: new.agents().join(&name) });
        }
    }
    // Its copies, each into its channel's folder: the shared ones, those set aside, the sessions' own and their caches.
    let copy_place = |name: &str| {
        facts.channel_of_copy(name).and_then(|id| facts.folder_of(id)).map(|f| new.channels().join(f).join("copies"))
    };
    let agent = &to.agent;
    let leftovers = new.agent().join("leftovers");
    for (name, path) in entries(&old.copies()) {
        let (copy, suffix) = match name.rsplit_once("-kept-") {
            Some((copy, at)) if !at.is_empty() && at.bytes().all(|b| b.is_ascii_digit()) => {
                (copy.to_owned(), format!("@kept-{at}"))
            }
            _ => (name.clone(), String::new()),
        };
        let to = match copy_place(&copy) {
            Some(copies) => copies.join(format!("{agent}{suffix}")),
            None => {
                notes.push(format!("{} is no channel's copy: it goes to {}.", path.display(), leftovers.display()));
                leftovers.join("work").join(&name)
            }
        };
        steps.push(Step::Rename { from: path, to });
    }
    let sessions_work = old.session_copies();
    for (place, folder) in entries(&sessions_work) {
        if place == "aside" {
            for (name, path) in entries(&folder) {
                // (`<channel>-<thread>-<copy>-kept-<time>`.)
                let parts: Vec<&str> = name.splitn(3, '-').collect();
                let kept = match parts.as_slice() {
                    [channel, thread, rest] => {
                        rest.rsplit_once("-kept-").map(|(copy, at)| (format!("{channel}-{thread}"), copy, at))
                    }
                    _ => None,
                };
                let to = match kept.and_then(|(place, copy, at)| Some((place, at, copy_place(copy)?))) {
                    Some((place, at, copies)) => copies.join(format!("{agent}@{place}-kept-{at}")),
                    None => leftovers.join("sessions-work").join("aside").join(&name),
                };
                steps.push(Step::Rename { from: path, to });
            }
            continue;
        }
        for (name, path) in entries(&folder) {
            let to = match copy_place(&name) {
                Some(copies) => copies.join(format!("{agent}@{place}")),
                None => leftovers.join("sessions-work").join(&place).join(&name),
            };
            steps.push(Step::Rename { from: path, to });
        }
    }
    for (name, path) in entries(&old.targets()) {
        let to = match copy_place(&name) {
            Some(copies) => copies.join(format!("{agent}@cache")),
            None => leftovers.join("targets").join(&name),
        };
        steps.push(Step::Rename { from: path, to });
    }
    // The program's own: its keys (the push key with them), its environment file, the update's record and logs, the
    // build slot, the admins' terminals.
    // (The keys' folder over the empty one made above.)
    rename(&mut steps, old.keys(), new.keys());
    rename(&mut steps, old.push_key(), new.push_key());
    for (old_path, new_path) in [
        (old.environment(), new.environment()),
        (old.update_record(), new.update_record()),
        (old.earlier_update_record(), new.earlier_update_record()),
        (old.update_log(), new.update_log()),
        (old.earlier_update_log(), new.earlier_update_log()),
        (old.build_slot(), new.build_slot()),
        (old.terminals(), new.terminals()),
    ] {
        rename(&mut steps, old_path, new_path);
    }
    // The program and its web client, copied into the program's folder (marked as one), and where it builds its updates.
    let build = to.home.join("build");
    let mut moved_paths: Vec<(PathBuf, PathBuf)> = vec![(from.to_owned(), to.data.clone())];
    match &installed.binary {
        Some(binary) => {
            steps.push(Step::Folder { path: to.home.join("bin"), private: false });
            steps.push(Step::Copy { from: binary.clone(), to: to.home.join("bin").join("polybius") });
            if let Some(folder) = binary.parent().filter(|f| *f != installed.user_home && !f.starts_with("/usr")) {
                moved_paths.push((folder.to_owned(), to.home.clone()));
            }
        }
        None => plan.problems.push("The server cannot tell where its own binary is.".into()),
    }
    match &installed.web {
        Some(web) => steps.push(Step::Copy { from: web.clone(), to: to.home.join("web") }),
        None => notes.push("The web client is served from a checkout's build: POLYBIUS_WEB stays as it is.".into()),
    }
    let mut build_moved = false;
    if let Some(old_build) = &installed.build {
        if device(old_build) == device(from) && !old_build.starts_with(from) {
            steps.push(Step::Rename { from: old_build.clone(), to: build.clone() });
            moved_paths.push((old_build.clone(), build.clone()));
            build_moved = true;
        } else {
            notes.push(format!("Updates still build in {} (another disk): POLYBIUS_BUILD stays.", old_build.display()));
        }
    }
    steps.push(Step::Write {
        path: to.home.join(program::MARK),
        text: "This folder is Polybius's program folder: its binary, web client, keys, settings and logs.\n".into(),
    });
    // The environment file, its paths now the new ones.
    let environment = new.environment();
    if there(&old.environment()) {
        let mut set: Vec<(String, Option<String>)> = Vec::new();
        let current = program::read_env(&old.environment());
        let map = |value: &str| -> Option<String> {
            let path = Path::new(value);
            moved_paths
                .iter()
                .filter(|(old, _)| path.starts_with(old))
                .max_by_key(|(old, _)| old.as_os_str().len())
                .map(|(old, new)| new.join(path.strip_prefix(old).unwrap_or(Path::new(""))).display().to_string())
        };
        for (name, value) in &current {
            let new_value = match name.as_str() {
                "POLYBIUS_DATA" => Some(Some(to.data.display().to_string())),
                // (Held no more: it moved.)
                "POLYBIUS_LAYOUT" => Some(None),
                "POLYBIUS_WEB" if installed.web.is_some() => Some(None),
                "POLYBIUS_BUILD" if build_moved => Some(None),
                "POLYBIUS_BACKUPS" => backups_moved(value).map(|(_, parent)| Some(parent.display().to_string())),
                _ if MOVED_VARIABLES.contains(&name.as_str()) || value.starts_with('/') => map(value).map(Some),
                _ => None,
            };
            if let Some(new_value) = new_value
                && new_value.as_deref() != Some(value.as_str())
            {
                set.push((name.clone(), new_value));
            }
        }
        if !current.iter().any(|(name, _)| name == "POLYBIUS_DATA") {
            set.push(("POLYBIUS_DATA".into(), Some(to.data.display().to_string())));
        }
        steps.push(Step::Environment { path: environment.clone(), set });
    } else {
        notes.push(format!("{} has no environment file: none is made.", from.display()));
    }
    // The backups' folder: `polybius-backup/` in the folder that held them.
    let backups =
        facts.backup_folder.clone().or_else(|| std::env::var("POLYBIUS_BACKUPS").ok()).filter(|b| !b.trim().is_empty());
    if let Some((old_backups, parent)) = backups.as_deref().and_then(backups_moved) {
        let new_backups = parent.join(crate::backups::MIRROR);
        if old_backups != new_backups && there(&old_backups) {
            if there(&new_backups) || device(&parent) != device(&old_backups) || !writable(&parent) {
                notes.push(format!(
                    "The backups stay in {} (they cannot be moved to {}: it is there already, on another disk, or \
                     Polybius may not write in {}): the next ones go to {}.",
                    old_backups.display(),
                    new_backups.display(),
                    parent.display(),
                    new_backups.display()
                ));
            } else {
                steps.push(Step::Rename { from: old_backups, to: new_backups });
            }
        }
    }
    // The systemd unit, run from the program's folder.
    let written = |path: &Path| super::systemd::written(path, &installed.user_home);
    match &installed.unit {
        Some(unit) => {
            if let Some(sandbox) = super::systemd::sandboxed(&std::fs::read_to_string(unit).unwrap_or_default()) {
                notes.push(format!(
                    "The unit limits where the server writes ({sandbox}): its paths are rewritten, and {} must be writable.",
                    to.home.display()
                ));
            }
            steps.push(Step::Unit {
                path: unit.clone(),
                user_home: installed.user_home.clone(),
                exec: format!("{} serve", written(&to.home.join("bin").join("polybius"))),
                old_environment: old.environment(),
                environment: written(&environment),
                moved: moved_paths.clone(),
                reload: installed.reload,
            });
        }
        None => notes.push("No systemd unit runs Polybius: none is rewritten.".into()),
    }
    // The old binary, a link to the new one (for what still starts it by its old path).
    if let Some(binary) = installed.binary.clone() {
        steps.push(Step::Relink { at: binary, to: to.home.join("bin").join("polybius") });
    }
    // What still finds the workspace from the old folder: its environment file (each channel's data folder and
    // repository are linked above); and a folder named as the database, so an earlier version never makes an empty
    // workspace there.
    if there(&old.environment()) {
        steps.push(Step::Link { at: old.environment(), to: environment.clone() });
    }
    let guard = "This workspace moved: see MOVED. This folder is here so that an earlier Polybius started on this folder \
                 stops, rather than make an empty workspace.\n";
    for data in [from, to.data.as_path()] {
        steps.push(Step::Folder { path: data.join("polybius.db"), private: false });
        steps.push(Step::Write { path: data.join("polybius.db").join("README"), text: guard.into() });
    }
    steps.push(Step::Write {
        path: from.join(super::MOVED),
        text: format!(
            "Polybius's workspace moved to the new folders on {} (UTC):\n{}\nIts program is in {}.\n",
            crate::db::utc(crate::db::now()),
            to.data.display(),
            to.home.display()
        ),
    });
    let recorded = Recorded {
        version: super::VERSION,
        home: to.home.clone(),
        workspace: to.workspace.clone(),
        agent: to.agent.clone(),
        moved_from: Some(from.to_owned()),
        moved_at: Some(crate::db::now()),
    };
    steps.push(Step::Write {
        path: to.data.join(super::RECORD),
        text: serde_json::to_string_pretty(&recorded).unwrap_or_default(),
    });
    // What it leaves in the old folder.
    let known = [
        "polybius.db",
        "polybius.db-wal",
        "polybius.db-shm",
        "accounts.db",
        "accounts.db-wal",
        "accounts.db-shm",
        "files",
        "avatars",
        "folders",
        "AGENTS.md",
        "instructions-history",
        "backups",
        "repositories",
        "channels",
        "agent",
        "agent-sessions",
        "agent-inbox",
        "agent-sessions-work",
        "agent-targets",
        "agent-tools",
        "agent-locks",
        ".agent-requests",
        ".agent-settings.json",
        "keys",
        "push.key",
        "env",
        "update.json",
        "deploy.json",
        "update.log",
        "deploy.log",
        "terminals",
        ".lock",
        ".gitignore",
        "polybius.sock",
        JOURNAL,
        DUE,
        FAILED,
        HELD,
    ];
    for (name, _) in entries(from) {
        if !known.contains(&name.as_str()) && !name.starts_with('.') {
            notes.push(format!("{} stays where it is (Polybius does not know it).", from.join(&name).display()));
        }
    }
    plan.steps = steps;
    plan.notes = notes;
    plan
}

/// The backups' folder `value` and the folder that holds it, once it is `polybius-backup/` there (none if it is not a
/// full path).
fn backups_moved(value: &str) -> Option<(PathBuf, PathBuf)> {
    let folder = PathBuf::from(value.trim());
    if !folder.is_absolute() {
        return None;
    }
    let parent = folder.parent()?.to_owned();
    Some((folder, parent))
}

impl Plan {
    /// The plan in words, for `polybius layout migrate --dry-run`.
    pub fn said(&self) -> String {
        let mut lines = vec![format!(
            "Moving the workspace in {} to the new folders: its data to {} (the workspace in workspaces/{}), its program to {}.",
            self.from.display(),
            self.to.data.display(),
            self.to.workspace,
            self.to.home.display()
        )];
        if !self.problems.is_empty() {
            lines.push("It cannot be done now:".into());
            lines.extend(self.problems.iter().map(|p| format!("  - {p}")));
        }
        lines.push(format!("{} steps:", self.steps.len()));
        lines.extend(self.steps.iter().map(|s| format!("  {}", s.said().replace('\n', "\n  "))));
        if !self.notes.is_empty() {
            lines.push("Notes:".into());
            lines.extend(self.notes.iter().map(|n| format!("  - {n}")));
        }
        lines.join("\n")
    }
}

/// `path` with `suffix` added to its name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(std::ffi::OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Makes the folders above `path` that are missing, noting each made (outermost first).
fn make_parents(path: &Path, made: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        make_folder(parent, made)?;
    }
    Ok(())
}

/// Makes a folder and those above it that are missing, noting each made (outermost first).
fn make_folder(path: &Path, made: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let missing: Vec<&Path> = path.ancestors().take_while(|at| !there(at)).collect();
    for at in missing.into_iter().rev() {
        std::fs::create_dir(at)?;
        made.push(at.to_owned());
    }
    Ok(())
}

/// Removes a file, a link or a folder, whichever is there.
fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Does a step (or finds it done already, for a move that goes on after it was cut short), noting the folders made.
fn run(step: &Step, made: &mut Vec<PathBuf>) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match step {
        Step::Folder { path, private } => {
            let first = made.len();
            make_folder(path, made)?;
            if *private && made.len() > first {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Step::Rename { from, to } => {
            if !there(from) && there(to) {
                return Ok(());
            }
            make_parents(to, made)?;
            // (An empty folder in its place, the place a container shows something over, goes first.)
            if std::fs::symlink_metadata(to).is_ok_and(|m| m.is_dir()) && super::empty_or_absent(to) {
                std::fs::remove_dir(to)?;
            }
            if there(to) {
                return Err(std::io::Error::other(format!("{} is there already", to.display())));
            }
            std::fs::rename(from, to)?;
        }
        Step::Copy { from, to } => {
            if there(to) {
                remove(to)?;
            }
            make_parents(to, made)?;
            if std::fs::metadata(from)?.is_dir() {
                crate::backups::copy_plain(from, to)?;
            } else {
                std::fs::copy(from, to)?;
            }
        }
        Step::Write { path, text } => {
            make_parents(path, made)?;
            std::fs::write(path, text)?;
        }
        Step::Link { at, to } => {
            if std::fs::read_link(at).is_ok_and(|l| l == *to) {
                return Ok(());
            }
            make_parents(at, made)?;
            std::os::unix::fs::symlink(to, at)?;
        }
        Step::Relink { at, to } => {
            if std::fs::read_link(at).is_ok_and(|l| l == *to) {
                return Ok(());
            }
            std::fs::rename(at, beside(at, BEFORE))?;
            if let Err(e) = std::os::unix::fs::symlink(to, at) {
                let _ = std::fs::rename(beside(at, BEFORE), at);
                return Err(e);
            }
        }
        Step::Environment { path, set } => {
            let kept = beside(path, BEFORE);
            if !there(&kept) {
                std::fs::copy(path, &kept)?;
                std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600))?;
            }
            let text = std::fs::read_to_string(&kept)?;
            let set: Vec<(&str, Option<String>)> = set.iter().map(|(n, v)| (n.as_str(), v.clone())).collect();
            std::fs::write(path, program::rewrite_env(&text, &set))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Step::Unit { path, user_home, exec, old_environment, environment, moved, reload } => {
            let kept = beside(path, BEFORE);
            if !there(&kept) {
                std::fs::copy(path, &kept)?;
            }
            let text = std::fs::read_to_string(&kept)?;
            std::fs::write(path, super::systemd::rewrite(&text, user_home, exec, old_environment, environment, moved))?;
            if *reload && let Err(problem) = super::systemd::reload() {
                // (The unit is rewritten all the same: its old paths still lead to the new places meanwhile.)
                tracing::warn!("{problem}: run `systemctl --user daemon-reload` so the new unit is read.");
            }
        }
    }
    Ok(())
}

/// Undoes a step done (its folders made then taken away too, when empty).
fn undo(step: &Step, made: &[PathBuf]) -> std::io::Result<()> {
    match step {
        Step::Folder { .. } => {}
        Step::Rename { from, to } => {
            if there(to) && !there(from) {
                std::fs::rename(to, from)?;
            }
        }
        Step::Copy { to, .. } | Step::Write { path: to, .. } | Step::Link { at: to, .. } => remove(to)?,
        Step::Relink { at, .. } => {
            if there(&beside(at, BEFORE)) {
                remove(at)?;
                std::fs::rename(beside(at, BEFORE), at)?;
            }
        }
        Step::Environment { path, .. } => {
            let kept = beside(path, BEFORE);
            if there(&kept) {
                std::fs::rename(&kept, path)?;
            }
        }
        Step::Unit { path, reload, .. } => {
            let kept = beside(path, BEFORE);
            if there(&kept) {
                std::fs::rename(&kept, path)?;
                if *reload && let Err(problem) = super::systemd::reload() {
                    tracing::warn!("{problem}: run `systemctl --user daemon-reload` so the unit put back is read.");
                }
            }
        }
    }
    for folder in made.iter().rev() {
        let _ = std::fs::remove_dir(folder);
    }
    Ok(())
}

/// Writes the journal (a temporary file beside it first, then renamed over it), only its user's.
fn write_journal(path: &Path, journal: &Journal) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let part = beside(path, ".part");
    std::fs::write(&part, serde_json::to_vec_pretty(journal).map_err(std::io::Error::other)?)?;
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&part, path)
}

/// Reads a journal (a move under way, or the record of one done).
pub fn read_journal(path: &Path) -> Option<Journal> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Makes the move planned, step by step, with its journal in the old data folder; or goes on with one cut short there
/// (`journal`: what was done already). Once done, the journal becomes the record in the new data folder (for `undo`).
/// If a step fails, every step done is undone, newest first, and the old folder notes why (no move is tried again by
/// itself). `inject`: for the tests, the step that fails.
pub fn execute(plan: &Plan, journal: Option<Journal>, inject: Option<usize>) -> Result<(), String> {
    if !plan.problems.is_empty() {
        return Err(plan.problems.join(" "));
    }
    let path = plan.from.join(JOURNAL);
    let mut journal = journal.unwrap_or(Journal { plan: plan.clone(), done: Vec::new() });
    let first = journal.done.len();
    let outcome = (|| {
        write_journal(&path, &journal).map_err(|e| format!("its journal could not be written ({e})"))?;
        for (n, step) in plan.steps.iter().enumerate().skip(first) {
            let mut made = Vec::new();
            let ran = if inject == Some(n) {
                Err(std::io::Error::other("a failure the test asked for"))
            } else {
                run(step, &mut made)
            };
            if let Err(e) = ran {
                // (What it made before it failed goes too.)
                for folder in made.iter().rev() {
                    let _ = std::fs::remove_dir(folder);
                }
                return Err(format!("{} failed: {e}", step.said().replace('\n', " ")));
            }
            journal.done.push(Done { step: n, made });
            write_journal(&path, &journal).map_err(|e| format!("its journal could not be written ({e})"))?;
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => {
            let record = plan.to.data.join(RECORD);
            write_journal(&record, &journal).map_err(|e| format!("its record could not be written ({e})"))?;
            let _ = std::fs::remove_file(plan.to.data.join(UNDER_WAY));
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(plan.from.join(FAILED));
            Ok(())
        }
        Err(problem) => {
            let undone = undo_all(&journal);
            let _ = std::fs::remove_file(&path);
            let said = match undone {
                Ok(()) => format!("The move to the new folders failed, and was undone: {problem}."),
                Err(more) => format!("The move to the new folders failed ({problem}), and could not all be undone: {more}."),
            };
            let _ = std::fs::write(plan.from.join(FAILED), format!("{said}\n"));
            Err(said)
        }
    }
}

/// Undoes every step a journal says was done, newest first. What could not be undone is said.
fn undo_all(journal: &Journal) -> Result<(), String> {
    let mut problems = Vec::new();
    for done in journal.done.iter().rev() {
        if let Some(step) = journal.plan.steps.get(done.step)
            && let Err(e) = undo(step, &done.made)
        {
            problems.push(format!("{}: {e}", step.said().replace('\n', " ")));
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
}

/// The move under way in the data folder `from`, cut short, if there is one: its journal.
pub fn cut_short(from: &Path) -> Option<Journal> {
    read_journal(&from.join(JOURNAL))
}

/// Puts back a workspace moved to the new layout (`polybius layout undo`, the server stopped): every step of the move's
/// record undone, newest first, the settings it changed as they were (`settings`, put back by the caller), and the old
/// folder holds it in the legacy layout until `polybius layout migrate`. Answers the old data folder.
pub fn undo_move(data: &Path) -> Result<Journal, String> {
    let record = data.join(RECORD);
    let journal = read_journal(&record).ok_or_else(|| format!("{} has no record of a move to undo.", data.display()))?;
    undo_all(&journal)?;
    let _ = std::fs::remove_file(&record);
    // (What serving from the new folders made there, which the move did not: the lock, the .gitignore, folders left
    // empty (pictures, terminals). Gone, so a later move finds the folders empty again; anything else stays there, and
    // the move that finds it says so.)
    for folder in [data, journal.plan.to.home.as_path()] {
        remove_empty_folders(folder);
        let left = entries(folder);
        if left.iter().all(|(name, _)| name == ".lock" || name == ".gitignore") {
            for (_, path) in left {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_dir(folder);
        }
    }
    let _ = std::fs::write(
        journal.plan.from.join(HELD),
        "Moved back by `polybius layout undo`: `polybius layout migrate` moves it again.\n",
    );
    Ok(journal)
}

/// Removes the empty folders in `folder`, deepest first (never through a link).
fn remove_empty_folders(folder: &Path) {
    for (_, path) in entries(folder) {
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            remove_empty_folders(&path);
            let _ = std::fs::remove_dir(&path);
        }
    }
}

/// What a move leaves in the old data folder, removed (`polybius layout cleanup`): its `MOVED`, its links, its folder named
/// as the database, the folders they leave empty; the files the move kept as they were (`.before-layout`); and its
/// record (no undo then). Answers what was removed and what stays.
pub fn cleanup(layout: &Layout) -> Result<String, String> {
    let Some(recorded) = layout.record() else {
        return Err("The workspace is in the legacy layout: nothing to clean up.".into());
    };
    let Some(old) = recorded.moved_from.clone() else { return Err("The workspace did not move: nothing to clean up.".into()) };
    let mut removed = Vec::new();
    let mut take = |path: PathBuf| {
        if there(&path) && remove(&path).is_ok() {
            removed.push(path.display().to_string());
        }
    };
    if let Some(journal) = read_journal(&layout.data().join(RECORD)) {
        for step in &journal.plan.steps {
            match step {
                Step::Link { at, .. } => take(at.clone()),
                Step::Relink { at, .. } | Step::Environment { path: at, .. } | Step::Unit { path: at, .. } => {
                    take(beside(at, BEFORE))
                }
                _ => {}
            }
        }
    }
    let legacy = Layout::legacy(&old);
    for path in [old.join(super::MOVED), old.join("polybius.db"), layout.data().join("polybius.db"), legacy.environment()] {
        take(path);
    }
    take(layout.data().join(RECORD));
    // (The folders left empty, deepest first; the old folder itself if nothing else is in it.)
    for (_, folder) in entries(&legacy.channels()) {
        let _ = std::fs::remove_dir(folder);
    }
    for file in [".lock", ".gitignore", "agent-locks/build.lock"] {
        let _ = std::fs::remove_file(old.join(file));
    }
    remove_empty_folders(&old);
    let left: Vec<String> = entries(&old).into_iter().map(|(name, _)| name).collect();
    let mut said = vec![format!("Removed {} things the move left.", removed.len())];
    if left.is_empty() {
        let _ = std::fs::remove_dir(&old);
        said.push(format!("{} is gone.", old.display()));
    } else {
        said.push(format!("Left in {}: {} (remove them by hand once you have checked them).", old.display(), left.join(", ")));
    }
    Ok(said.join(" "))
}

// ---------------------------------------------------------------------------------------------------------------------
// The move, in the server and the command line.

/// How long a version that knows the new layout serves on the old folders before it moves them.
const SERVED_FOR: std::time::Duration = std::time::Duration::from_secs(2 * 60);
/// The setting that says the backups' folder is the folder holding `polybius-backup/` (see `settle`).
pub const BACKUPS_SETTLED: &str = "backup_folder_layout";

/// The move planned now, for the workspace in the legacy layout `layout` (the server stopped), from its database and
/// the program running.
pub async fn prepared(layout: &Layout) -> Result<Plan, String> {
    let db = crate::db::Db::open(&layout.database().to_string_lossy()).await.map_err(|e| e.to_string())?;
    let mut facts = Facts::read(&db).await.map_err(|e| e.to_string());
    let _ = db.conn().await.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
    drop(db);
    // (The backups' folder is the installation's setting, in its accounts once they are there.)
    if let Ok(facts) = facts.as_mut()
        && layout.accounts().is_file()
        && let Ok(accounts) =
            crate::db::Db::open_with(&layout.accounts().to_string_lossy(), crate::accounts::ACCOUNT_MIGRATIONS).await
    {
        if let Ok(chosen) = crate::db::setting(&accounts, "backup_folder").await {
            facts.backup_folder = chosen.filter(|f| !f.trim().is_empty());
        }
        let _ = accounts.conn().await.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
    }
    let installed = Installed::now(layout).ok_or("The server has no home folder to move its folders to.")?;
    let facts = facts?;
    let target = Target::usual(&facts, &installed.user_home);
    Ok(plan(layout.data(), &target, &facts, &installed))
}

/// The move planned now, for the workspace the server serves in the legacy layout.
pub async fn planned(state: &crate::AppState) -> Result<Plan, String> {
    if state.layout.is_v2() {
        return Err(format!("The workspace is in the new layout already: its data in {}.", state.layout.data().display()));
    }
    let mut facts = Facts::read(&state.db).await.map_err(|e| e.to_string())?;
    facts.backup_folder =
        crate::db::setting(&state.accounts, "backup_folder").await.map_err(|e| e.to_string())?.filter(|f| !f.trim().is_empty());
    let installed = Installed::now(&state.layout).ok_or("The server has no home folder to move its folders to.")?;
    let target = Target::usual(&facts, &installed.user_home);
    Ok(plan(state.layout.data(), &target, &facts, &installed))
}

/// At the server's start, before it opens the workspace: a move cut short goes on, and a move asked for (by the restart
/// that moves the folders) is made; then the server restarts into the program in its new folder (or, should that fail,
/// stops, for systemd to start it again there). Answers the layout to serve otherwise: as given, a move that failed
/// undone.
pub async fn at_start(layout: Layout) -> mabe::Result<Layout> {
    if layout.is_v2() {
        return Ok(layout);
    }
    let data = layout.data().to_owned();
    let cut = cut_short(&data);
    let due = data.join(DUE);
    if cut.is_none() && !due.exists() {
        return Ok(layout);
    }
    let lock = crate::lock_workspace(&layout)?;
    let _ = std::fs::remove_file(&due);
    let moved = match cut {
        Some(journal) => {
            tracing::warn!("A move to the new folders was cut short: it goes on.");
            let plan = journal.plan.clone();
            execute(&plan, Some(journal), None).map(|()| plan)
        }
        None => match prepared(&layout).await {
            Ok(plan) => execute(&plan, None, None).map(|()| plan),
            Err(problem) => {
                let said = format!("The move to the new folders could not be planned: {problem}.");
                let _ = std::fs::write(data.join(FAILED), format!("{said}\n"));
                Err(said)
            }
        },
    };
    drop(lock);
    match moved {
        Ok(plan) => {
            tracing::info!(
                "Moved the workspace to the new folders: its data in {}, its program in {}.",
                plan.to.data.display(),
                plan.to.home.display()
            );
            restart_into(&plan)
        }
        Err(problem) => {
            tracing::error!("{problem} Polybius serves from {} as before.", data.display());
            Ok(layout)
        }
    }
}

/// Replaces the process with the program in its new folder, with the same arguments, the variables the old environment
/// file set left for the new one to give (see `program::load_env`). Stops the process if it cannot (systemd starts it
/// again: by its old path, a link to the new program, and its old environment file, a link to the new one).
fn restart_into(plan: &Plan) -> ! {
    use std::os::unix::process::CommandExt;
    let binary = plan.to.home.join("bin").join("polybius");
    let mut command = std::process::Command::new(&binary);
    command.args(std::env::args_os().skip(1));
    let kept = beside(&plan.to.home.join(program::ENV), BEFORE);
    for (name, _) in program::read_env(&kept) {
        command.env_remove(name);
    }
    for name in MOVED_VARIABLES {
        command.env_remove(name);
    }
    let error = command.exec();
    tracing::error!("Could not restart into {}: {error}. Polybius stops, to be started again there.", binary.display());
    std::process::exit(1)
}

/// Whether the workspace the server serves is to move by itself: in the legacy layout, installed as a service (its
/// environment file in its data folder), not held there (`POLYBIUS_LAYOUT=legacy`, or `polybius layout undo`), and no
/// move having failed.
fn wanted(layout: &Layout) -> bool {
    let Layout::Legacy { data, .. } = layout else { return false };
    !super::held()
        && !data.join(HELD).exists()
        && !data.join(FAILED).exists()
        && data.join(program::ENV).is_file()
        && program::user_home().is_some()
}

/// Once the server serves on the old folders, and has for a while, moves them, if it is to (see `wanted`) and can: it
/// restarts at the agent's safe point, and its next start moves them (`at_start`).
pub fn schedule(state: &crate::AppState) {
    if !wanted(&state.layout) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(SERVED_FOR).await;
        if !wanted(&state.layout) {
            return;
        }
        match planned(&state).await {
            Ok(plan) if plan.problems.is_empty() => {
                tracing::info!("Moving Polybius's folders to the new layout, once the agent is at a safe point.");
                let problem = move_now(&state).await;
                tracing::warn!("Polybius's folders were not moved: {problem}");
            }
            Ok(plan) => tracing::warn!("Polybius's folders cannot move to the new layout yet: {}", plan.problems.join(" ")),
            Err(problem) => tracing::warn!("Polybius's folders cannot move to the new layout: {problem}"),
        }
    });
}

/// Restarts the server, once the agent is at a safe point, for its next start to move the folders (see `at_start`), a
/// notice saying so where updates are announced. Answers why not, if it could not (it does not come back otherwise).
pub async fn move_now(state: &crate::AppState) -> String {
    let by = crate::access::admins(&state.db).await.ok().and_then(|admins| admins.first().map(|a| a.id)).unwrap_or(0);
    let due = state.layout.data().join(DUE);
    let asked = due.clone();
    let problem = crate::deploy::restart_to_move(state, by, move || {
        std::fs::write(&asked, "").map_err(|e| format!("the move could not be asked for ({e})"))
    })
    .await;
    // (Still here: the restart did not happen, so neither does the move.)
    let _ = std::fs::remove_file(&due);
    problem
}

/// Settles, at the start, what the database still says of the folders a workspace moved from: the update source that
/// was a channel's repository there is its repository now, and the backups' folder is the folder holding
/// `polybius-backup/` (the backups that were in it moved there; see `backups`). Once.
pub async fn settle(state: &crate::AppState) {
    let layout = &state.layout;
    let Some(recorded) = layout.record() else { return };
    // (The installation's settings, in its accounts.)
    let db = &state.accounts;
    if let Some(old) = recorded.moved_from.as_deref()
        && let Ok(Some(source)) = crate::db::setting(db, "update_source").await
        && let Ok(inside) = Path::new(source.trim()).strip_prefix(Layout::legacy(old).repositories())
        && let Some(id) = inside.to_str().and_then(|n| n.strip_suffix(".git")).and_then(|n| n.parse::<Id>().ok())
    {
        let now = state.git.path_of(id).display().to_string();
        if let Err(e) = crate::db::set_setting(db, "update_source", Some(&now)).await {
            tracing::warn!("Could not move the update source to {now}: {e:?}");
        }
    }
    if matches!(crate::db::setting(db, BACKUPS_SETTLED).await, Ok(Some(_))) {
        return;
    }
    if let Ok(Some(chosen)) = crate::db::setting(db, "backup_folder").await
        && !chosen.trim().is_empty()
    {
        let folder = PathBuf::from(chosen.trim());
        let mirror = crate::backups::MIRROR;
        let parent = folder.parent().map(Path::to_owned);
        let holder = match parent {
            Some(parent) if folder.ends_with(mirror) || (!folder.exists() && parent.join(mirror).is_dir()) => parent,
            _ => {
                tracing::warn!(
                    "The backups go to {} from now on; those made before stay in {}.",
                    folder.join(mirror).display(),
                    folder.display()
                );
                folder
            }
        };
        if let Err(e) = crate::db::set_setting(db, "backup_folder", Some(&holder.to_string_lossy())).await {
            tracing::warn!("Could not set the backups' folder to {}: {e:?}", holder.display());
            return;
        }
    }
    let _ = crate::db::set_setting(db, BACKUPS_SETTLED, Some("2")).await;
}

/// The layout in words, for `polybius layout`: where everything is, and whether a move waits, is held, failed, or left
/// things in the old folder.
pub fn described(layout: &Layout) -> String {
    match layout {
        Layout::Legacy { data, .. } => {
            let mut lines = vec![format!(
                "The workspace is in the legacy layout: everything in {} (its program where it was installed).",
                data.display()
            )];
            if let Ok(failed) = std::fs::read_to_string(data.join(FAILED)) {
                lines.push(format!("{} `polybius layout migrate` tries again.", failed.trim()));
            } else if super::held() || data.join(HELD).exists() {
                lines.push("It stays there (held): `polybius layout migrate` moves it.".into());
            } else if wanted(layout) {
                lines.push("It moves to the new folders by itself once this version has served a while.".into());
            } else {
                lines.push("`polybius layout migrate --dry-run` says how it would move to the new folders.".into());
            }
            lines.join("\n")
        }
        Layout::V2 { home, data, root, before, .. } => {
            let mut lines = vec![
                format!(
                    "The workspace is in the new layout: its data in {} (the workspace in {}).",
                    data.display(),
                    root.display()
                ),
                format!("Its program, keys, settings and logs are in {}.", home.display()),
            ];
            if let Some(old) = before.as_deref().filter(|old| old.exists()) {
                let undo =
                    if data.join(RECORD).is_file() { " (`polybius layout undo` puts it back, the server stopped)" } else { "" };
                lines.push(format!(
                    "It moved from {}, which still leads here{undo}: `polybius layout cleanup` removes what is left there.",
                    old.display()
                ));
            }
            lines.join("\n")
        }
    }
}

/// `polybius layout migrate` with the server stopped: moves the folders now (no restart: start the server again). The
/// lock of the workspace is taken.
pub async fn migrate_directly(layout: &Layout) -> Result<String, String> {
    let Layout::Legacy { data, .. } = layout else { return Err(described(layout)) };
    let _lock = crate::lock_workspace(layout).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(data.join(FAILED));
    let _ = std::fs::remove_file(data.join(HELD));
    let plan = match cut_short(data) {
        Some(journal) => {
            let plan = journal.plan.clone();
            execute(&plan, Some(journal), None)?;
            plan
        }
        None => {
            let plan = prepared(layout).await?;
            execute(&plan, None, None)?;
            plan
        }
    };
    Ok(format!(
        "Moved: the data in {}, the program in {}. Start the server again (systemctl --user start polybius).",
        plan.to.data.display(),
        plan.to.home.display()
    ))
}

/// `polybius layout undo` (the server stopped): the move put back, the settings it changed as they were, and the
/// workspace held in the legacy layout.
pub async fn undo_directly(layout: &Layout) -> Result<String, String> {
    if !layout.is_v2() {
        return Err("The workspace is in the legacy layout: there is no move to undo.".into());
    }
    let _lock = crate::lock_workspace(layout).map_err(|e| e.to_string())?;
    let journal = undo_move(layout.data())?;
    let old = Layout::legacy(&journal.plan.from);
    // The settings the move changed, as they were: in the workspace's database, and in the installation's accounts
    // (back beside it), which keep them once they are there.
    let mut databases = Vec::new();
    if let Ok(db) = crate::db::Db::open(&old.database().to_string_lossy()).await {
        databases.push(db);
    }
    if old.accounts().is_file()
        && let Ok(accounts) =
            crate::db::Db::open_with(&old.accounts().to_string_lossy(), crate::accounts::ACCOUNT_MIGRATIONS).await
    {
        databases.push(accounts);
    }
    for db in databases {
        for (key, value) in journal.plan.settings.iter().chain(std::iter::once(&(BACKUPS_SETTLED.to_owned(), None))) {
            let _ = crate::db::set_setting(&db, key, value.as_deref()).await;
        }
        // (The update source is the repository's old path again.)
        if let Ok(Some(source)) = crate::db::setting(&db, "update_source").await
            && let Some(id) = journal.plan.steps.iter().find_map(|step| match step {
                Step::Rename { from, to } if to.as_path() == Path::new(source.trim()) => {
                    from.file_name()?.to_str()?.strip_suffix(".git")?.parse::<Id>().ok()
                }
                _ => None,
            })
        {
            let _ = crate::db::set_setting(&db, "update_source", Some(&old.repository(id, "").to_string_lossy())).await;
        }
        let _ = db.conn().await.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
    }
    Ok(format!(
        "Put back in {}, and held there (`polybius layout migrate` moves it again). Start the server again.",
        journal.plan.from.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sandbox: a home with a legacy workspace in `polybius-data` laid out with every path the legacy layout has, a
    /// program folder, a build folder, a backups folder and a systemd unit.
    struct Sandbox {
        root: PathBuf,
        home: PathBuf,
        data: PathBuf,
        facts: Facts,
        installed: Installed,
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn file(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn sandbox(name: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("polybius-migrate-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let data = home.join("polybius-data");
        let d = |p: &str| data.join(p);
        for (path, text) in [
            ("polybius.db", "db"),
            ("polybius.db-wal", "wal"),
            ("files/12", "attachment"),
            ("avatars/1", "picture"),
            ("folders/.migrated/3/a.md", "old"),
            ("AGENTS.md", "# Rules"),
            ("instructions-history/1.md", "# Old rules"),
            ("backups/2026-11-01-000000/polybius.db", "copy"),
            ("repositories/4.git/HEAD", "polybius"),
            ("repositories/2.git/HEAD", "engine"),
            ("repositories/9.git/HEAD", "orphan"),
            ("repositories/.removed/direct-5.git/HEAD", "set aside"),
            ("channels/engine/data/runs/loss.log", "0.5"),
            ("channels/engine/notes.txt", "own"),
            ("agent/home/.claude/CLAUDE.md", "memory"),
            ("agent/proposals/AGENTS.md", "# Proposed"),
            ("agent/tmp/plan.md", "plan"),
            ("agent/inbox/old.txt", "old inbox"),
            ("agent/outgoing-3.bundle", "bundle"),
            ("agent/work/polybius/.git/HEAD", "copy"),
            ("agent/work/polybius-kept-17/.git/HEAD", "kept"),
            ("agent/work/gone/.git/HEAD", "gone"),
            ("agent-sessions-work/4-9/polybius/.git/HEAD", "session copy"),
            ("agent-sessions-work/aside/4-9-engine-kept-18/.git/HEAD", "session kept"),
            ("agent-targets/polybius/CACHEDIR.TAG", "cache"),
            ("agent-sessions/4-9/projects/-workspace/1.jsonl", "transcript"),
            ("agent-inbox/4-9/file.png", "png"),
            (".agent-settings.json", "{}"),
            ("agent-tools/cargo", "slot"),
            ("agent-locks/build.lock", ""),
            ("keys/signing/1", "signing"),
            ("push.key", "push"),
            ("update.json", "{}"),
            ("update.log", "log"),
            ("terminals/1.json", "terminal"),
            ("stray.txt", "unknown"),
        ] {
            file(&d(path), text);
        }
        // (The agent's home has the places its container shows its proposals, own files and inbox over.)
        for shown in ["proposals", "tmp", "inbox"] {
            std::fs::create_dir_all(d("agent/home").join(shown)).unwrap();
        }
        file(
            &d("env"),
            &format!(
                "# Polybius\nPOLYBIUS_DATA={data}\nPOLYBIUS_WEB={home}/polybius-release/web\nPOLYBIUS_BUILD={home}/polybius-build\n\
                 POLYBIUS_TERMINAL=1\nCARGO_TARGET_DIR={home}/polybius-build/target\nPOLYBIUS_LAYOUT=legacy\n",
                data = data.display(),
                home = home.display()
            ),
        );
        file(&home.join("polybius-release/polybius"), "binary");
        file(&home.join("polybius-release/web/index.html"), "<html>");
        file(&home.join("polybius-build/.git/polybius-build"), "mark");
        file(&home.join("backups/polybius/2026-11-02-000000/backup.json"), "{}");
        let unit = home.join(".config/systemd/user/polybius.service");
        file(
            &unit,
            "[Service]\nExecStart=%h/polybius-release/polybius\nEnvironmentFile=%h/polybius-data/env\nRestart=on-failure\n",
        );
        let facts = Facts {
            channels: vec![(2, "engine".into(), true), (4, "polybius".into(), true), (5, String::new(), false)],
            repositories: vec![("engine".into(), 2), ("polybius".into(), 4)],
            name: Some("Atlas".into()),
            backup_folder: Some(home.join("backups/polybius").display().to_string()),
        };
        let installed = Installed {
            user_home: home.clone(),
            binary: Some(home.join("polybius-release/polybius")),
            web: Some(home.join("polybius-release/web")),
            build: Some(home.join("polybius-build")),
            unit: Some(unit),
            reload: false,
        };
        Sandbox { root, home, data, facts, installed }
    }

    impl Sandbox {
        fn target(&self) -> Target {
            Target {
                home: self.home.join(".polybius"),
                data: self.home.join("polybius"),
                workspace: "atlas".into(),
                agent: "claude".into(),
            }
        }

        fn plan(&self) -> Plan {
            plan(&self.data, &self.target(), &self.facts, &self.installed)
        }

        /// Every file under `folder`, by its path from it, with its text.
        fn files(folder: &Path) -> Vec<(String, String)> {
            let mut found = Vec::new();
            let mut stack = vec![folder.to_owned()];
            while let Some(at) = stack.pop() {
                for (_, path) in entries(&at) {
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    if meta.is_dir() {
                        stack.push(path);
                    } else if meta.is_file() {
                        let text = std::fs::read_to_string(&path).unwrap_or_default();
                        found.push((path.strip_prefix(folder).unwrap().display().to_string(), text));
                    }
                }
            }
            found.sort();
            found
        }
    }

    #[test]
    fn every_path_lands_in_its_new_place() {
        let sandbox = sandbox("lands");
        let before = Sandbox::files(&sandbox.home);
        let plan = sandbox.plan();
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        let said = plan.said();
        println!("{said}");
        execute(&plan, None, None).unwrap();
        let (h, d) = (sandbox.home.join(".polybius"), sandbox.home.join("polybius"));
        let w = d.join("workspaces/atlas");
        let text = |path: &Path| std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for (path, expected) in [
            (w.join("workspace.db"), "db"),
            (w.join("workspace.db-wal"), "wal"),
            (w.join("files/12"), "attachment"),
            (w.join("avatars/1"), "picture"),
            (w.join("folders/.migrated/3/a.md"), "old"),
            (w.join("AGENTS.md"), "# Rules"),
            (w.join("instructions-history/1.md"), "# Old rules"),
            (w.join("backups/2026-11-01-000000/polybius.db"), "copy"),
            (w.join("channels/polybius/repository.git/HEAD"), "polybius"),
            (w.join("channels/engine/repository.git/HEAD"), "engine"),
            (w.join(".removed/9.git/HEAD"), "orphan"),
            (w.join(".removed/direct-5.git/HEAD"), "set aside"),
            (w.join("channels/engine/data/runs/loss.log"), "0.5"),
            (w.join("channels/engine/notes.txt"), "own"),
            (w.join("agents/claude/home/.claude/CLAUDE.md"), "memory"),
            (w.join("agents/claude/home/proposals/AGENTS.md"), "# Proposed"),
            (w.join("agents/claude/home/tmp/plan.md"), "plan"),
            (w.join("channels/polybius/copies/claude/.git/HEAD"), "copy"),
            (w.join("channels/polybius/copies/claude@kept-17/.git/HEAD"), "kept"),
            (w.join("agents/claude/leftovers/work/gone/.git/HEAD"), "gone"),
            (w.join("channels/polybius/copies/claude@4-9/.git/HEAD"), "session copy"),
            (w.join("channels/engine/copies/claude@4-9-kept-18/.git/HEAD"), "session kept"),
            (w.join("channels/polybius/copies/claude@cache/CACHEDIR.TAG"), "cache"),
            (w.join("agents/claude/sessions/4-9/projects/-workspace/1.jsonl"), "transcript"),
            (w.join("agents/claude/inbox/4-9/file.png"), "png"),
            (w.join("agents/claude/claude-settings.json"), "{}"),
            (h.join("build-slot/cargo"), "slot"),
            (h.join("keys/signing/1"), "signing"),
            (h.join("keys/push.key"), "push"),
            (h.join("update.json"), "{}"),
            (h.join("logs/update.log"), "log"),
            (h.join("terminals/1.json"), "terminal"),
            (h.join("bin/polybius"), "binary"),
            (h.join("web/index.html"), "<html>"),
            (h.join("build/.git/polybius-build"), "mark"),
            (sandbox.home.join("backups/polybius-backup/2026-11-02-000000/backup.json"), "{}"),
        ] {
            assert_eq!(text(&path), expected, "{}", path.display());
        }
        assert!(h.join(program::MARK).is_file());
        // The environment file: its paths the new ones, the first version kept.
        let env = program::read_env(&h.join("env"));
        let value = |name: &str| env.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        assert_eq!(value("POLYBIUS_DATA"), Some(d.display().to_string()));
        assert_eq!(value("POLYBIUS_WEB"), None);
        assert_eq!(value("POLYBIUS_BUILD"), None);
        assert_eq!(value("POLYBIUS_TERMINAL").as_deref(), Some("1"));
        assert_eq!(value("POLYBIUS_LAYOUT"), None);
        assert_eq!(value("CARGO_TARGET_DIR"), Some(h.join("build/target").display().to_string()));
        assert!(h.join("env.before-layout").is_file());
        // The unit runs the program from its folder.
        let unit = text(&sandbox.home.join(".config/systemd/user/polybius.service"));
        assert!(unit.contains("ExecStart=%h/.polybius/bin/polybius serve\nEnvironmentFile=%h/.polybius/env\n"), "{unit}");
        assert!(sandbox.home.join(".config/systemd/user/polybius.service.before-layout").is_file());
        // What the old folder keeps.
        let old = &sandbox.data;
        assert_eq!(std::fs::read_link(old.join("env")).unwrap(), h.join("env"));
        assert_eq!(text(&old.join("env")), text(&h.join("env")));
        assert_eq!(std::fs::read_link(old.join("channels/engine/data")).unwrap(), w.join("channels/engine/data"));
        assert_eq!(text(&old.join("channels/engine/data/runs/loss.log")), "0.5", "the old path still leads there");
        assert_eq!(text(&old.join("repositories/4.git/HEAD")), "polybius");
        assert!(old.join("polybius.db").is_dir() && d.join("polybius.db").is_dir());
        assert_eq!(super::super::read_moved(old), Some(d.clone()));
        assert_eq!(std::fs::read_link(sandbox.home.join("polybius-release/polybius")).unwrap(), h.join("bin/polybius"));
        assert!(old.join("stray.txt").is_file() && old.join("agent/inbox/old.txt").is_file());
        assert!(!old.join(JOURNAL).exists() && !d.join(UNDER_WAY).exists() && d.join(RECORD).is_file());
        // Found from either folder, the workspace is in its new place.
        let found = Layout::found_with(old.clone(), None, true);
        assert_eq!(found, Layout::v2(&h, &d, "atlas", "claude", Some(old.clone())));
        assert_eq!(Layout::found_with(d.clone(), None, true), found);
        assert!(super::super::guard(&found).is_ok());
        // Undone, everything is as it was (but the folders it made, and what the old folder holds it with), even once
        // served from the new folders (which leaves its lock, its .gitignore and empty folders there).
        for made in [d.join("avatars"), h.join("terminals")] {
            std::fs::create_dir_all(made).unwrap();
        }
        std::fs::write(d.join(".lock"), "").unwrap();
        std::fs::write(d.join(".gitignore"), "*\n").unwrap();
        undo_move(&d).unwrap();
        let mut after = Sandbox::files(&sandbox.home);
        after.retain(|(path, _)| !path.ends_with(HELD));
        assert_eq!(after, before);
        assert!(!h.exists() && !d.exists());
    }

    #[test]
    fn a_failed_move_is_undone_and_a_cut_one_goes_on() {
        let sandbox = sandbox("undone");
        let before = Sandbox::files(&sandbox.home);
        let plan = sandbox.plan();
        // A step that fails halfway: everything done is undone, and why is noted.
        let halfway = plan.steps.len() / 2;
        let failed = execute(&plan, None, Some(halfway)).unwrap_err();
        assert!(failed.contains("was undone"), "{failed}");
        let mut after = Sandbox::files(&sandbox.home);
        after.retain(|(path, _)| !path.ends_with(FAILED));
        assert_eq!(after, before);
        assert!(sandbox.data.join(FAILED).is_file());
        assert!(!sandbox.home.join("polybius").exists() && !sandbox.home.join(".polybius").exists());
        // Cut short (its journal left, as a killed server leaves it): it goes on from there.
        let mut journal = Journal { plan: plan.clone(), done: Vec::new() };
        for (n, step) in plan.steps.iter().enumerate().take(halfway) {
            let mut made = Vec::new();
            run(step, &mut made).unwrap();
            journal.done.push(Done { step: n, made });
        }
        write_journal(&sandbox.data.join(JOURNAL), &journal).unwrap();
        assert_eq!(Layout::found_with(sandbox.data.clone(), None, true), Layout::legacy(&sandbox.data));
        let cut = cut_short(&sandbox.data).unwrap();
        // (Its steps done again find themselves done.)
        let mut again = cut.clone();
        again.done.truncate(halfway.saturating_sub(3));
        execute(&cut.plan, Some(again), None).unwrap();
        let w = sandbox.home.join("polybius/workspaces/atlas");
        assert_eq!(std::fs::read_to_string(w.join("channels/polybius/repository.git/HEAD")).unwrap(), "polybius");
        assert_eq!(std::fs::read_to_string(sandbox.home.join(".polybius/keys/push.key")).unwrap(), "push");
        assert!(!sandbox.data.join(JOURNAL).exists());
        assert!(!sandbox.data.join(FAILED).exists(), "a move done forgets the one that failed");
    }

    #[test]
    fn a_move_is_refused_where_it_cannot_be_made() {
        let sandbox = sandbox("refused");
        file(&sandbox.home.join("polybius/old-checkout/README.md"), "a checkout");
        file(&sandbox.data.join("agent/home/tmp/left.txt"), "left");
        let plan = sandbox.plan();
        assert!(plan.problems.iter().any(|p| p.contains("has something in it already")), "{:?}", plan.problems);
        assert!(plan.problems.iter().any(|p| p.contains("where the agent's tmp are to go")), "{:?}", plan.problems);
        assert!(execute(&plan, None, None).is_err());
        assert!(sandbox.data.join("polybius.db").is_file(), "nothing moved");
    }

    #[test]
    fn cleanup_removes_what_the_old_folder_keeps() {
        let sandbox = sandbox("cleanup");
        let plan = sandbox.plan();
        execute(&plan, None, None).unwrap();
        let layout = sandbox.target().layout(&sandbox.data);
        let said = cleanup(&layout).unwrap();
        assert!(said.contains("stray.txt"), "{said}");
        assert!(!said.contains("agent-sessions-work"), "empty folders go: {said}");
        let old = &sandbox.data;
        for gone in ["MOVED", "env", "polybius.db", "channels", "repositories", "agent-locks", "agent-targets"] {
            assert!(!there(&old.join(gone)), "{gone} is gone");
        }
        assert!(!sandbox.home.join(".polybius/env.before-layout").exists());
        assert!(!sandbox.home.join("polybius").join(RECORD).exists());
        assert!(sandbox.home.join(".polybius/env").is_file());
        assert!(old.join("stray.txt").is_file(), "what it does not know stays");
    }
}
