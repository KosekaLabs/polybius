//! Backups of the whole workspace: its database, the channels' repositories (with their drafts and icons beside them),
//! the channels' data folders, the attachments, the profile pictures, the workspace's instructions and their history,
//! the agent's home (its memory, without its caches), Polybius's keys and its environment file, copied into a folder of
//! their own, named by the moment it was made (in UTC), in the backups' place. Polybius makes one a day by itself once a
//! place is set (by `POLYBIUS_BACKUPS`, set at installation, or by an admin in the settings), and one whenever it is
//! asked (the settings, or `polybius backup`); it keeps the last few, fourteen unless told otherwise.
//!
//! In the new layout (see `layout`), the folder chosen (`/var/backups`, say) holds them in `polybius-backup/`, each a
//! mirror of the program's folder and the data folder: `.polybius/` (its `env` and `keys/`) and `polybius/` (its
//! `layout.json` and `workspaces/<ws>/`, as there, without the agent's copies, build caches or sessions). In the legacy
//! layout the folder chosen holds them itself, each laid out as the data folder is. A restore reads either, into either
//! layout. In either, a build cache in a channel's data folder or the agent's home is left out: any folder that says
//! it is one with a `CACHEDIR.TAG` (the cache directories' convention, which Cargo follows in every `target`).
//!
//! Each backup is whole, yet costs only what changed: a file the last backup has, unchanged, is linked to it rather
//! than copied (git's objects and the attachments never change, and a data folder's large files seldom do), under its
//! name in the last backup or the name a backup of the legacy layout gave it, so the first backup after the move to the
//! new layout costs no more. The database is copied while it is held, so the copy is one moment of it; each repository
//! is copied under its lock. A data folder and the agent's home, which the agent writes in, are read without ever
//! following a link, and what in them cannot be read is left out (said in the log) rather than fail the backup. A backup
//! is written as `{name}.partial` and renamed once complete, so a half-made one is never taken for a backup.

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

/// The folder that holds Polybius's backups in the folder chosen for them, in the new layout.
pub const MIRROR: &str = "polybius-backup";

/// Where backups go (see `folder_in`).
pub async fn folder(state: &AppState) -> ApiResult<Option<PathBuf>> {
    folder_in(&state.accounts, &state.layout).await
}

/// Where backups go, from the database alone (for a restore, the server stopped): in the folder chosen for them (see
/// `chosen_in`), the folder itself in the legacy layout, its `polybius-backup/` in the new one.
pub async fn folder_in(db: &crate::db::Db, layout: &Layout) -> ApiResult<Option<PathBuf>> {
    Ok(chosen_in(db).await?.map(|chosen| within(layout, &chosen)))
}

/// Where the backups are in the folder chosen for them (see `folder_in`).
pub fn within(layout: &Layout, chosen: &FsPath) -> PathBuf {
    if layout.is_v2() { chosen.join(MIRROR) } else { chosen.to_owned() }
}

