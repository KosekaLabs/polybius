//! Backups of the whole workspace: its database, the channels' repositories (with their drafts and icons beside them),
//! the channels' data folders, the attachments, the profile pictures, the workspace's instructions and their history,
//! the agent's home (its memory, without its caches), Polybius's keys and its environment file, copied into a folder of
//! their own, named by the moment it was made (in UTC), in the backups' place. Polybius makes one a day by itself once a
//! place is set (by `POLYBIUS_BACKUPS`, set at installation, or by an admin in the settings), and one whenever it is
//! asked (the settings, or `polybius backup`); it keeps the last few, fourteen unless told otherwise.
//!
//! The folder chosen is Polybius's own, empty at first (`polybius` in the server's folder for backups: `/backup/polybius`,
//! say), and holds them directly, each a mirror of the program's folder and the data folder (see `layout`): `.polybius/` (its `env` and `keys/`, by
//! those names wherever the installation keeps them) and `polybius/` (its `layout.json` and
//! `workspaces/<ws>/`, as there, without the agent's copies, build caches or sessions). A build cache in a channel's
//! data folder or the agent's home is left out: any folder that says it is one with a `CACHEDIR.TAG` (the cache
//! directories' convention, which Cargo follows in every `target`).
//!
//! Each backup is whole, yet costs only what changed: a file the last backup has, unchanged, is linked to it rather
//! than copied (git's objects and the attachments never change, and a data folder's large files seldom do). The
//! database is copied while it is held, so the copy is one moment of it; each repository is copied under its lock. A data folder and the agent's home, which the agent writes in, are read without ever
//! following a link, and what in them cannot be read is left out (said in the log) rather than fail the backup. A backup
//! is written as `{name}.partial` and renamed once complete, so a half-made one is never taken for a backup.
//!
//! A backup may hold only the records instead (`Scope::Records`: the databases, the attachments, the pictures, the
//! instructions and their history, the layout's record), what a rollback puts back (see `rollback`): the update's own
//! where backups go nowhere, and what a rollback sets aside. Each backup says which it is (`backup.json`), and lists
//! the folders of the workspaces, channels and agents there were as it was made (`rollback.json`). A backup an update
//! made for its rollback is kept out of the rotation (`kept.json` in it says why) until a later update has made its
//! own; one a rollback set aside holds what the rollback discarded, so it is never rotated: it stays until an admin
//! removes it, and never counts among those kept.

use polybius_protocol::words::words;
use std::{
    path::{Path as FsPath, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};

use axum::{Json, extract::State};
use polybius_protocol::{Backup, Backups, EditBackups};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{now, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
};

/// How many backups are kept unless an admin says otherwise.
const KEEP: i64 = 14;
/// How often the server checks whether the day's backup is due.
const CHECK: Duration = Duration::from_secs(10 * 60);
/// How long after a backup the next one is made.
const DAILY: i64 = 24 * 60 * 60 * 1000;

/// One backup at a time; and what went wrong with the last attempt, if anything did, with the folder it was made in
/// (said only while backups still go there: a folder chosen since makes it moot).
static RUNNING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static PROBLEM: LazyLock<Mutex<Option<(PathBuf, String)>>> = LazyLock::new(|| Mutex::new(None));
/// Whether the day's backups fail, since the last that worked: the admins are told once of a run of failures.
static FAILING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What a backup says of itself (`backup.json` in it).
#[derive(Serialize, Deserialize)]
struct About {
    made_at: i64,
    version: String,
    size: i64,
    /// What it holds (a backup from before it was said holds everything).
    #[serde(default)]
    scope: Scope,
}

/// What a backup holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Everything (see the top): what the day's backups and those asked for hold.
    #[default]
    Whole,
    /// The records only: the databases, the attachments, the pictures, the instructions and their history, the
    /// layout's record. What a rollback puts back, and so what it sets aside.
    Records,
}

/// Why a backup is kept out of the rotation (`kept.json` in it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kept {
    /// An update made it, for its rollback: let go into the rotation once a later update has made its own.
    Update,
    /// A rollback set aside in it what was written since the update it undid, which Polybius holds nowhere else: never
    /// rotated (only an admin removes it), and never counted among those kept, so it pushes no other backup out.
    SetAside,
}

/// The file in a backup that keeps it out of the rotation, and says why.
const KEPT: &str = "kept.json";

#[derive(Serialize, Deserialize)]
struct KeptFile {
    why: Kept,
}

/// Why the backup at `backup` is kept out of the rotation, if it is.
fn kept_for(backup: &FsPath) -> Option<Kept> {
    let read: KeptFile = serde_json::from_slice(&std::fs::read(backup.join(KEPT)).ok()?).ok()?;
    Some(read.why)
}

/// When the backup at `backup` was made, and what it holds, as it says (`backup.json`).
pub(crate) fn about_of(backup: &FsPath) -> Option<(i64, Scope)> {
    let about: About = serde_json::from_slice(&std::fs::read(backup.join("backup.json")).ok()?).ok()?;
    Some((about.made_at, about.scope))
}

/// Lets go into the rotation the backups in `folder` an update kept for its rollback, but `but` (a later update's own:
/// the one before can be rolled back to no longer).
pub(crate) fn let_go_of_updates(folder: &FsPath, but: &FsPath) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path != but && kept_for(&path) == Some(Kept::Update) {
            let _ = std::fs::remove_file(path.join(KEPT));
        }
    }
}

/// Lets the oldest backups in `folder` go, beyond the newest `keep`: only those in the rotation (an update's kept for
/// its rollback and every one a rollback set aside are out of it, and not counted; what an interrupted one left aside,
/// a folder named as a backup but holding none, of an earlier way of keeping them, counts).
fn rotate(folder: &FsPath, keep: usize) {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| is_backup_name(name) && kept_for(&folder.join(name)).is_none())
        .collect();
    names.sort_by(|a, b| b.cmp(a));
    for old in names.into_iter().skip(keep) {
        if let Err(e) = std::fs::remove_dir_all(folder.join(&old)) {
            tracing::warn!("The old backup {old} could not be removed: {e}");
        }
    }
}

/// How a backup is made: what it holds, whether it is kept out of the rotation, the connections it is given already
/// held (a rollback's, at its restart: none of them is then taken), and how many of those in its folder are kept.
pub(crate) struct Made<'a> {
    pub scope: Scope,
    pub kept: Option<Kept>,
    pub held: Option<&'a Held<'a>>,
    pub keep: usize,
}

/// The connections a backup is given already held, by the caller (see `rollback`): the installation's accounts', and
/// each workspace's, by its id.
pub(crate) struct Held<'a> {
    pub accounts: &'a turso::Connection,
    pub workspaces: Vec<(polybius_protocol::Id, &'a turso::Connection)>,
}

/// The folders a backup lists of the installation as it was made (`rollback.json` in it): the workspaces' (in the data
/// folder's `workspaces/`), and, for each workspace backed up, its channels' (`channels/`) and its agents' (`agents/`).
/// A rollback sets aside those made since (see `rollback`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folders {
    pub workspaces: Vec<String>,
    pub of: std::collections::BTreeMap<String, WorkspaceFolders>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFolders {
    pub channels: Vec<String>,
    pub agents: Vec<String>,
}

/// The file in a backup that lists its folders.
pub const FOLDERS: &str = "rollback.json";

/// The names of the folders in `dir` (none hidden), in order.
pub(crate) fn folders_in(dir: &FsPath) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// A moment as a backup's name: `2026-11-13-030000` (UTC).
pub fn stamp(ms: i64) -> String {
    crate::db::utc(ms).replace(' ', "-").replace(':', "")
}

/// Whether a folder's name is a backup's (and nothing else in the backups' place is ever touched).
pub fn is_backup_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 17
        && bytes.iter().enumerate().all(|(at, b)| if matches!(at, 4 | 7 | 10) { *b == b'-' } else { b.is_ascii_digit() })
}

/// The program's folder in a backup, and the data folder there.
const PROGRAM: &str = ".polybius";
const DATA: &str = "polybius";

/// Where backups go (see `folder_in`).
pub async fn folder(state: &AppState) -> ApiResult<Option<PathBuf>> {
    folder_in(&state.accounts).await
}

/// Where backups go, from the database alone (for a restore, the server stopped): the folder an admin chose (empty:
/// none), else `POLYBIUS_BACKUPS`, else none.
pub async fn folder_in(db: &crate::db::Db) -> ApiResult<Option<PathBuf>> {
    let chosen = match setting(db, "backup_folder").await? {
        Some(chosen) => chosen,
        None => std::env::var("POLYBIUS_BACKUPS").unwrap_or_default(),
    };
    Ok(Some(chosen.trim().to_owned()).filter(|f| !f.is_empty()).map(PathBuf::from))
}

/// How many backups are kept where backups go.
pub(crate) async fn keep_count(state: &AppState) -> usize {
    usize::try_from(keep(state).await.unwrap_or(KEEP)).unwrap_or(14)
}

async fn keep(state: &AppState) -> ApiResult<i64> {
    Ok(setting(&state.accounts, "backup_keep").await?.and_then(|k| k.parse().ok()).filter(|k| *k >= 1).unwrap_or(KEEP))
}

/// The backups in a place, newest first.
pub fn list(folder: &FsPath) -> Vec<Backup> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut backups: Vec<Backup> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !is_backup_name(&name) {
                return None;
            }
            let about: Option<About> =
                std::fs::read(e.path().join("backup.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
            let about = about?;
            Some(Backup { name, made_at: about.made_at, size: about.size })
        })
        .collect();
    backups.sort_by(|a, b| b.name.cmp(&a.name));
    backups
}