/// The folder chosen for backups: the setting an admin chose (empty: none), else `POLYBIUS_BACKUPS`, else none.
pub async fn chosen_in(db: &crate::db::Db) -> ApiResult<Option<PathBuf>> {
    let chosen = match setting(db, "backup_folder").await? {
        Some(chosen) => chosen,
        None => std::env::var("POLYBIUS_BACKUPS").unwrap_or_default(),
    };
    Ok(Some(chosen.trim().to_owned()).filter(|f| !f.is_empty()).map(PathBuf::from))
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

/// Where a part of the workspace (`path`) goes in a backup: its path from the legacy data folder; in the new layout, a
/// mirror of the program's folder (`.polybius/…`) and of the data folder (`polybius/…`).
fn in_backup(layout: &Layout, path: &FsPath) -> PathBuf {
    match layout.home() {
        Some(home) if path.starts_with(home) => FsPath::new(".polybius").join(path.strip_prefix(home).unwrap_or(path)),
        Some(_) => FsPath::new("polybius").join(path.strip_prefix(layout.data()).unwrap_or(path)),
        None => path.strip_prefix(layout.data()).unwrap_or(path).to_owned(),
    }
}

/// Where the last backup (if any) has a part (`placed`: its name in this backup), if it has it: by the same name, else
/// by the name a backup of the legacy layout gave it (`legacy`).
fn in_last(last: Option<&FsPath>, placed: &FsPath, legacy: Option<&FsPath>) -> Option<PathBuf> {
    let last = last?;
    std::iter::once(placed).chain(legacy).map(|name| last.join(name)).find(|path| std::fs::symlink_metadata(path).is_ok())
}

/// Makes a backup of the workspace in `folder`, and lets the oldest go beyond what is kept.
pub async fn make(state: &AppState, folder: &FsPath) -> ApiResult<Backup> {
    let Ok(_running) = RUNNING.try_lock() else { return Err(ApiError::Conflict("A backup is being made already.".into())) };
    let made = make_now(state, folder).await;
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

/// Makes the backup; what it wrote goes if it fails.
async fn make_now(state: &AppState, folder: &FsPath) -> ApiResult<Backup> {
    let mut started = None;
    let made = copy_workspace(state, folder, &mut started).await;
    if made.is_err()
        && let Some(target) = started
    {
        let _ = tokio::fs::remove_dir_all(target).await;
    }
    made
}

/// Copies the workspace into a new backup in `folder` (`started` says where, once it is made).
async fn copy_workspace(state: &AppState, folder: &FsPath, started: &mut Option<PathBuf>) -> ApiResult<Backup> {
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
    let last = list(folder).first().map(|b| folder.join(&b.name));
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
    {
        let conn = state.accounts.conn().await;
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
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
    if state.layout.is_v2() {
        workspaces.extend(state.install.all().into_iter().filter(|w| w.workspace.id != state.workspace.id));
    }
    for (n, workspace) in workspaces.iter().enumerate() {
        let part = copy_parts(workspace, &target, last.clone(), n == 0).await?;
        copied.size += part.size;
        copied.new += part.new;
    }

    let about = About { made_at, version: env!("CARGO_PKG_VERSION").to_owned(), size: copied.size };
    let written = serde_json::to_vec_pretty(&about).map_err(|_| ApiError::Internal)?;
    tokio::fs::write(target.join("backup.json"), written).await.map_err(|e| failed(words("finish"), e))?;
    let finished = folder.join(&name);
    tokio::fs::rename(&target, &finished).await.map_err(|e| failed(words("finish"), e))?;
    tracing::info!(
        "Backed up the workspace in {} ({} MB, {} MB of it new).",
        finished.display(),
        copied.size / 1_000_000,
        copied.new / 1_000_000
    );
    // The oldest go, beyond what is kept.
    let keep = usize::try_from(keep(state).await.unwrap_or(KEEP)).unwrap_or(14);
    for old in list(folder).into_iter().skip(keep) {
        if let Err(e) = tokio::fs::remove_dir_all(folder.join(&old.name)).await {
            tracing::warn!("The old backup {} could not be removed: {e}", old.name);
        }
    }
    Ok(Backup { name, made_at, size: copied.size })
}

/// Copies one workspace's parts into the backup being made in `target` (the last backup, if any, in `last`): its
/// database, its repositories, its files, its channels' data folders, its agent's home; and with `installation`, the
/// installation's own (its keys, its environment file, the people's pictures, the layout's record).
async fn copy_parts(state: &AppState, target: &FsPath, last: Option<PathBuf>, installation: bool) -> ApiResult<Copied> {
    let failed = |what: polybius_protocol::words::Words, e: std::io::Error| {
        tracing::error!("A backup could not {what}: {e}");
        ApiError::BadRequest(words("The backup could not {what}: {e}.").with("what", what).with("e", e.to_string()))
    };
    let target = target.to_owned();
    let mut copied = Copied::default();
    let layout = state.layout.clone();

    // The database, held while it is copied (with its write-ahead log), so the copy is one moment of it.
    {
        let conn = state.db.conn().await;
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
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
    // Each repository under its lock (nothing commits to it meanwhile); those set aside as they are.
    let hosted = state.git.repositories().into_iter().map(|(id, path)| (Some(id), path));
    let removed = Some(state.git.removed()).filter(|r| r.is_dir()).map(|r| (None, r));
    for (id, from) in hosted.chain(removed) {
        let lock = id.map(|id| state.git.push_lock(id));
        let _held = match &lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        let placed = in_backup(&layout, &from);
        let legacy = PathBuf::from("repositories").join(id.map_or_else(|| ".removed".to_owned(), |id| format!("{id}.git")));
        let to = target.join(&placed);
        let last = in_last(last.as_deref(), &placed, Some(legacy.as_path())).filter(|l| l.is_dir());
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
    // The files no one changes in place (attachments, pictures, the folders brought in, the instructions' history), the
    // channels' data folders, the keys, the files of their own, and the agent's home.
    let (target_folder, last_folder) = (target.clone(), last.clone());
    let rest = tokio::task::spawn_blocking(move || {
        let mut copied = Copied::default();
        let last = last_folder.as_deref();
        let legacy_name = |path: &FsPath| path.strip_prefix(layout.root()).ok().map(FsPath::to_owned);
        let mut shared = vec![layout.files(), layout.avatars(), layout.folders(), layout.instructions_history()];
        if installation && layout.people_avatars() != layout.avatars() {
            shared.push(layout.people_avatars());
        }
        for from in shared {
            if from.is_dir() {
                let placed = in_backup(&layout, &from);
                let last = in_last(last, &placed, legacy_name(&from).as_deref()).filter(|l| l.is_dir());
                copy_tree(&from, &target_folder.join(&placed), last.as_deref(), &mut copied)?;
            }
        }
        // Each channel's data folder (`channels/<channel>/data` in the workspace's folder), never through a link.
        let channels = layout.channels();
        for entry in std::fs::read_dir(&channels).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let source = channels.join(entry.file_name()).join(crate::channel_data::DATA);
            let Ok(from) = crate::channel_data::open_folder(&source, &[]) else { continue };
            let placed = in_backup(&layout, &source);
            let legacy = FsPath::new(crate::channel_data::CHANNELS).join(entry.file_name()).join(crate::channel_data::DATA);
            let last = in_last(last, &placed, Some(legacy.as_path())).filter(|l| l.is_dir());
            copy_data(&from, &target_folder.join(&placed), last.as_deref(), &mut copied, 0, &|_| false)?;
        }
        // Polybius's keys (the push key, the commits' signing keys), as they are: private.
        let keys = layout.keys();
        if installation && keys.is_dir() {
            let placed = in_backup(&layout, &keys);
            let last = in_last(last, &placed, Some(FsPath::new("keys"))).filter(|l| l.is_dir());
            copy_tree(&keys, &target_folder.join(&placed), last.as_deref(), &mut copied)?;
        }
        let files = [
            (layout.push_key(), "push.key"),
            (layout.environment(), "env"),
            (layout.instructions(), crate::work::INSTRUCTIONS),
            (layout.data().join(crate::layout::RECORD), crate::layout::RECORD),
        ];
        for (from, legacy) in files {
            // (The installation's own once, with the first workspace; each workspace's instructions with it.)
            if from.starts_with(&keys) || (!installation && legacy != crate::work::INSTRUCTIONS) {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&from)
                && meta.is_file()
            {
                let placed = in_backup(&layout, &from);
                let to = target_folder.join(&placed);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let last = in_last(last, &placed, Some(FsPath::new(legacy)));
                copy_file(&from, &to, last.as_deref(), &meta, &mut copied)?;
            }
        }
        // Each agent's home (its memory, its own files), never through a link, without its caches: the first agent's,
        // then each other's (in `agents/`).
        for (n, home) in agent_homes(&layout).into_iter().enumerate() {
            let Ok(from) = crate::channel_data::open_folder(&home, &[]) else { continue };
            let placed = in_backup(&layout, &home);
            let legacy = (n == 0).then_some(FsPath::new("agent/home"));
            let last = in_last(last, &placed, legacy).filter(|l| l.is_dir());
            copy_data(&from, &target_folder.join(&placed), last.as_deref(), &mut copied, 0, &left_out_of_home)?;
        }
        Ok::<_, std::io::Error>(copied)
    })
    .await
    .map_err(|_| ApiError::Internal)?
    .map_err(|e| failed(words("copy the files"), e))?;
    copied.size += rest.size;
    copied.new += rest.new;
    Ok(copied)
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

/// A place for backups, checked: absolute, outside the workspace's own folder, and one Polybius can write in (with its
/// `polybius-backup/` made in it, in the new layout).
async fn check_folder(state: &AppState, raw: &str) -> ApiResult<PathBuf> {
    use std::path::Component;
    let folder = PathBuf::from(raw.trim());
    if !folder.is_absolute() || folder.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(ApiError::BadRequest("Give the backups' folder as a full path (/var/backups/polybius, say).".into()));
    }
    // Where it would be, checked before anything is made: its nearest folder that exists, resolved, and the rest.
    let mut existing = folder.as_path();
    let mut rest = Vec::new();
    while !existing.exists() {
        let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else { break };
        rest.push(name.to_owned());
        existing = parent;
    }
    let mut resolved =
        tokio::fs::canonicalize(existing).await.map_err(|_| ApiError::BadRequest("This folder cannot be used.".into()))?;
    resolved.extend(rest.iter().rev());
    if state.layout.overlaps(&resolved) {
        return Err(ApiError::BadRequest("Backups go outside the workspace's own folder.".into()));
    }
    // (Nor where the web client is served from: a backup holds the workspace's secrets.)
    let web = std::fs::canonicalize(state.layout.web()).unwrap_or_else(|_| state.layout.web());
    if resolved.starts_with(&web) || web.starts_with(&resolved) {
        return Err(ApiError::BadRequest("Backups cannot go where the web client is served from.".into()));
    }
    let made = !resolved.exists();
    tokio::fs::create_dir_all(&resolved)
        .await
        .map_err(|e| ApiError::BadRequest(format!("{} cannot be made: {e}.", resolved.display()).into()))?;
    if made {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&resolved, std::fs::Permissions::from_mode(0o700)).await;
    }
    let folder = resolved;
    let backups = within(&state.layout, &folder);
    if !backups.exists() {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::create_dir_all(&backups)
            .await
            .map_err(|e| ApiError::BadRequest(format!("{} cannot be made: {e}.", backups.display()).into()))?;
        let _ = tokio::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o700)).await;
    }
    let probe = backups.join(".polybius-probe");
    tokio::fs::write(&probe, b"")
        .await
        .map_err(|e| ApiError::BadRequest(format!("Polybius cannot write in {}: {e}.", folder.display()).into()))?;
    let _ = tokio::fs::remove_file(&probe).await;
    Ok(folder)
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
    // (The folder as chosen: the new layout's backups are in its `polybius-backup/`.)
    let chosen = chosen_in(&state.accounts).await?;
    Ok(Backups {
        folder: chosen.map(|f| f.to_string_lossy().into_owned()),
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
            let folder = check_folder(state, raw).await?;
            set_setting(&state.accounts, "backup_folder", Some(&folder.to_string_lossy())).await?;
        }
        // (Chosen in the new layout: the folder holding `polybius-backup/`, nothing to settle.)
        if state.layout.is_v2() {
            set_setting(&state.accounts, crate::layout::migrate::BACKUPS_SETTLED, Some("2")).await?;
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

/// How a backup is laid out: as the legacy data folder (its parts at its top), or as the new layout's mirror (the
/// workspace's in `polybius/workspaces/<ws>`, the program's in `.polybius`).
struct Source {
    /// Where the workspace's own parts are in it.
    workspace: PathBuf,
    /// Where the program's parts (its keys, its environment file) are in it.
    program: PathBuf,
    /// Whether it is the new layout's mirror.
    mirror: bool,
}

impl Source {
    /// The backup at `backup`, for the workspace laid out as `layout`: in a mirror of the new layout, its workspace's
    /// folder by its name when the backup has it (a backup of several workspaces), else the first there.
    fn of(backup: &FsPath, layout: &Layout) -> Source {
        let workspaces = backup.join("polybius").join("workspaces");
        let named = match layout {
            Layout::V2 { workspace, .. } => Some(workspaces.join(workspace)).filter(|w| w.is_dir()),
            Layout::Legacy { .. } => None,
        };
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
        });
        match workspace {
            Some(workspace) => Source { workspace, program: backup.join(".polybius"), mirror: true },
            None => Source { workspace: backup.to_owned(), program: backup.to_owned(), mirror: false },
        }
    }

    fn database(&self) -> PathBuf {
        self.workspace.join(if self.mirror { "workspace.db" } else { "polybius.db" })
    }

    /// The installation's accounts in it (none in a backup made before them): beside the workspaces in a mirror of the
    /// new layout, beside the database in the legacy one.
    fn accounts(&self) -> PathBuf {
        match (self.mirror, self.workspace.parent().and_then(FsPath::parent)) {
            (true, Some(data)) => data.join(crate::accounts::FILE),
            _ => self.workspace.join(crate::accounts::FILE),
        }
    }

    fn database_log(&self) -> PathBuf {
        self.workspace.join(if self.mirror { "workspace.db-wal" } else { "polybius.db-wal" })
    }

    /// The first agent's home in it (`first`: its folder's name in the new layout, if known): `agents/<first>/home`
    /// (else the one agent's there), or the legacy `agent/home`.
    fn agent_home(&self, first: Option<&str>) -> PathBuf {
        if !self.mirror {
            return self.workspace.join("agent").join("home");
        }
        let agents = self.workspace.join("agents");
        if let Some(first) = first.filter(|f| agents.join(f).is_dir()) {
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

    /// The repositories in it, each with how it names its channel: by its number (`repositories/<id>.git`, legacy) or by
    /// its channel's folder (`channels/<folder>/repository.git`, mirror); and the folder of those set aside.
    fn repositories(&self) -> (Vec<(Named, PathBuf)>, PathBuf) {
        let listed = |folder: PathBuf| -> Vec<(String, PathBuf)> {
            let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect();
            found.sort();
            found
        };
        if self.mirror {
            let found = listed(self.workspace.join(crate::channel_data::CHANNELS))
                .into_iter()
                .map(|(folder, path)| (Named::Folder(folder), path.join("repository.git")))
                .filter(|(_, path)| path.is_dir())
                .collect();
            (found, self.workspace.join(".removed"))
        } else {
            let found = listed(self.workspace.join("repositories"))
                .into_iter()
                .filter_map(|(name, path)| Some((Named::Id(name.strip_suffix(".git")?.parse().ok()?), path)))
                .collect();
            (found, self.workspace.join("repositories").join(".removed"))
        }
    }

    /// The channels' data folders in it, each by its channel's folder.
    fn data_folders(&self) -> Vec<(String, PathBuf)> {
        let channels = self.workspace.join(crate::channel_data::CHANNELS);
        let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(channels)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().join(crate::channel_data::DATA)))
            .filter(|(_, path)| path.is_dir())
            .collect();
        found.sort();
        found
    }
}

/// How a backup names a repository's channel.
enum Named {
    /// By its number (a backup of the legacy layout).
    Id(polybius_protocol::Id),
    /// By its channel's folder (`channel_data::channel_folder`'s name: its slug, else its number).
    Folder(String),
}

/// The channels a database names, each with its folder's name (see `layout::channel_folder_name`), read from a copy
/// being restored (its write-ahead log brought in, then let go of: only the copy changes).
async fn channel_folders(database: &FsPath) -> std::io::Result<Vec<(polybius_protocol::Id, String)>> {
    let opened = crate::db::Db::open(&database.to_string_lossy()).await.map_err(|e| std::io::Error::other(e.to_string()))?;
    let read = async {
        let conn = opened.conn().await;
        let mut found = Vec::new();
        let mut rows = conn.query("SELECT id, name FROM channels WHERE kind = 'channel'", ()).await?;
        while let Some(row) = rows.next().await? {
            let (id, slug): (polybius_protocol::Id, String) = (row.get(0)?, row.get(1)?);
            found.push((id, crate::layout::channel_folder_name(id, &slug)));
        }
        drop(rows);
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
        Ok::<_, ApiError>(found)
    };
    let found = read.await.map_err(|e| std::io::Error::other(e.to_string()));
    drop(opened);
    let mut index = database.as_os_str().to_owned();
    index.push("-shm");
    let _ = std::fs::remove_file(PathBuf::from(index));
    found
}

/// Puts a backup back in place of the workspace's data (`polybius restore`, the server stopped), whichever layout the
/// backup and the workspace have: the database, the repositories, the channels' data folders, the attachments, the
/// pictures, the old project folders, the instructions and their history, the agent's home, the keys and the
/// environment file (anything else in a backup is left out: an older backup's `fonts/`, from when a workspace could
/// upload its own; and anything else in the workspace stays as it is, the agent's copies and sessions with it). What
/// the backup has is first copied whole beside what it replaces (`.restoring-{moment}/` in the workspace's folder, and
/// in the program's for its parts; never linked: the database changes in place), and only then swapped in, by renames:
/// what is there now goes to `.before-restore-{moment}/` beside. Anything failing puts the workspace back as it was.
/// Answers where the old data went (the workspace's folder's).
///
/// A repository's channel is named by its number in a backup of the legacy layout and by its folder in the new one's:
/// going from one to the other, the backup's database says which is which (a repository of no channel is set aside).
pub async fn restore(layout: &Layout, backup: &FsPath) -> std::io::Result<PathBuf> {
    if !backup.join("backup.json").is_file() {
        return Err(std::io::Error::other(format!("{} is not a backup of Polybius.", backup.display())));
    }
    let source = Source::of(backup, layout);
    if !source.database().is_file() {
        return Err(std::io::Error::other(format!("{} has no database: nothing was restored.", backup.display())));
    }
    let moment = stamp(now());
    let beside = |path: &FsPath, what: &str| -> PathBuf {
        let base = layout.base_of(path);
        base.join(format!(".{what}-{moment}")).join(path.strip_prefix(base).unwrap_or(path))
    };
    let staged = |path: &FsPath| beside(path, "restoring");
    let aside = |path: &FsPath| beside(path, "before-restore");
    let undo_staging = || {
        for base in [Some(layout.root()), layout.home()].into_iter().flatten() {
            let _ = std::fs::remove_dir_all(base.join(format!(".restoring-{moment}")));
        }
    };
    // (The first agent's home: in the new layout, the folder its layout names.)
    let first_name = match layout {
        Layout::V2 { agent, .. } => Some(agent.as_str()),
        Layout::Legacy { .. } => None,
    };
    let first_home = source.agent_home(first_name);
    // What comes in, each from the backup to its place (none from the backup: only what is there goes aside).
    let mut parts: Vec<(Option<PathBuf>, PathBuf)> = vec![
        (Some(source.database()), layout.database()),
        (Some(source.database_log()), layout.database_log()),
        (None, layout.database_index()),
        (Some(source.workspace.join("files")), layout.files()),
        (Some(source.workspace.join("avatars")), layout.avatars()),
        (Some(source.workspace.join("folders")), layout.folders()),
        (Some(source.workspace.join("instructions-history")), layout.instructions_history()),
        (Some(source.workspace.join(crate::work::INSTRUCTIONS)), layout.instructions()),
        (Some(first_home.clone()), layout.agent_home()),
        (Some(source.program.join(crate::layout::program::ENV)), layout.environment()),
        (Some(source.program.join("keys")), layout.keys()),
    ];
    // Each other agent's home, in its own folder.
    for (name, home) in source.other_agent_homes(&first_home) {
        parts.push((Some(home), layout.agents().join(name).join("home")));
    }
    // (The push key, beside the keys in a backup of the legacy layout, in them in the new one's.)
    let push_key = if source.mirror { source.program.join("keys").join("push.key") } else { source.program.join("push.key") };
    parts.push((Some(push_key), layout.push_key()));
    // The installation's accounts, with the backup's other parts (a backup from before them leaves those there as they
    // are); and, in the new layout, the people's pictures.
    let accounts = source.accounts();
    if accounts.is_file() {
        let beside = |path: &FsPath, suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        };
        parts.push((None, beside(&layout.accounts(), "-shm")));
        parts.push((Some(beside(&accounts, "-wal")), beside(&layout.accounts(), "-wal")));
        parts.push((Some(accounts), layout.accounts()));
        if source.mirror && layout.people_avatars() != layout.avatars() {
            let people = source.workspace.parent().and_then(FsPath::parent).map(|data| data.join("avatars"));
            parts.push((people, layout.people_avatars()));
        }
    }
    let copied = async {
        // The database first: going from one layout to the other, it names the repositories' channels.
        for (from, to) in &parts[..2] {
            if let Some(from) = from.as_ref().filter(|f| f.is_file()) {
                let to = staged(to);
                std::fs::create_dir_all(to.parent().unwrap_or(FsPath::new("/")))?;
                std::fs::copy(from, &to)?;
            }
        }
        let folders =
            if source.mirror != layout.is_v2() { channel_folders(&staged(&layout.database())).await? } else { Vec::new() };
        // The repositories and the channels' data folders: in the legacy layout, their two folders whole; in the new
        // one, each in its channel's folder.
        let (repositories, removed) = source.repositories();
        let mut channel_parts: Vec<(Option<PathBuf>, PathBuf)> = Vec::new();
        for (named, from) in repositories {
            let to = match (named, layout.is_v2()) {
                (Named::Id(id), false) => layout.repository(id, ""),
                (Named::Folder(folder), true) => layout.channels().join(folder).join("repository.git"),
                (Named::Id(id), true) => match folders.iter().find(|(known, _)| *known == id) {
                    Some((_, folder)) => layout.channels().join(folder).join("repository.git"),
                    None => layout.removed().join(format!("{id}.git")),
                },
                (Named::Folder(folder), false) => match folders.iter().find(|(_, known)| *known == folder) {
                    Some((id, _)) => layout.repository(*id, ""),
                    None => layout.removed().join(format!("{folder}.git")),
                },
            };
            channel_parts.push((Some(from), to));
        }
        channel_parts.push((Some(removed), layout.removed()));
        for (folder, from) in source.data_folders() {
            channel_parts.push((Some(from), layout.channels().join(folder).join(crate::channel_data::DATA)));
        }
        for (from, to) in parts[2..].iter().chain(&channel_parts) {
            let Some(from) = from else { continue };
            let Ok(kind) = std::fs::symlink_metadata(from) else { continue };
            let to = staged(to);
            std::fs::create_dir_all(to.parent().unwrap_or(FsPath::new("/")))?;
            if kind.is_dir() {
                copy_plain(from, &to)?;
            } else if kind.is_file() {
                std::fs::copy(from, &to)?;
            }
        }
        // (A push key that came in with the keys of a backup in the new layout, for the legacy one: it is beside them.)
        if source.mirror && !layout.push_key().starts_with(layout.keys()) {
            let _ = std::fs::remove_file(staged(&layout.keys()).join("push.key"));
        }
        // What is swapped: each part (one in another comes with it); in the legacy layout the repositories' and the
        // channels' folders whole, in the new one each channel's repository and data folder there now or coming in.
        let mut swapped: Vec<PathBuf> = parts.iter().map(|(_, to)| to.clone()).collect();
        if layout.is_v2() {
            swapped.extend(channel_parts.into_iter().map(|(_, to)| to));
            for entry in std::fs::read_dir(layout.channels()).into_iter().flatten().flatten() {
                swapped.push(entry.path().join("repository.git"));
                swapped.push(entry.path().join(crate::channel_data::DATA));
            }
        } else {
            swapped.extend([layout.repositories(), layout.channels()]);
        }
        swapped.sort();
        swapped.dedup();
        let outer = swapped.clone();
        swapped.retain(|path| !outer.iter().any(|other| other != path && path.starts_with(other)));
        Ok::<_, std::io::Error>(swapped)
    };
    let swapped = match copied.await {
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

    #[tokio::test]
    async fn older_backups_restore_without_their_fonts() {
        let root = std::env::temp_dir().join(format!("polybius-restore-test-{}", now()));
        let (data, backup) = (root.join("data"), root.join("backup"));
        for dir in [data.join("files"), data.join("fonts"), backup.join("files"), backup.join("fonts")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(data.join("polybius.db"), b"now").unwrap();
        std::fs::write(data.join("files/1"), b"now").unwrap();
        std::fs::write(data.join("fonts/1"), b"left").unwrap();
        std::fs::write(backup.join("backup.json"), b"{}").unwrap();
        std::fs::write(backup.join("polybius.db"), b"then").unwrap();
        std::fs::write(backup.join("files/1"), b"then").unwrap();
        std::fs::write(backup.join("fonts/2"), b"uploaded").unwrap();
        let aside = restore(&Layout::legacy(&data), &backup).await.unwrap();
        assert_eq!(std::fs::read(data.join("polybius.db")).unwrap(), b"then");
        assert_eq!(std::fs::read(data.join("files/1")).unwrap(), b"then");
        assert_eq!(std::fs::read(aside.join("files/1")).unwrap(), b"now");
        // The backup's fonts are not brought back, and the folder's own stay where they are.
        assert!(!data.join("fonts/2").exists());
        assert_eq!(std::fs::read(data.join("fonts/1")).unwrap(), b"left");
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
        let folder = data.join("channels/general/data");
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
        let copy = place.join(&first.name).join("channels/general/data");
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
        let again = place.join(&second.name).join("channels/general/data");
        let inode = |path: &FsPath| std::fs::metadata(path).unwrap().ino();
        assert_eq!(inode(&copy.join("model.bin")), inode(&again.join("model.bin")));
        assert_eq!(std::fs::read(again.join("runs/loss.log")).unwrap(), b"0.5\n0.4\n");
        // A restore brings the channels' data back with the rest.
        std::fs::remove_dir_all(data.join("channels")).unwrap();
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

    /// A workspace in the new layout, in a folder of its own: its people and channels as `agent_tools`' tests have them
    /// (#general, #design, #team), each channel's repository a folder with a `HEAD`.
    async fn new_workspace(name: &str) -> (AppState, PathBuf) {
        let root = std::env::temp_dir().join(format!("polybius-backups-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::v2(root.join("home"), root.join("data"), "atlas", "claude", None);
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', '!', 'head', 0, 0), ('claude', 'Claude', '!', 'agent', 1, 0);
                 INSERT INTO channels (kind, name, created_by, created_at)
                 VALUES ('channel', 'general', 1, 0), ('channel', 'design', 1, 0), ('channel', 'team', 1, 0);",
            )
            .await
            .unwrap();
        crate::repos::place_all(&state.db, &state.git).await.unwrap();
        for id in 1..=3 {
            let repo = state.git.path_of(id);
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::write(repo.join("HEAD"), format!("ref: refs/heads/dev {id}\n")).unwrap();
        }
        (state, root)
    }

    #[tokio::test]
    async fn a_backup_of_the_new_layout_mirrors_its_folders() {
        let (state, root) = new_workspace("mirror").await;
        let layout = state.layout.clone();
        let w = layout.root().to_owned();
        std::fs::create_dir_all(w.join("channels/general/data/runs")).unwrap();
        std::fs::write(w.join("channels/general/data/runs/loss.log"), b"0.5").unwrap();
        // A build cache in the data folder, marked as Cargo marks its `target`.
        let cache = w.join("channels/general/data/builds/dev/target");
        std::fs::create_dir_all(cache.join("debug")).unwrap();
        std::fs::write(cache.join("CACHEDIR.TAG"), b"Signature: 8a477f597d28d172789f06886806bc55").unwrap();
        std::fs::write(cache.join("debug/engine"), b"binary").unwrap();
        std::fs::create_dir_all(w.join("channels/general/copies/claude")).unwrap();
        std::fs::write(w.join("channels/general/copies/claude/work.rs"), b"wip").unwrap();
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
        std::fs::create_dir_all(layout.session((1, None))).unwrap();
        std::fs::write(layout.session((1, None)).join("transcript"), b"chat").unwrap();
        // An earlier backup of the legacy layout, beside: what did not change is linked to it.
        let chosen = root.join("backups");
        let place = within(&layout, &chosen);
        let earlier = place.join("2026-11-01-000000");
        std::fs::create_dir_all(earlier.join("channels/general/data/runs")).unwrap();
        std::fs::write(earlier.join("backup.json"), br#"{"made_at":0,"version":"0","size":0}"#).unwrap();
        let log = w.join("channels/general/data/runs/loss.log");
        std::fs::copy(&log, earlier.join("channels/general/data/runs/loss.log")).unwrap();
        let modified = std::fs::metadata(&log).unwrap().modified().unwrap();
        std::fs::File::open(earlier.join("channels/general/data/runs/loss.log")).unwrap().set_modified(modified).unwrap();
        crate::db::set_setting(&state.accounts, "backup_folder", Some(&chosen.to_string_lossy())).await.unwrap();
        assert_eq!(folder(&state).await.unwrap(), Some(chosen.join("polybius-backup")));
        let made = made(&state, &place).await;
        let backup = place.join(&made.name);
        let ws = backup.join("polybius/workspaces/atlas");
        for present in [
            backup.join(".polybius/env"),
            backup.join(".polybius/keys/push.key"),
            backup.join("polybius/layout.json"),
            ws.join("workspace.db"),
            ws.join("AGENTS.md"),
            ws.join("channels/general/repository.git/HEAD"),
            ws.join("channels/team/repository.git/HEAD"),
            ws.join("channels/general/data/runs/loss.log"),
            ws.join("agents/claude/home/.claude/CLAUDE.md"),
            ws.join("agents/claude/home/tmp/notes.md"),
        ] {
            assert!(present.is_file(), "{} is in the backup", present.display());
        }
        for absent in [
            ws.join("channels/general/copies"),
            ws.join("agents/claude/home/.cache"),
            ws.join("agents/claude/home/tmp/wt/target"),
            ws.join("channels/general/data/builds/dev/target"),
            ws.join("agents/claude/sessions"),
            backup.join("repositories"),
            backup.join("push.key"),
        ] {
            assert!(std::fs::symlink_metadata(&absent).is_err(), "{} is not in the backup", absent.display());
        }
        use std::os::unix::fs::MetadataExt;
        let inode = |path: &FsPath| std::fs::metadata(path).unwrap().ino();
        assert_eq!(
            inode(&ws.join("channels/general/data/runs/loss.log")),
            inode(&earlier.join("channels/general/data/runs/loss.log")),
            "linked to the legacy backup's"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn backups_restore_across_layouts() {
        // A backup of the legacy layout…
        let (legacy, data, _) = crate::agent_tools::tests::workspace("restore-across").await;
        for id in [1, 2] {
            std::fs::create_dir_all(data.join(format!("repositories/{id}.git"))).unwrap();
            std::fs::write(data.join(format!("repositories/{id}.git/HEAD")), format!("legacy {id}")).unwrap();
        }
        std::fs::create_dir_all(data.join("channels/general/data")).unwrap();
        std::fs::write(data.join("channels/general/data/model.bin"), b"weights").unwrap();
        std::fs::create_dir_all(data.join("keys/signing")).unwrap();
        std::fs::write(data.join("keys/signing/1"), b"key").unwrap();
        let place = data.with_extension("backups");
        std::fs::create_dir_all(&place).unwrap();
        let old = made(&legacy, &place).await;
        let push = std::fs::read(legacy.layout.push_key()).unwrap();
        // …restored into the new one: each repository in its channel's folder, the push key with the keys.
        let (state, root) = new_workspace("restore-across").await;
        let layout = state.layout.clone();
        let w = layout.root().to_owned();
        std::fs::create_dir_all(w.join("channels/general/copies/claude")).unwrap();
        std::fs::write(w.join("channels/general/copies/claude/work.rs"), b"wip").unwrap();
        drop(state);
        let aside = restore(&layout, &place.join(&old.name)).await.unwrap();
        assert_eq!(std::fs::read(w.join("channels/general/repository.git/HEAD")).unwrap(), b"legacy 1");
        assert_eq!(std::fs::read(w.join("channels/design/repository.git/HEAD")).unwrap(), b"legacy 2");
        assert!(!w.join("channels/team/repository.git").exists(), "not in the backup: set aside");
        assert!(aside.join("channels/team/repository.git/HEAD").is_file());
        assert_eq!(std::fs::read(w.join("channels/general/data/model.bin")).unwrap(), b"weights");
        assert_eq!(std::fs::read(layout.push_key()).unwrap(), push);
        assert_eq!(std::fs::read(layout.signing_keys().join("1")).unwrap(), b"key");
        assert_eq!(std::fs::read(w.join("channels/general/copies/claude/work.rs")).unwrap(), b"wip", "the copies stay");
        assert!(layout.database().is_file());
        // A backup of the new layout, restored into the legacy one: each repository by its channel's number again.
        let state = crate::open_workspace(layout.clone()).await.unwrap();
        let new_place = within(&layout, &root.join("backups"));
        std::fs::create_dir_all(&new_place).unwrap();
        let new = made(&state, &new_place).await;
        drop(state);
        drop(legacy);
        let back = root.join("legacy-again");
        std::fs::create_dir_all(&back).unwrap();
        restore(&Layout::legacy(&back), &new_place.join(&new.name)).await.unwrap();
        assert_eq!(std::fs::read(back.join("repositories/1.git/HEAD")).unwrap(), b"legacy 1");
        assert_eq!(std::fs::read(back.join("repositories/2.git/HEAD")).unwrap(), b"legacy 2");
        assert_eq!(std::fs::read(back.join("channels/general/data/model.bin")).unwrap(), b"weights");
        assert_eq!(std::fs::read(back.join("push.key")).unwrap(), push);
        assert!(!back.join("keys/push.key").exists(), "beside the keys in the legacy layout");
        assert_eq!(std::fs::read(back.join("keys/signing/1")).unwrap(), b"key");
        assert!(back.join("polybius.db").is_file());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&place);
        let _ = std::fs::remove_dir_all(&root);
    }
}