/// What a copy did: how many bytes the backup holds, and how many were copied rather than linked.
#[derive(Default)]
struct Copied {
    size: i64,
    new: i64,
}

/// Copies a folder into a backup, file by file: a file the last backup has (same size, same time) is linked to it,
/// anything else copied with its time kept. Links are not followed; temporary files are left out.
fn copy_tree(from: &FsPath, to: &FsPath, last: Option<&FsPath>, copied: &mut Copied) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let name = entry.file_name();
        let shown = name.to_string_lossy();
        if shown.ends_with(".part") || shown == "polybius.sock" || shown == ".lock" {
            continue;
        }
        let (source, target) = (entry.path(), to.join(&name));
        // A file deleted while the backup runs (an attachment, a picture) is simply not in it.
        let kind = match std::fs::symlink_metadata(&source) {
            Ok(kind) => kind,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let done = if kind.is_dir() {
            let last = last.map(|l| l.join(&name));
            copy_tree(&source, &target, last.as_deref().filter(|l| l.is_dir()), copied)
        } else if kind.is_file() {
            copy_file(&source, &target, last.map(|l| l.join(&name)).as_deref(), &kind, copied)
        } else {
            Ok(())
        };
        match done {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            done => done?,
        }
    }
    Ok(())
}

/// The file that marks a build cache's folder, and how it begins (the cache directories' convention:
/// <https://bford.info/cachedir/>).
const CACHE_TAG: &str = "CACHEDIR.TAG";
const CACHE_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Whether a folder opened (`dir`), listing `listed`, is a build cache: it holds a `CACHEDIR.TAG` file (not a link)
/// that begins as the convention says.
fn is_cache(dir: &std::fs::File, listed: &[(std::ffi::OsString, std::fs::Metadata)]) -> bool {
    use std::io::Read as _;
    if !listed.iter().any(|(name, kind)| name == CACHE_TAG && kind.is_file()) {
        return false;
    }
    let Ok(file) = crate::channel_data::child_file(dir, std::ffi::OsStr::new(CACHE_TAG)) else { return false };
    let mut start = Vec::with_capacity(CACHE_SIGNATURE.len());
    file.take(CACHE_SIGNATURE.len() as u64).read_to_end(&mut start).is_ok() && start == CACHE_SIGNATURE
}

/// Copies a folder the agent writes in (a channel's data folder, the agent's home), opened (`from`), into a backup, as
/// `copy_tree` does, but never through a link: each folder and file is opened from the one holding it (see
/// `channel_data`). What cannot be opened is left out, with a warning; only writing the backup fails it. What `skip`
/// names is left out at any depth, and so is a build cache (a folder with a `CACHEDIR.TAG`: see `is_cache`), made
/// again when needed. `depth`: how deep it is.
fn copy_data(
    from: &std::fs::File,
    to: &FsPath,
    last: Option<&FsPath>,
    copied: &mut Copied,
    depth: usize,
    skip: &dyn Fn(&std::ffi::OsStr) -> bool,
) -> std::io::Result<()> {
    let listed = match crate::channel_data::entries(from) {
        Ok(listed) => listed,
        Err(e) => {
            std::fs::create_dir_all(to)?;
            tracing::warn!("A backup left out what {} holds: {e}", to.display());
            return Ok(());
        }
    };
    if is_cache(from, &listed) {
        return Ok(());
    }
    std::fs::create_dir_all(to)?;
    for (name, kind) in listed {
        if skip(&name) {
            continue;
        }
        let (target, last) = (to.join(&name), last.map(|l| l.join(&name)));
        if kind.is_dir() && depth < 64 {
            match crate::channel_data::child_folder(from, &name) {
                Ok(child) => copy_data(&child, &target, last.as_deref().filter(|l| l.is_dir()), copied, depth + 1, skip)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("A backup left out {}: {e}", target.display()),
            }
        } else if kind.is_file() {
            match crate::channel_data::child_file(from, &name) {
                Ok(file) => copy_opened(file, &target, last.as_deref(), copied)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("A backup left out {}: {e}", target.display()),
            }
        }
    }
    Ok(())
}

/// Copies a file opened (`file`) into a backup: linked to the last backup's (`last`) when that has it unchanged (same
/// size, same time), else copied with its time kept.
fn copy_opened(mut file: std::fs::File, target: &FsPath, last: Option<&FsPath>, copied: &mut Copied) -> std::io::Result<()> {
    let meta = file.metadata()?;
    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    copied.size += size;
    let modified = meta.modified()?;
    if let Some(last) = last
        && let Ok(previous) = std::fs::symlink_metadata(last)
        && previous.is_file()
        && previous.len() == meta.len()
        && previous.modified().ok() == Some(modified)
        && std::fs::hard_link(last, target).is_ok()
    {
        return Ok(());
    }
    let mut out = std::fs::File::create(target)?;
    std::io::copy(&mut file, &mut out)?;
    out.set_modified(modified)?;
    copied.new += size;
    Ok(())
}

fn copy_file(
    source: &FsPath,
    target: &FsPath,
    last: Option<&FsPath>,
    meta: &std::fs::Metadata,
    copied: &mut Copied,
) -> std::io::Result<()> {
    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    copied.size += size;
    let modified = meta.modified()?;
    if let Some(last) = last
        && let Ok(previous) = std::fs::metadata(last)
        && previous.len() == meta.len()
        && previous.modified().ok() == Some(modified)
        && std::fs::hard_link(last, target).is_ok()
    {
        return Ok(());
    }
    std::fs::copy(source, target)?;
    // (Opened only to read: git's objects are read-only, and their owner may set their times all the same.)
    std::fs::File::open(target)?.set_modified(modified)?;
    copied.new += size;
    Ok(())
}

/// What a backup leaves out of the agent's home, at any depth: caches and builds, made again when needed.
fn left_out_of_home(name: &std::ffi::OsStr) -> bool {
    matches!(name.to_str(), Some(".cache" | ".npm" | ".cargo" | ".rustup" | "target" | "node_modules"))
}

/// Every agent's home in the workspace: the first agent's, then each other agent's (`agents/<agent>/home`), each a real
/// folder (none followed through a link).
fn agent_homes(layout: &Layout) -> Vec<PathBuf> {
    let first = layout.agent_home();
    let mut homes = vec![first.clone()];
    let agents = layout.agents();
    if std::fs::symlink_metadata(&agents).is_ok_and(|m| m.is_dir()) {
        let mut others: Vec<PathBuf> = std::fs::read_dir(&agents)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path().join("home"))
            .filter(|home| *home != first && std::fs::symlink_metadata(home).is_ok_and(|m| m.is_dir()))
            .collect();
        others.sort();
        homes.extend(others);
    }
    homes
}

/// Where a part of the workspace (`path`) goes in a backup: a mirror of the program's folder (`.polybius/…`) and of the
/// data folder (`polybius/…`). The names are logical: the environment file is `.polybius/env` and the keys are
/// `.polybius/keys/…` wherever the installation keeps them (its settings' folder, its data folder).
fn in_backup(layout: &Layout, path: &FsPath) -> PathBuf {
    if path == layout.environment() {
        return FsPath::new(PROGRAM).join(crate::layout::program::ENV);
    }
    if let Ok(inside) = path.strip_prefix(layout.keys()) {
        let keys = FsPath::new(PROGRAM).join("keys");
        return if inside.as_os_str().is_empty() { keys } else { keys.join(inside) };
    }
    match path.strip_prefix(layout.home()) {
        Ok(inside) => FsPath::new(PROGRAM).join(inside),
        Err(_) => FsPath::new(DATA).join(path.strip_prefix(layout.data()).unwrap_or(path)),
    }
}

/// Where the last backup (if any) has a part (`placed`: its name in this backup), if it has it.
fn in_last(last: Option<&FsPath>, placed: &FsPath) -> Option<PathBuf> {
    Some(last?.join(placed)).filter(|path| std::fs::symlink_metadata(path).is_ok())
}

/// Makes a backup of the workspace in `folder`, and lets the oldest go beyond what is kept.
pub async fn make(state: &AppState, folder: &FsPath) -> ApiResult<Backup> {
    let Ok(_running) = RUNNING.try_lock() else { return Err(ApiError::Conflict("A backup is being made already.".into())) };
    let keep = keep_count(state).await;
    let made = make_now(state, folder, &Made { scope: Scope::Whole, kept: None, held: None, keep }).await;
    *PROBLEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
        made.as_ref().err().map(|e| (folder.to_owned(), format!("{e}")));
    if made.is_ok() {
        FAILING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    made
}

/// Makes the day's backup if it is due (none in the last day, the folder chosen): answers whether one was attempted.
async fn if_due(state: &AppState) -> bool {
    let Ok(Some(folder)) = folder(state).await else { return false };
    let listed = folder.clone();
    let latest = tokio::task::spawn_blocking(move || list(&listed).first().map(|b| b.made_at)).await.ok().flatten();
    if latest.is_some_and(|at| now() - at < DAILY) {
        return false;
    }
    if let Err(e) = make(state, &folder).await {
        tracing::error!("The day's backup could not be made: {e:?}");
        if !FAILING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            alert_admins(state, e).await;
        }
    }
    true
}

/// Tells the admins' devices that the day's backup failed, and why (once a run of failures: on the first).
async fn alert_admins(state: &AppState, problem: ApiError) {
    let Ok(admins) = crate::access::admins(&state.db).await else { return };
    let people = admins.iter().filter(|a| !a.is_agent).map(|a| a.id).collect();
    let problem = problem.words();
    crate::push::alert(state, people, move |language| {
        serde_json::json!({
            "title": words("The day's backup failed").render(language),
            "body": problem.render(language),
            "tag": "backup",
        })
    });
}

/// Makes a backup as `made` says, in `folder` (an update's, a rollback's), waiting for one under way to end, unless
/// the caller holds the backups' turn already (`one_at_a_time`), as it must when it gives held connections.
pub(crate) async fn make_as(state: &AppState, folder: &FsPath, made: &Made<'_>) -> ApiResult<Backup> {
    let _running = if made.held.is_some() { None } else { Some(RUNNING.lock().await) };
    make_now(state, folder, made).await
}

/// The backups' turn, held: no backup is made meanwhile (one under way ends first). A rollback holds it before it holds
/// the databases, which a backup under way would wait for.
pub(crate) async fn one_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
    RUNNING.lock().await
}

/// Makes the backup; what it wrote goes if it fails.
async fn make_now(state: &AppState, folder: &FsPath, made: &Made<'_>) -> ApiResult<Backup> {
    let mut started = None;
    let made = copy_workspace(state, folder, &mut started, made).await;
    if made.is_err()
        && let Some(target) = started
    {
        let _ = tokio::fs::remove_dir_all(target).await;
    }
    made
}

/// Copies the workspace into a new backup in `folder` (`started` says where, once it is made), as `made` says.
async fn copy_workspace(state: &AppState, folder: &FsPath, started: &mut Option<PathBuf>, made: &Made<'_>) -> ApiResult<Backup> {
    let failed = |what: polybius_protocol::words::Words, e: std::io::Error| {
        tracing::error!("A backup could not {what}: {e}");
        ApiError::BadRequest(words("The backup could not {what}: {e}.").with("what", what).with("e", e.to_string()))
    };
    // Made once, when it is chosen: if it is gone (its disk not mounted, say), the backup is not made elsewhere.
    if !tokio::fs::metadata(folder).await.is_ok_and(|m| m.is_dir()) {
        return Err(failed(
            words("find its folder"),
            std::io::Error::other(format!("{} is not there (is its disk mounted?)", folder.display())),
        ));
    }
    // What an interrupted backup left is no backup.
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.strip_suffix(".partial").is_some_and(is_backup_name) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    // A backup a second at most: a name already taken waits for the next second.
    let mut made_at = now();
    while folder.join(stamp(made_at)).exists() {
        tokio::time::sleep(Duration::from_millis(200)).await;
        made_at = now();
    }
    let name = stamp(made_at);
    let target = folder.join(format!("{name}.partial"));
    // (Linked to the last that holds all it holds: a whole backup's to the last whole one, the records' to the last.)
    let last = list(folder)
        .into_iter()
        .map(|b| folder.join(&b.name))
        .find(|b| made.scope == Scope::Records || about_of(b).is_some_and(|(_, scope)| scope == Scope::Whole));
    tokio::fs::create_dir_all(&target).await.map_err(|e| failed(words("make its folder"), e))?;
    *started = Some(target.clone());
    {
        // Only the server's user reads a backup: it holds the workspace's secrets.
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|e| failed(words("make its folder private"), e))?;
    }
    let mut copied = Copied::default();
    // The installation's accounts, held while they are copied (with their write-ahead log), so the copy is one moment
    // of them; then each workspace (the first with the installation's own parts: its keys, its environment file, the
    // people's pictures).
    let mut folders = Folders::default();
    {
        let guard;
        let conn = match made.held {
            Some(held) => held.accounts,
            None => {
                guard = state.accounts.conn().await;
                &*guard
            }
        };
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
        // (The workspaces there are, as their accounts say, the accounts held.)
        folders.workspaces = folders_in(&state.layout.data().join("workspaces"));
        let accounts = state.layout.accounts();
        let mut log = accounts.clone().into_os_string();
        log.push("-wal");
        for source in [accounts, PathBuf::from(log)] {
            if let Ok(meta) = std::fs::metadata(&source) {
                let to = target.join(in_backup(&state.layout, &source));
                if let Some(parent) = to.parent() {
                    tokio::fs::create_dir_all(parent).await.map_err(|e| failed(words("copy the accounts"), e))?;
                }
                tokio::fs::copy(&source, &to).await.map_err(|e| failed(words("copy the accounts"), e))?;
                copied.size += i64::try_from(meta.len()).unwrap_or(0);
                copied.new += i64::try_from(meta.len()).unwrap_or(0);
            }
        }
    }
    let mut workspaces = vec![state.clone()];
    workspaces.extend(state.install().all().into_iter().filter(|w| w.workspace.id != state.workspace.id));
    for (n, workspace) in workspaces.iter().enumerate() {
        let held = made.held.and_then(|h| h.workspaces.iter().find(|(id, _)| *id == workspace.workspace.id).map(|(_, c)| *c));
        let (part, listed) = copy_parts(workspace, &target, last.clone(), n == 0, made.scope, held).await?;
        copied.size += part.size;
        copied.new += part.new;
        folders.of.insert(workspace.layout.workspace().to_owned(), listed);
    }

    let listed = serde_json::to_vec_pretty(&folders).map_err(|_| ApiError::Internal)?;
    tokio::fs::write(target.join(FOLDERS), listed).await.map_err(|e| failed(words("finish"), e))?;
    if let Some(why) = made.kept {
        let kept = serde_json::to_vec_pretty(&KeptFile { why }).map_err(|_| ApiError::Internal)?;
        tokio::fs::write(target.join(KEPT), kept).await.map_err(|e| failed(words("finish"), e))?;
    }
    let about = About { made_at, version: env!("CARGO_PKG_VERSION").to_owned(), size: copied.size, scope: made.scope };
    let written = serde_json::to_vec_pretty(&about).map_err(|_| ApiError::Internal)?;
    tokio::fs::write(target.join("backup.json"), written).await.map_err(|e| failed(words("finish"), e))?;
    // Everything it copied is written to the disk before it is named a backup, and its name after: a power cut never
    // leaves a backup whose copies are empty, nor one that comes back half made (which the next backup removes), as the
    // version an update installs migrates the data at once.
    let synced = target.clone();
    tokio::task::spawn_blocking(move || crate::rollback::sync_fs(&synced))
        .await
        .map_err(|_| ApiError::Internal)?
        .map_err(|e| failed(words("finish"), e))?;
    let finished = folder.join(&name);
    tokio::fs::rename(&target, &finished).await.map_err(|e| failed(words("finish"), e))?;
    *started = Some(finished.clone());
    let named = folder.to_owned();
    tokio::task::spawn_blocking(move || crate::rollback::sync_dir(&named))
        .await
        .map_err(|_| ApiError::Internal)?
        .map_err(|e| failed(words("finish"), e))?;
    tracing::info!(
        "Backed up the workspace in {} ({} MB, {} MB of it new).",
        finished.display(),
        copied.size / 1_000_000,
        copied.new / 1_000_000
    );
    // The oldest go, beyond what is kept (an update's kept for its rollback, and every one a rollback set aside, aside).
    let (rotated, keep) = (folder.to_owned(), made.keep);
    let _ = tokio::task::spawn_blocking(move || rotate(&rotated, keep)).await;
    Ok(Backup { name, made_at, size: copied.size })
}

/// Copies one workspace's parts into the backup being made in `target` (the last backup, if any, in `last`): its
/// database, its repositories, its files, its channels' data folders, its agent's home; and with `installation`, the
/// installation's own (its keys, its environment file, the people's pictures, the layout's record). With
/// `Scope::Records`, only the records: no repository, data folder, agent's home, key or environment file. Its database
/// is held while it is copied, or `held` already. Answers what it copied, and the folders of its channels and agents
/// as they were, its database held.
async fn copy_parts(
    state: &AppState,
    target: &FsPath,
    last: Option<PathBuf>,
    installation: bool,
    scope: Scope,
    held: Option<&turso::Connection>,
) -> ApiResult<(Copied, WorkspaceFolders)> {
    let whole = scope == Scope::Whole;
    let failed = |what: polybius_protocol::words::Words, e: std::io::Error| {
        tracing::error!("A backup could not {what}: {e}");
        ApiError::BadRequest(words("The backup could not {what}: {e}.").with("what", what).with("e", e.to_string()))
    };
    let target = target.to_owned();
    let mut copied = Copied::default();
    let layout = state.layout.clone();

    // The database, held while it is copied (with its write-ahead log), so the copy is one moment of it.
    let listed;
    {
        let guard;
        let conn = match held {
            Some(conn) => conn,
            None => {
                guard = state.db.conn().await;
                &*guard
            }
        };
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
        // (Its channels and agents as the database copied knows them, held: none is made meanwhile.)
        listed = WorkspaceFolders { channels: folders_in(&layout.channels()), agents: folders_in(&layout.agents()) };
        for source in [layout.database(), layout.database_log()] {
            if let Ok(meta) = std::fs::metadata(&source) {
                let to = target.join(in_backup(&layout, &source));
                if let Some(parent) = to.parent() {
                    tokio::fs::create_dir_all(parent).await.map_err(|e| failed(words("copy the database"), e))?;
                }
                tokio::fs::copy(&source, &to).await.map_err(|e| failed(words("copy the database"), e))?;
                copied.size += i64::try_from(meta.len()).unwrap_or(0);
                copied.new += i64::try_from(meta.len()).unwrap_or(0);
            }
        }
    }
    // Each repository under its lock (nothing commits to it meanwhile).
    let repositories = if whole { state.git.repositories() } else { Vec::new() };
    for (id, from) in repositories {
        let lock = state.git.push_lock(id);
        let _held = lock.lock().await;
        let placed = in_backup(&layout, &from);
        let to = target.join(&placed);
        let last = in_last(last.as_deref(), &placed).filter(|l| l.is_dir());
        let part = tokio::task::spawn_blocking(move || {
            let mut copied = Copied::default();
            copy_tree(&from, &to, last.as_deref(), &mut copied).map(|()| copied)
        })
        .await
        .map_err(|_| ApiError::Internal)?
        .map_err(|e| failed(words("copy a repository"), e))?;
        copied.size += part.size;
        copied.new += part.new;
    }
    // The files no one changes in place (attachments, pictures, the instructions' history), the channels' data folders,
    // the keys, the files of their own, and the agent's home.
    let (target_folder, last_folder) = (target.clone(), last.clone());
    let rest = tokio::task::spawn_blocking(move || {
        let mut copied = Copied::default();
        let last = last_folder.as_deref();
        let mut shared = vec![layout.files(), layout.avatars(), layout.instructions_history()];
        if installation {
            shared.push(layout.people_avatars());
        }
        for from in shared {
            if from.is_dir() {
                let placed = in_backup(&layout, &from);
                let last = in_last(last, &placed).filter(|l| l.is_dir());
                copy_tree(&from, &target_folder.join(&placed), last.as_deref(), &mut copied)?;
            }
        }
        // Each channel's data folder (`channels/<channel>/data` in the workspace's folder), never through a link.
        let channels = layout.channels();
        let entries = if whole { std::fs::read_dir(&channels).ok() } else { None };
        for entry in entries.into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let source = channels.join(entry.file_name()).join(crate::channel_data::DATA);
            let Ok(from) = crate::channel_data::open_folder(&source, &[]) else { continue };
            let placed = in_backup(&layout, &source);
            let last = in_last(last, &placed).filter(|l| l.is_dir());
            copy_data(&from, &target_folder.join(&placed), last.as_deref(), &mut copied, 0, &|_| false)?;
        }
        // Polybius's keys (the push key, the commits' signing keys), as they are: private.
        let keys = layout.keys();
        if whole && installation && keys.is_dir() {
            let placed = in_backup(&layout, &keys);
            let last = in_last(last, &placed).filter(|l| l.is_dir());
            copy_tree(&keys, &target_folder.join(&placed), last.as_deref(), &mut copied)?;
        }
        // (The installation's own once, with the first workspace; each workspace's instructions with it.)
        let mut files = vec![layout.instructions()];
        if installation {
            files.push(layout.data().join(crate::layout::RECORD));
        }
        if whole && installation {
            files.push(layout.environment());
        }
        for from in files {
            if let Ok(meta) = std::fs::metadata(&from)
                && meta.is_file()
            {
                let placed = in_backup(&layout, &from);
                let to = target_folder.join(&placed);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let last = in_last(last, &placed);
                copy_file(&from, &to, last.as_deref(), &meta, &mut copied)?;
            }
        }
        // Each agent's home (its memory, its own files), never through a link, without its caches: the first agent's,
        // then each other's (in `agents/`).
        let homes = if whole { agent_homes(&layout) } else { Vec::new() };
        for home in homes {
            let Ok(from) = crate::channel_data::open_folder(&home, &[]) else { continue };
            let placed = in_backup(&layout, &home);
            let last = in_last(last, &placed).filter(|l| l.is_dir());
            copy_data(&from, &target_folder.join(&placed), last.as_deref(), &mut copied, 0, &left_out_of_home)?;
        }
        Ok::<_, std::io::Error>(copied)
    })
    .await
    .map_err(|_| ApiError::Internal)?
    .map_err(|e| failed(words("copy the files"), e))?;
    copied.size += rest.size;
    copied.new += rest.new;
    Ok((copied, listed))
}

/// Makes the day's backup whenever it is due, as long as the server runs.
pub fn schedule(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(CHECK).await;
            if_due(&state).await;
        }
    });
}

/// Whether a folder holds nothing but Polybius's backups (made or being made), or nothing: one it may keep them in.
fn holds_only_backups(folder: &FsPath) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else { return false };
    entries.flatten().all(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        is_backup_name(name.strip_suffix(".partial").unwrap_or(&name)) || name == crate::kept_folder::PROBE
    })
}

async fn overview(state: &AppState) -> ApiResult<Backups> {
    let folder = folder(state).await?;
    let backups = match &folder {
        Some(folder) => {
            let folder = folder.clone();
            tokio::task::spawn_blocking(move || list(&folder)).await.map_err(|_| ApiError::Internal)?
        }
        None => Vec::new(),
    };
    let problem = PROBLEM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .filter(|(made_in, _)| folder.as_ref() == Some(made_in))
        .map(|(_, problem)| problem.clone());
    Ok(Backups {
        folder: folder.map(|f| f.to_string_lossy().into_owned()),
        keep: keep(state).await?,
        backups,
        running: RUNNING.try_lock().is_err(),
        problem,
    })
}

/// `me` is an admin, or `403`.
async fn admin_only(state: &AppState, me: &polybius_protocol::User) -> ApiResult<()> {
    crate::access::require_of(&state.db, me, polybius_protocol::access::Act::SetBackups).await
}

/// `GET /api/backups`: where backups go, the backups there, and how the last attempt went (admins only).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Backups>> {
    admin_only(&state, &me).await?;
    Ok(Json(overview(&state).await?))
}

/// `PUT /api/backups`: where backups go (an empty folder: none) and how many are kept (admins only).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditBackups>,
) -> ApiResult<Json<Backups>> {
    admin_only(&state, &me).await?;
    to_completion(async move {
        let before = folder(&state).await?;
        let now_in = set(&state, form.folder.as_deref(), form.keep).await?;
        // (A folder chosen anew gets the day's backup at once if it is due, rather than at the next check.)
        if now_in.is_some() && now_in != before {
            let state = state.clone();
            tokio::spawn(async move { if_due(&state).await });
        }
        Ok(Json(overview(&state).await?))
    })
    .await
}

/// Sets where backups go (an empty folder: none) and how many are kept, each if given. Answers where they go.
pub async fn set(state: &AppState, folder: Option<&str>, keep: Option<i64>) -> ApiResult<Option<PathBuf>> {
    if let Some(keep) = keep
        && !(1..=365).contains(&keep)
    {
        return Err(ApiError::BadRequest("Keep between 1 and 365 backups.".into()));
    }
    if let Some(raw) = folder {
        if raw.trim().is_empty() {
            set_setting(&state.accounts, "backup_folder", Some("")).await?;
        } else {
            let folder = crate::kept_folder::choose(state, raw, crate::kept_folder::Kept::Backups, holds_only_backups).await?;
            set_setting(&state.accounts, "backup_folder", Some(&folder.to_string_lossy())).await?;
        }
    }
    if let Some(keep) = keep {
        set_setting(&state.accounts, "backup_keep", Some(&keep.to_string())).await?;
    }
    self::folder(state).await
}

/// How many backups are kept, and the backups (newest first), for the command line.
pub async fn kept(state: &AppState) -> ApiResult<(i64, Vec<Backup>)> {
    let overview = overview(state).await?;
    Ok((overview.keep, overview.backups))
}

/// `POST /api/backups`: makes a backup now (admins only).
pub async fn backup_now(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Backup>> {
    admin_only(&state, &me).await?;
    to_completion(async move {
        let folder = folder(&state).await?.ok_or_else(|| ApiError::BadRequest("Choose where backups go first.".into()))?;
        Ok(Json(make(&state, &folder).await?))
    })
    .await
}

/// Where a backup has what a restore takes: the workspace's own parts, the installation's, and the program's.
struct Source {
    /// The workspace's folder in it (`polybius/workspaces/<ws>`).
    workspace: PathBuf,
    /// The data folder in it (`polybius`): the installation's accounts, the people's pictures.
    data: PathBuf,
    /// The program's folder in it (`.polybius`): its keys, its environment file.
    program: PathBuf,
}

impl Source {
    /// The backup at `backup`, for the workspace laid out as `layout`: its workspace's folder by its name when the
    /// backup has it (a backup of several workspaces), else the first there. None if it holds no workspace.
    fn of(backup: &FsPath, layout: &Layout) -> Option<Source> {
        let data = backup.join(DATA);
        let workspaces = data.join("workspaces");
        let named = Some(workspaces.join(layout.workspace())).filter(|w| w.is_dir());
        let workspace = named.or_else(|| {
            let mut found: Vec<PathBuf> = std::fs::read_dir(&workspaces)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect();
            found.sort();
            found.into_iter().next()
        })?;
        Some(Source { workspace, data, program: backup.join(PROGRAM) })
    }

    fn database(&self) -> PathBuf {
        self.workspace.join("workspace.db")
    }

    fn database_log(&self) -> PathBuf {
        self.workspace.join("workspace.db-wal")
    }

    /// The first agent's home in it (`first`: its folder's name): `agents/<first>/home`, else the one agent's there.
    fn agent_home(&self, first: &str) -> PathBuf {
        let agents = self.workspace.join("agents");
        if agents.join(first).is_dir() {
            return agents.join(first).join("home");
        }
        let agent =
            std::fs::read_dir(&agents).into_iter().flatten().flatten().find(|e| e.file_type().is_ok_and(|t| t.is_dir()));
        agent.map_or_else(|| agents.join("none"), |agent| agent.path().join("home"))
    }

    /// The other agents' homes in it, each with its folder's name: every `agents/<agent>/home` but the first agent's.
    fn other_agent_homes(&self, first: &FsPath) -> Vec<(String, PathBuf)> {
        let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(self.workspace.join("agents"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().join("home")))
            .filter(|(_, home)| home != first && home.is_dir())
            .collect();
        found.sort();
        found
    }

    /// What each channel's folder holds of `part` in it (`repository.git`, or its data folder), by the channel's
    /// folder.
    fn in_channels(&self, part: &str) -> Vec<(String, PathBuf)> {
        let channels = self.workspace.join(crate::channel_data::CHANNELS);
        let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(channels)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().join(part)))
            .filter(|(_, path)| path.is_dir())
            .collect();
        found.sort();
        found
    }
}

/// Puts a backup back in place of the workspace's data (`polybius restore`, the server stopped): the database, the
/// repositories, the channels' data folders, the attachments, the pictures, the instructions
/// and their history, the agents' homes, the keys and the environment file (anything else in a backup is left out;
/// and anything else in the workspace stays as it is, the agent's copies and sessions with it). What the backup has is
/// first copied whole beside what it replaces (`.restoring-{moment}/` in the workspace's folder, and in the program's
/// for its parts; never linked: the database changes in place), and only then swapped in, by renames: what is there
/// now goes to `.before-restore-{moment}/` beside. Anything failing puts the workspace back as it was. A backup of the
/// records alone (`Scope::Records`) puts back only those: the repositories, the data folders, the agents' homes, the
/// keys and the environment file stay as they are. Answers where the old data went (the workspace's folder's).
pub async fn restore(layout: &Layout, backup: &FsPath) -> std::io::Result<PathBuf> {
    if !backup.join("backup.json").is_file() {
        return Err(std::io::Error::other(format!("{} is not a backup of Polybius.", backup.display())));
    }
    let Some(source) = Source::of(backup, layout).filter(|source| source.database().is_file()) else {
        return Err(std::io::Error::other(format!(
            "{} has no workspace's database (in {DATA}/workspaces/): nothing was restored.",
            backup.display()
        )));
    };
    let moment = stamp(now());
    let beside = |path: &FsPath, what: &str| -> PathBuf {
        let base = layout.base_of(path);
        base.join(format!(".{what}-{moment}")).join(path.strip_prefix(base).unwrap_or(path))
    };
    let staged = |path: &FsPath| beside(path, "restoring");
    let aside = |path: &FsPath| beside(path, "before-restore");
    let undo_staging = || {
        for base in [layout.root(), layout.home(), layout.config(), layout.data()] {
            let _ = std::fs::remove_dir_all(base.join(format!(".restoring-{moment}")));
        }
    };
    let whole = about_of(backup).is_none_or(|(_, scope)| scope == Scope::Whole);
    let first_home = source.agent_home(layout.first_agent());
    // What comes in, each from the backup to its place (none from the backup: only what is there goes aside).
    let mut parts: Vec<(Option<PathBuf>, PathBuf)> = vec![
        (Some(source.database()), layout.database()),
        (Some(source.database_log()), layout.database_log()),
        (None, layout.database_index()),
        (Some(source.workspace.join("files")), layout.files()),
        (Some(source.workspace.join("avatars")), layout.avatars()),
        (Some(source.workspace.join("instructions-history")), layout.instructions_history()),
        (Some(source.workspace.join(crate::work::INSTRUCTIONS)), layout.instructions()),
    ];
    // (The environment file goes back in place only where Polybius may write it: an installation's settings are root's,
    // so it is left beside the data instead, for an admin to put in place, see `restored_env`.)
    let env_in_place = !layout.roots().installed || writable(layout.config());
    let _ = std::fs::remove_file(restored_env(layout));
    if whole {
        parts.extend([
            (Some(first_home.clone()), layout.agent_home()),
            (Some(source.program.join("keys")), layout.keys()),
        ]);
        let env = source.program.join(crate::layout::program::ENV);
        if env_in_place {
            parts.push((Some(env), layout.environment()));
        } else if env.is_file() {
            leave_env(&env, &restored_env(layout))?;
        }
        // Each other agent's home, in its own folder.
        for (name, home) in source.other_agent_homes(&first_home) {
            parts.push((Some(home), layout.agents().join(name).join("home")));
        }
    }
    // The installation's accounts, with the people's pictures (a backup without them leaves those there as they are).
    let accounts = source.data.join(crate::accounts::FILE);
    if accounts.is_file() {
        let beside = |path: &FsPath, suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        };
        parts.push((None, beside(&layout.accounts(), "-shm")));
        parts.push((Some(beside(&accounts, "-wal")), beside(&layout.accounts(), "-wal")));
        parts.push((Some(accounts), layout.accounts()));
        parts.push((Some(source.data.join("avatars")), layout.people_avatars()));
    }
    // Each channel's repository and data folder, in its channel's folder.
    let channel_parts: &[&str] = if whole { &["repository.git", crate::channel_data::DATA] } else { &[] };
    for part in channel_parts {
        for (folder, from) in source.in_channels(part) {
            parts.push((Some(from), layout.channels().join(folder).join(part)));
        }
    }
    let copied = || {
        for (from, to) in &parts {
            let Some(from) = from else { continue };
            if std::fs::symlink_metadata(from).is_err() {
                continue;
            }
            let to = staged(to);
            std::fs::create_dir_all(to.parent().unwrap_or(FsPath::new("/")))?;
            copy_restored(from, &to)?;
        }
        // What is swapped: each part (one in another comes with it), and each channel's repository and data folder
        // there now (one the backup does not have goes aside).
        let mut swapped: Vec<PathBuf> = parts.iter().map(|(_, to)| to.clone()).collect();
        let channels = if whole { std::fs::read_dir(layout.channels()).ok() } else { None };
        for entry in channels.into_iter().flatten().flatten() {
            swapped.push(entry.path().join("repository.git"));
            swapped.push(entry.path().join(crate::channel_data::DATA));
        }
        swapped.sort();
        swapped.dedup();
        let outer = swapped.clone();
        swapped.retain(|path| !outer.iter().any(|other| other != path && path.starts_with(other)));
        Ok::<_, std::io::Error>(swapped)
    };
    let swapped = match copied() {
        Ok(swapped) => swapped,
        Err(e) => {
            undo_staging();
            return Err(std::io::Error::other(format!("the backup could not be copied ({e}); the workspace is unchanged")));
        }
    };
    // The swap: what is there goes aside, what came in takes its place. Every rename is recorded, so a failure undoes
    // them all, newest first.
    let mut renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut swap = |from: PathBuf, to: PathBuf| -> std::io::Result<()> {
        if std::fs::symlink_metadata(&from).is_ok() {
            std::fs::create_dir_all(to.parent().unwrap_or(FsPath::new("/")))?;
            std::fs::rename(&from, &to)?;
            renamed.push((from, to));
        }
        Ok(())
    };
    let done = swapped
        .iter()
        .try_for_each(|place| swap(place.clone(), aside(place)))
        .and_then(|()| swapped.iter().try_for_each(|place| swap(staged(place), place.clone())));
    if let Err(e) = done {
        for (from, to) in renamed.iter().rev() {
            let _ = std::fs::rename(to, from);
        }
        undo_staging();
        return Err(std::io::Error::other(format!("the backup could not be put in place ({e}); the workspace is as it was")));
    }
    undo_staging();
    let set_aside = layout.root().join(format!(".before-restore-{moment}"));
    std::fs::create_dir_all(&set_aside)?;
    Ok(set_aside)
}

/// Where a restore leaves the backup's environment file when it may not put it in place (an installation's settings'
/// folder is root's): `env.restored` in the data folder, the server user's alone, for an admin to install
/// (`sudo install -m 0640 -o root -g <user> <it> <settings>/env`).
pub fn restored_env(layout: &Layout) -> PathBuf {
    layout.data().join("env.restored")
}

/// Copies the backup's environment file (`from`) to `to`, readable by the server's user alone (it holds secrets).
fn leave_env(from: &FsPath, to: &FsPath) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    std::io::copy(&mut std::fs::File::open(from)?, &mut out)?;
    Ok(())
}

/// Whether the server's user may write in `folder`.
fn writable(folder: &FsPath) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else { return false };
    // SAFETY: access only reads the path it is given, a valid C string.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// Copies a folder as it is (no links), for a restore.
pub fn copy_plain(from: &FsPath, to: &FsPath) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = std::fs::symlink_metadata(&source)?;
        if kind.is_dir() {
            copy_plain(&source, &target)?;
        } else if kind.is_file() {
            std::fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

/// Puts back what a backup kept at `from` (a file, a folder, or a symbolic link) at `to`, as it was: each file with its
/// time (`copy_timed`), each symbolic link as a link to what it named. What cannot be read fails the whole copy, never
/// left out unsaid; anything else (a socket, say) is no part of a backup.
fn copy_restored(from: &FsPath, to: &FsPath) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(from)?;
    if kind.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
    } else if kind.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_restored(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if kind.is_file() {
        copy_timed(from, to)
    } else {
        Ok(())
    }
}

/// Copies a file with its time (when it was last written), as a backup keeps it: what reads that time reads the same
/// once restored (a signing key's tells when it was made, see `handle_history::Sign`).
fn copy_timed(from: &FsPath, to: &FsPath) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    let modified = std::fs::metadata(from)?.modified()?;
    std::fs::File::open(to)?.set_modified(modified)
}

/// How long ago a moment was, for the command line.
pub fn age(made_at: i64) -> String {
    let minutes = (now() - made_at).max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        m if m < 60 => format!("{m} min ago"),
        m if m < 48 * 60 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / (24 * 60)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    /// A backup made now, waiting while another test's is being made (one at a time).
    async fn made(state: &AppState, folder: &FsPath) -> Backup {
        loop {
            match make(state, folder).await {
                Err(ApiError::Conflict(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
                made => return made.unwrap(),
            }
        }
    }

    #[test]
    fn names_are_dates() {
        assert_eq!(stamp(0), "1970-01-01-000000");
        assert_eq!(stamp(1_794_441_600_000), "2026-11-12-000000");
        assert_eq!(stamp(1_794_452_461_000), "2026-11-12-030101");
        assert!(is_backup_name("2026-11-13-030000"));
        for not in ["2026-11-13-030000.partial", "archive", "2026-11-13", "2026_11_13-030000"] {
            assert!(!is_backup_name(not), "{not}");
        }
    }

    #[test]
    fn a_restore_puts_back_links_as_links_and_fails_on_what_it_cannot_read() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let folder = std::env::temp_dir().join(format!("polybius-restored-{}", std::process::id()));
        let (kept, put_back) = (folder.join("kept"), folder.join("put-back"));
        std::fs::create_dir_all(kept.join("inner")).unwrap();
        std::fs::write(kept.join("inner/key"), "key").unwrap();
        let made = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::open(kept.join("inner/key")).unwrap().set_modified(made).unwrap();
        // A link to a file beside it, and one to nothing there: each comes back naming what it named.
        symlink("inner/key", kept.join("current")).unwrap();
        symlink("/nowhere/at/all", kept.join("gone")).unwrap();
        copy_restored(&kept, &put_back).unwrap();
        assert_eq!(std::fs::read_to_string(put_back.join("inner/key")).unwrap(), "key");
        assert_eq!(std::fs::metadata(put_back.join("inner/key")).unwrap().modified().unwrap(), made);
        assert_eq!(std::fs::read_link(put_back.join("current")).unwrap(), FsPath::new("inner/key"));
        assert_eq!(std::fs::read_to_string(put_back.join("current")).unwrap(), "key");
        assert_eq!(std::fs::read_link(put_back.join("gone")).unwrap(), FsPath::new("/nowhere/at/all"));
        // A folder it cannot read fails the copy, rather than coming back empty.
        let locked = kept.join("inner");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&locked).is_ok();
        let again = copy_restored(&kept, &folder.join("again"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert!(again.is_err());
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_restore_takes_only_its_parts() {
        let root = std::env::temp_dir().join(format!("polybius-restore-test-{}", now()));
        let (data, backup) = (root.join("data"), root.join("backup"));
        let layout = Layout::within(&data);
        let (here, there) = (layout.root().to_owned(), backup.join("polybius/workspaces/main"));
        for dir in [here.join("files"), here.join("fonts"), there.join("files"), there.join("fonts")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(layout.database(), b"now").unwrap();
        std::fs::write(here.join("files/1"), b"now").unwrap();
        std::fs::write(here.join("fonts/1"), b"left").unwrap();
        std::fs::write(backup.join("backup.json"), b"{}").unwrap();
        std::fs::write(there.join("workspace.db"), b"then").unwrap();
        std::fs::write(there.join("files/1"), b"then").unwrap();
        std::fs::write(there.join("fonts/2"), b"uploaded").unwrap();
        let aside = restore(&layout, &backup).await.unwrap();
        assert_eq!(std::fs::read(layout.database()).unwrap(), b"then");
        assert_eq!(std::fs::read(here.join("files/1")).unwrap(), b"then");
        assert_eq!(std::fs::read(aside.join("files/1")).unwrap(), b"now");
        // Anything else in the backup is not brought back, and anything else in the workspace stays where it is.
        assert!(!here.join("fonts/2").exists());
        assert_eq!(std::fs::read(here.join("fonts/1")).unwrap(), b"left");
        // A folder that holds no workspace as a backup keeps one is refused, and nothing changes.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("backup.json"), b"{}").unwrap();
        std::fs::write(other.join("workspace.db"), b"elsewhere").unwrap();
        let refused = restore(&layout, &other).await.unwrap_err().to_string();
        assert!(refused.contains("nothing was restored"), "{refused}");
        assert_eq!(std::fs::read(layout.database()).unwrap(), b"then");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn an_installations_settings_and_keys_keep_their_names_in_a_backup() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("polybius-restore-roots-{}", now()));
        let p = |n: &str| root.join(n);
        let install = crate::layout::program::Install {
            program: p("opt/polybius"),
            config: p("etc/polybius"),
            data: p("var/lib/polybius"),
            cache: p("var/cache/polybius"),
            logs: p("var/log/polybius"),
            run: p("run/polybius"),
            user: None,
        };
        let layout = Layout::with_roots(crate::layout::Roots::of(&install), &install.data, "main", "claude");
        // Its settings and keys go where a backup has always had them, whatever folders hold them.
        assert_eq!(in_backup(&layout, &layout.environment()), PathBuf::from(".polybius/env"));
        assert_eq!(in_backup(&layout, &layout.push_key()), PathBuf::from(".polybius/keys/push.key"));
        assert_eq!(in_backup(&layout, &layout.keys()).as_os_str(), ".polybius/keys");
        assert_eq!(in_backup(&layout, &layout.database()), PathBuf::from("polybius/workspaces/main/workspace.db"));
        let single = Layout::within(p("dev"));
        assert_eq!(in_backup(&single, &single.environment()), PathBuf::from(".polybius/env"));
        assert_eq!(in_backup(&single, &single.push_key()), PathBuf::from(".polybius/keys/push.key"));
        // A backup put back: the keys into the data folder; the settings in place only where they may be written.
        let backup = p("backup");
        let there = backup.join("polybius/workspaces/main");
        std::fs::create_dir_all(&there).unwrap();
        std::fs::create_dir_all(backup.join(".polybius/keys")).unwrap();
        std::fs::write(backup.join("backup.json"), b"{}").unwrap();
        std::fs::write(there.join("workspace.db"), b"then").unwrap();
        std::fs::write(backup.join(".polybius/env"), b"POLYBIUS_TERMINAL=1\n").unwrap();
        std::fs::write(backup.join(".polybius/keys/push.key"), b"key").unwrap();
        for folder in [layout.root(), layout.config()] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(layout.database(), b"now").unwrap();
        std::fs::write(layout.environment(), b"POLYBIUS_TERMINAL=0\n").unwrap();
        std::fs::set_permissions(layout.config(), std::fs::Permissions::from_mode(0o555)).unwrap();
        // (Root writes anywhere: the settings' folder is only read only to anyone else.)
        let read_only = !writable(layout.config());
        restore(&layout, &backup).await.unwrap();
        assert_eq!(std::fs::read(layout.database()).unwrap(), b"then");
        assert_eq!(std::fs::read(install.data.join("keys/push.key")).unwrap(), b"key");
        if read_only {
            assert_eq!(std::fs::read(layout.environment()).unwrap(), b"POLYBIUS_TERMINAL=0\n", "left as it was");
            assert_eq!(std::fs::read(restored_env(&layout)).unwrap(), b"POLYBIUS_TERMINAL=1\n");
            let mode = std::fs::metadata(restored_env(&layout)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::set_permissions(layout.config(), std::fs::Permissions::from_mode(0o755)).unwrap();
        restore(&layout, &backup).await.unwrap();
        assert_eq!(std::fs::read(layout.environment()).unwrap(), b"POLYBIUS_TERMINAL=1\n");
        assert!(!restored_env(&layout).exists(), "in place: nothing left beside the data");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_problem_is_said_only_while_backups_go_where_it_was() {
        let (state, data, _) = crate::agent_tools::tests::workspace("backup-problem").await;
        // Its disk gone: the backup fails, and says why.
        let gone = data.with_extension("unmounted");
        crate::db::set_setting(&state.accounts, "backup_folder", Some(&gone.to_string_lossy())).await.unwrap();
        let gone = folder(&state).await.unwrap().unwrap();
        loop {
            match make(&state, &gone).await {
                Err(ApiError::Conflict(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
                made => break assert!(made.is_err()),
            }
        }
        let problem = overview(&state).await.unwrap().problem.unwrap();
        assert!(problem.contains("is not there"), "{problem}");
        // Another folder chosen: the old one's problem is not said of it.
        let place = data.with_extension("backups");
        std::fs::create_dir_all(&place).unwrap();
        set(&state, Some(&place.to_string_lossy()), None).await.unwrap();
        assert_eq!(overview(&state).await.unwrap().problem, None);
    }

    #[tokio::test]
    async fn the_channels_data_is_backed_up_without_following_links() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (state, data, _) = crate::agent_tools::tests::workspace("backup-data").await;
        let place = data.with_extension("backups");
        std::fs::create_dir_all(&place).unwrap();
        let folder = state.layout.root().join("channels/general/data");
        std::fs::create_dir_all(folder.join("runs")).unwrap();
        std::fs::write(folder.join("runs/loss.log"), b"0.5\n").unwrap();
        std::fs::write(folder.join("model.bin"), vec![1u8; 4096]).unwrap();
        // A build cache (Cargo's `target`, marked as the convention says) is left out; a file merely named so is not
        // enough.
        let cache = folder.join("builds/dev/target");
        std::fs::create_dir_all(cache.join("release")).unwrap();
        std::fs::write(cache.join("CACHEDIR.TAG"), b"Signature: 8a477f597d28d172789f06886806bc55\n# cargo\n").unwrap();
        std::fs::write(cache.join("release/engine"), vec![2u8; 4096]).unwrap();
        std::fs::write(folder.join("builds/dev/notes.md"), b"kept").unwrap();
        std::fs::create_dir_all(folder.join("runs/tagged")).unwrap();
        std::fs::write(folder.join("runs/tagged/CACHEDIR.TAG"), b"not a signature").unwrap();
        std::fs::write(data.join("secret"), b"keys").unwrap();
        std::os::unix::fs::symlink(data.join("secret"), folder.join("runs/secret")).unwrap();
        std::os::unix::fs::symlink(&data, folder.join("everything")).unwrap();
        // What cannot be read is left out, and the backup is made all the same.
        std::fs::write(folder.join("locked"), b"x").unwrap();
        std::fs::set_permissions(folder.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::File::open(folder.join("locked")).is_ok();
        let first = made(&state, &place).await;
        let mirrored = FsPath::new("polybius/workspaces/main/channels/general/data");
        let copy = place.join(&first.name).join(mirrored);
        assert_eq!(std::fs::read(copy.join("runs/loss.log")).unwrap(), b"0.5\n");
        assert_eq!(std::fs::read(copy.join("model.bin")).unwrap().len(), 4096);
        assert!(std::fs::symlink_metadata(copy.join("builds/dev/target")).is_err(), "the build cache is left out");
        assert_eq!(std::fs::read(copy.join("builds/dev/notes.md")).unwrap(), b"kept");
        assert_eq!(std::fs::read(copy.join("runs/tagged/CACHEDIR.TAG")).unwrap(), b"not a signature");
        assert!(std::fs::symlink_metadata(copy.join("runs/secret")).is_err());
        assert!(std::fs::symlink_metadata(copy.join("everything")).is_err());
        assert_eq!(copy.join("locked").exists(), readable);
        // The next backup links what did not change, and copies what did.
        std::fs::write(folder.join("runs/loss.log"), b"0.5\n0.4\n").unwrap();
        let second = made(&state, &place).await;
        let again = place.join(&second.name).join(mirrored);
        let inode = |path: &FsPath| std::fs::metadata(path).unwrap().ino();
        assert_eq!(inode(&copy.join("model.bin")), inode(&again.join("model.bin")));
        assert_eq!(std::fs::read(again.join("runs/loss.log")).unwrap(), b"0.5\n0.4\n");
        // A restore brings the channels' data back with the rest.
        std::fs::remove_dir_all(state.layout.channels()).unwrap();
        restore(&state.layout, &place.join(&second.name)).await.unwrap();
        assert_eq!(std::fs::read(folder.join("model.bin")).unwrap().len(), 4096);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&place);
    }

    #[test]
    fn unchanged_files_are_linked() {
        let root = std::env::temp_dir().join(format!("polybius-backup-test-{}", now()));
        let (data, first, second) = (root.join("data"), root.join("first"), root.join("second"));
        std::fs::create_dir_all(data.join("sub")).unwrap();
        std::fs::write(data.join("sub/kept.txt"), b"same").unwrap();
        std::fs::write(data.join("changed.txt"), b"one").unwrap();
        std::fs::write(data.join("skip.part"), b"x").unwrap();
        let mut copied = Copied::default();
        copy_tree(&data, &first, None, &mut copied).unwrap();
        assert_eq!(copied.new, 7);
        assert!(!first.join("skip.part").exists());
        std::fs::write(data.join("changed.txt"), b"two!").unwrap();
        let mut copied = Copied::default();
        copy_tree(&data, &second, Some(&first), &mut copied).unwrap();
        assert_eq!(copied.new, 4, "only the changed file is copied");
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(first.join("sub/kept.txt")).unwrap().ino(),
            std::fs::metadata(second.join("sub/kept.txt")).unwrap().ino()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A workspace with its program's folder beside its data folder, in a folder of its own: its people and channels as
    /// `agent_tools`' tests have them (#general, #design, #team), each channel's repository a folder with a `HEAD`.
    async fn new_workspace(name: &str) -> (AppState, PathBuf) {
        let root = std::env::temp_dir().join(format!("polybius-backups-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::new(root.join("home"), root.join("data"), "atlas", "claude");
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'claude', 'Claude', 'agent', 1, 2);
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{}', 'channel', 'general', '{u1}', 0), ('{}', 'channel', 'design', '{u1}', 0),
                        ('{}', 'channel', 'team', '{u1}', 0);",
                c(1),
                c(2),
                c(3),
                u1 = crate::ids::u(1),
                u2 = crate::ids::u(2),
            ))
            .await
            .unwrap();
        crate::repos::place_all(&state.db, &state.git).await.unwrap();
        for id in 1..=3 {
            let repo = state.git.path_of(c(id));
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::write(repo.join("HEAD"), format!("ref: refs/heads/dev {id}\n")).unwrap();
        }
        (state, root)
    }

    #[tokio::test]
    async fn a_backup_mirrors_the_program_s_folder_and_the_data_folder() {
        let (state, root) = new_workspace("mirror").await;
        let layout = state.layout.clone();
        let w = layout.root().to_owned();
        std::fs::create_dir_all(w.join(format!("channels/{}/data/runs", crate::layout::channel_folder(c(1))))).unwrap();
        std::fs::write(w.join(format!("channels/{}/data/runs/loss.log", crate::layout::channel_folder(c(1)))), b"0.5").unwrap();
        // A build cache in the data folder, marked as Cargo marks its `target`.
        let cache = w.join(format!("channels/{}/data/builds/dev/target", crate::layout::channel_folder(c(1))));
        std::fs::create_dir_all(cache.join("debug")).unwrap();
        std::fs::write(cache.join("CACHEDIR.TAG"), b"Signature: 8a477f597d28d172789f06886806bc55").unwrap();
        std::fs::write(cache.join("debug/engine"), b"binary").unwrap();
        std::fs::create_dir_all(w.join(format!("channels/{}/copies/claude", crate::layout::channel_folder(c(1))))).unwrap();
        std::fs::write(w.join(format!("channels/{}/copies/claude/work.rs", crate::layout::channel_folder(c(1)))), b"wip").unwrap();
        std::fs::write(layout.instructions(), b"# Rules").unwrap();
        std::fs::write(layout.environment(), b"POLYBIUS_TERMINAL=1\n").unwrap();
        let home = layout.agent_home();
        for folder in [".claude", ".cache", "tmp/wt/target"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::fs::write(home.join(".claude/CLAUDE.md"), b"memory").unwrap();
        std::fs::write(home.join(".cache/big"), b"cache").unwrap();
        std::fs::write(home.join("tmp/wt/target/build"), b"build").unwrap();
        std::fs::write(home.join("tmp/notes.md"), b"notes").unwrap();
        std::fs::create_dir_all(layout.agent_session()).unwrap();
        std::fs::write(layout.agent_session().join("transcript"), b"chat").unwrap();
        // An earlier backup, beside: what did not change is linked to it.
        let chosen = root.join("backups/polybius");
        let place = chosen.clone();
        let earlier = place.join("2026-11-01-000000");
        let earlier_log = earlier.join("polybius/workspaces/atlas").join(format!("channels/{}/data/runs/loss.log", crate::layout::channel_folder(c(1))));
        std::fs::create_dir_all(earlier_log.parent().unwrap()).unwrap();
        std::fs::write(earlier.join("backup.json"), br#"{"made_at":0,"version":"0","size":0}"#).unwrap();
        let log = w.join(format!("channels/{}/data/runs/loss.log", crate::layout::channel_folder(c(1))));
        std::fs::copy(&log, &earlier_log).unwrap();
        let modified = std::fs::metadata(&log).unwrap().modified().unwrap();
        std::fs::File::open(&earlier_log).unwrap().set_modified(modified).unwrap();
        crate::db::set_setting(&state.accounts, "backup_folder", Some(&chosen.to_string_lossy())).await.unwrap();
        assert_eq!(folder(&state).await.unwrap(), Some(chosen.clone()));
        let made = made(&state, &place).await;
        let backup = place.join(&made.name);
        let ws = backup.join("polybius/workspaces/atlas");
        for present in [
            backup.join(".polybius/env"),
            backup.join(".polybius/keys/push.key"),
            backup.join("polybius/layout.json"),
            ws.join("workspace.db"),
            ws.join("AGENTS.md"),
            ws.join(format!("channels/{}/repository.git/HEAD", crate::layout::channel_folder(c(1)))),
            ws.join(format!("channels/{}/repository.git/HEAD", crate::layout::channel_folder(c(3)))),
            ws.join(format!("channels/{}/data/runs/loss.log", crate::layout::channel_folder(c(1)))),
            ws.join("agents/claude/home/.claude/CLAUDE.md"),
            ws.join("agents/claude/home/tmp/notes.md"),
        ] {
            assert!(present.is_file(), "{} is in the backup", present.display());
        }
        for absent in [
            ws.join(format!("channels/{}/copies", crate::layout::channel_folder(c(1)))),
            ws.join("agents/claude/home/.cache"),
            ws.join("agents/claude/home/tmp/wt/target"),
            ws.join(format!("channels/{}/data/builds/dev/target", crate::layout::channel_folder(c(1)))),
            ws.join("agents/claude/session"),
        ] {
            assert!(std::fs::symlink_metadata(&absent).is_err(), "{} is not in the backup", absent.display());
        }
        use std::os::unix::fs::MetadataExt;
        let inode = |path: &FsPath| std::fs::metadata(path).unwrap().ino();
        assert_eq!(
            inode(&ws.join(format!("channels/{}/data/runs/loss.log", crate::layout::channel_folder(c(1))))),
            inode(&earlier_log),
            "linked to the earlier backup's"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_backup_restores_into_another_installation_s_folders() {
        // A backup of one installation: two channels' repositories, a data folder, a signing key…
        let (from, from_root) = new_workspace("restore-from").await;
        for id in [1, 2] {
            std::fs::write(from.git.path_of(c(id)).join("HEAD"), format!("backed up {id}")).unwrap();
        }
        std::fs::remove_dir_all(from.git.path_of(c(3))).unwrap();
        let w = from.layout.root().to_owned();
        std::fs::create_dir_all(w.join(format!("channels/{}/data", crate::layout::channel_folder(c(1))))).unwrap();
        std::fs::write(w.join(format!("channels/{}/data/model.bin", crate::layout::channel_folder(c(1)))), b"weights").unwrap();
        std::fs::create_dir_all(from.layout.signing_keys()).unwrap();
        std::fs::write(from.layout.signing_keys().join("1"), b"key").unwrap();
        // (Made long ago: its time tells when, and comes back with it.)
        let made_at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::open(from.layout.signing_keys().join("1")).unwrap().set_modified(made_at).unwrap();
        let place = from_root.join("backups/polybius");
        std::fs::create_dir_all(&place).unwrap();
        let backup = made(&from, &place).await;
        let push = std::fs::read(from.layout.push_key()).unwrap();
        drop(from);
        // …restored into another's: each repository in its channel's folder, the keys in the program's.
        let (state, root) = new_workspace("restore-into").await;
        let layout = state.layout.clone();
        let w = layout.root().to_owned();
        std::fs::create_dir_all(w.join(format!("channels/{}/copies/claude", crate::layout::channel_folder(c(1))))).unwrap();
        std::fs::write(w.join(format!("channels/{}/copies/claude/work.rs", crate::layout::channel_folder(c(1)))), b"wip").unwrap();
        assert_ne!(std::fs::read(layout.push_key()).unwrap(), push);
        drop(state);
        let aside = restore(&layout, &place.join(&backup.name)).await.unwrap();
        assert_eq!(std::fs::read(w.join(format!("channels/{}/repository.git/HEAD", crate::layout::channel_folder(c(1))))).unwrap(), b"backed up 1");
        assert_eq!(std::fs::read(w.join(format!("channels/{}/repository.git/HEAD", crate::layout::channel_folder(c(2))))).unwrap(), b"backed up 2");
        assert!(!w.join(format!("channels/{}/repository.git", crate::layout::channel_folder(c(3)))).exists(), "not in the backup: set aside");
        assert!(aside.join(format!("channels/{}/repository.git/HEAD", crate::layout::channel_folder(c(3)))).is_file());
        assert_eq!(std::fs::read(w.join(format!("channels/{}/data/model.bin", crate::layout::channel_folder(c(1))))).unwrap(), b"weights");
        assert_eq!(std::fs::read(layout.push_key()).unwrap(), push);
        assert_eq!(std::fs::read(layout.signing_keys().join("1")).unwrap(), b"key");
        assert_eq!(std::fs::metadata(layout.signing_keys().join("1")).unwrap().modified().unwrap(), made_at);
        assert_eq!(std::fs::read(w.join(format!("channels/{}/copies/claude/work.rs", crate::layout::channel_folder(c(1))))).unwrap(), b"wip", "the copies stay");
        assert!(layout.database().is_file() && layout.accounts().is_file());
        // The workspace opens again on what came back.
        let state = crate::open_workspace(layout).await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&from_root);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_backups_a_rollback_set_aside_are_never_rotated_nor_counted() {
        let place = std::env::temp_dir().join(format!("polybius-rotate-set-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        let backup = |name: &str, kept: Option<&str>| {
            std::fs::create_dir_all(place.join(name)).unwrap();
            if let Some(why) = kept {
                std::fs::write(place.join(name).join(KEPT), format!(r#"{{"why":"{why}"}}"#)).unwrap();
            }
        };
        let left = || {
            let mut left: Vec<String> =
                std::fs::read_dir(&place).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            left.sort();
            left
        };
        backup("2026-11-01-000000", Some("set_aside"));
        backup("2026-11-02-000000", Some("update"));
        backup("2026-11-03-000000", Some("set_aside"));
        backup("2026-11-04-000000", None);
        backup("2026-11-05-000000", Some("set_aside"));
        backup("2026-11-06-000000", None);
        backup("2026-11-07-000000", None);
        rotate(&place, 2);
        // The newest two in the rotation (the set aside ones not counted in it, so they push none out), the update's,
        // and every one set aside, however old.
        assert_eq!(
            left(),
            ["2026-11-01-000000", "2026-11-02-000000", "2026-11-03-000000", "2026-11-05-000000", "2026-11-06-000000", "2026-11-07-000000"]
        );
        // More set aside, and more of the others: the set aside all stay, the others rotate as before.
        backup("2026-11-08-000000", Some("set_aside"));
        backup("2026-11-09-000000", None);
        rotate(&place, 2);
        assert_eq!(
            left(),
            ["2026-11-01-000000", "2026-11-02-000000", "2026-11-03-000000", "2026-11-05-000000", "2026-11-07-000000", "2026-11-08-000000", "2026-11-09-000000"]
        );
        // Even keeping none, nothing set aside goes.
        rotate(&place, 0);
        assert_eq!(left(), ["2026-11-01-000000", "2026-11-02-000000", "2026-11-03-000000", "2026-11-05-000000", "2026-11-08-000000"]);
        let _ = std::fs::remove_dir_all(&place);
    }

    #[tokio::test]
    async fn a_backup_is_named_only_once_all_it_holds_is_on_the_disk() {
        let (state, root) = new_workspace("synced").await;
        let place = root.join("copies");
        std::fs::create_dir_all(&place).unwrap();
        let made = Made { scope: Scope::Records, kept: Some(Kept::Update), held: None, keep: 0 };
        // What it copied cannot be written to the disk: it is no backup, and nothing of it is left.
        crate::rollback::tests::fail(&place, "20", Some(""));
        assert!(make_as(&state, &place, &made).await.is_err());
        crate::rollback::tests::fail(&place, "", None);
        assert_eq!(std::fs::read_dir(&place).unwrap().count(), 0);
        let backup = make_as(&state, &place, &made).await.unwrap();
        assert!(place.join(&backup.name).join("backup.json").is_file());
        assert!(crate::rollback::sync_fs(&root.join("nowhere")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_backup_of_the_records_holds_them_alone_is_kept_and_restores_only_them() {
        let (state, root) = new_workspace("records").await;
        let layout = state.layout.clone();
        std::fs::write(layout.files().join("1"), b"attachment").unwrap();
        let place = root.join("copies");
        std::fs::create_dir_all(&place).unwrap();
        // Two backups of earlier ways, one kept for an update's rollback.
        for (name, kept) in [("2026-11-01-000000", true), ("2026-11-02-000000", false)] {
            std::fs::create_dir_all(place.join(name)).unwrap();
            if kept {
                std::fs::write(place.join(name).join(KEPT), br#"{"why":"update"}"#).unwrap();
            }
        }
        // (None kept in the rotation: only those kept out of it stay.)
        let made = Made { scope: Scope::Records, kept: Some(Kept::SetAside), held: None, keep: 0 };
        let backup = make_as(&state, &place, &made).await.unwrap();
        let at = place.join(&backup.name);
        let ws = at.join("polybius/workspaces/atlas");
        for present in [ws.join("workspace.db"), ws.join("files/1"), at.join("polybius/accounts.db"), at.join(FOLDERS)] {
            assert!(present.is_file(), "{} is in it", present.display());
        }
        for absent in [ws.join(format!("channels/{}", crate::layout::channel_folder(c(1)))), at.join(".polybius")] {
            assert!(std::fs::symlink_metadata(&absent).is_err(), "{} is not in it", absent.display());
        }
        assert_eq!(about_of(&at).map(|(_, scope)| scope), Some(Scope::Records));
        assert_eq!(kept_for(&at), Some(Kept::SetAside));
        let folders: Folders = serde_json::from_slice(&std::fs::read(at.join(FOLDERS)).unwrap()).unwrap();
        assert_eq!(folders.workspaces, ["atlas"]);
        let channels = &folders.of["atlas"].channels;
        assert!(channels.contains(&crate::layout::channel_folder(c(1))), "{channels:?}");
        // Kept, what a rollback set aside, as the update's is: only the other one went.
        assert!(place.join("2026-11-01-000000").is_dir());
        assert!(!place.join("2026-11-02-000000").exists());
        // Once a later update has made its own, the update's goes into the rotation.
        let_go_of_updates(&place, &at);
        assert_eq!(kept_for(&place.join("2026-11-01-000000")), None);
        // A restore of it puts back the records, and leaves the repositories as they are.
        let repo = state.git.path_of(c(1));
        std::fs::write(repo.join("HEAD"), "a commit since").unwrap();
        std::fs::write(layout.files().join("1"), b"changed").unwrap();
        drop(state);
        restore(&layout, &at).await.unwrap();
        assert_eq!(std::fs::read(layout.files().join("1")).unwrap(), b"attachment");
        assert_eq!(std::fs::read_to_string(repo.join("HEAD")).unwrap(), "a commit since");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The folder chosen for backups is Polybius's own: empty, or holding only its backups.
    #[tokio::test]
    async fn backups_go_only_into_a_folder_of_polybius_s_own() {
        let (state, root) = new_workspace("own-folder").await;
        let shared = root.join("backup");
        std::fs::create_dir_all(shared.join("lost+found")).unwrap();
        assert!(set(&state, Some(&shared.to_string_lossy()), None).await.is_err());
        let own = shared.join("polybius");
        assert_eq!(set(&state, Some(&own.to_string_lossy()), None).await.unwrap(), Some(own.clone()));
        std::fs::create_dir_all(own.join("2026-11-01-000000")).unwrap();
        std::fs::create_dir_all(own.join("2026-11-02-000000.partial")).unwrap();
        assert_eq!(set(&state, Some(&own.to_string_lossy()), None).await.unwrap(), Some(own.clone()));
        std::fs::write(own.join("notes.txt"), b"mine").unwrap();
        assert!(set(&state, Some(&own.to_string_lossy()), None).await.is_err());
    }
}
