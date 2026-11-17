//! Backups of the whole workspace: its database, the channels' repositories (with their drafts and icons beside them),
//! the channels' data folders, the attachments, the profile pictures, the key that signs notifications and the settings
//! file, copied into a folder
//! of their own, named by the moment it was made (in UTC), in the backups' place (`/var/backups/polybius/`, say).
//! Polybius makes one a day by itself once a place is set (by `POLYBIUS_BACKUPS`, set at installation, or by an admin
//! in the settings), and one whenever it is asked (the settings, or `polybius backup`); it keeps the last few, fourteen
//! unless told otherwise.
//!
//! Each backup is whole, yet costs only what changed: a file the last backup has, unchanged, is linked to it rather
//! than copied (git's objects and the attachments never change, and a data folder's large files seldom do). The database
//! is copied while it is held, so the copy is one moment of it; each repository is copied under its lock. A data
//! folder, which the agent writes in, is read without ever following a link, and what in it cannot be read is left out
//! (said in the log) rather than fail the backup. A backup is written as `{name}.partial` and renamed
//! once complete, so a half-made one is never taken for a backup.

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

/// One backup at a time; and what went wrong with the last attempt, if anything did.
static RUNNING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static PROBLEM: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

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

/// Where backups go: the setting an admin chose (empty: none), else `POLYBIUS_BACKUPS`, else none.
pub async fn folder(state: &AppState) -> ApiResult<Option<PathBuf>> {
    folder_in(&state.db).await
}

/// Where backups go, from the database alone (for a restore, the server stopped).
pub async fn folder_in(db: &crate::db::Db) -> ApiResult<Option<PathBuf>> {
    let chosen = match setting(db, "backup_folder").await? {
        Some(chosen) => chosen,
        None => std::env::var("POLYBIUS_BACKUPS").unwrap_or_default(),
    };
    Ok(Some(chosen.trim().to_owned()).filter(|f| !f.is_empty()).map(PathBuf::from))
}

async fn keep(state: &AppState) -> ApiResult<i64> {
    Ok(setting(&state.db, "backup_keep").await?.and_then(|k| k.parse().ok()).filter(|k| *k >= 1).unwrap_or(KEEP))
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

/// Copies a channel's data folder, opened (`from`), into a backup, as `copy_tree` does, but never through a link: each
/// folder and file is opened from the one holding it (see `channel_data`). What cannot be opened is left out, with a
/// warning; only writing the backup fails it. `depth`: how deep it is.
fn copy_data(
    from: &std::fs::File,
    to: &FsPath,
    last: Option<&FsPath>,
    copied: &mut Copied,
    depth: usize,
) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    let listed = match crate::channel_data::entries(from) {
        Ok(listed) => listed,
        Err(e) => {
            tracing::warn!("A backup left out what {} holds: {e}", to.display());
            return Ok(());
        }
    };
    for (name, kind) in listed {
        let (target, last) = (to.join(&name), last.map(|l| l.join(&name)));
        if kind.is_dir() && depth < 64 {
            match crate::channel_data::child_folder(from, &name) {
                Ok(child) => copy_data(&child, &target, last.as_deref().filter(|l| l.is_dir()), copied, depth + 1)?,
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

/// Makes a backup of the workspace in `folder`, and lets the oldest go beyond what is kept.
pub async fn make(state: &AppState, folder: &FsPath) -> ApiResult<Backup> {
    let Ok(_running) = RUNNING.try_lock() else { return Err(ApiError::Conflict("A backup is being made already.".into())) };
    let made = make_now(state, folder).await;
    *PROBLEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = made.as_ref().err().map(|e| format!("{e}"));
    made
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
    let failed = |what: &str, e: std::io::Error| {
        tracing::error!("A backup could not {what}: {e}");
        ApiError::BadRequest(format!("The backup could not {what}: {e}."))
    };
    // Made once, when it is chosen: if it is gone (its disk not mounted, say), the backup is not made elsewhere.
    if !tokio::fs::metadata(folder).await.is_ok_and(|m| m.is_dir()) {
        return Err(failed(
            "find its folder",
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
    tokio::fs::create_dir_all(&target).await.map_err(|e| failed("make its folder", e))?;
    *started = Some(target.clone());
    {
        // Only the server's user reads a backup: it holds the workspace's secrets.
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|e| failed("make its folder private", e))?;
    }
    let mut copied = Copied::default();

    // The database, held while it is copied (with its write-ahead log), so the copy is one moment of it.
    {
        let conn = state.db.conn().await;
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
        for (source, name) in [(state.layout.database(), "polybius.db"), (state.layout.database_log(), "polybius.db-wal")] {
            if let Ok(meta) = std::fs::metadata(&source) {
                tokio::fs::copy(&source, target.join(name)).await.map_err(|e| failed("copy the database", e))?;
                copied.size += i64::try_from(meta.len()).unwrap_or(0);
                copied.new += i64::try_from(meta.len()).unwrap_or(0);
            }
        }
    }
    // Each repository under its lock (nothing commits to it meanwhile); those set aside as they are.
    let hosted = state.git.repositories().into_iter().map(|(id, path)| (Some(id), path, format!("{id}.git")));
    let removed = Some(state.git.removed()).filter(|r| r.is_dir()).map(|r| (None, r, ".removed".to_owned()));
    for (id, from, name) in hosted.chain(removed) {
        let lock = id.map(|id| state.git.push_lock(id));
        let _held = match &lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        let to = target.join("repositories").join(&name);
        let last = last.as_ref().map(|l| l.join("repositories").join(&name));
        let part = tokio::task::spawn_blocking(move || {
            let mut copied = Copied::default();
            copy_tree(&from, &to, last.as_deref().filter(|l| l.is_dir()), &mut copied).map(|()| copied)
        })
        .await
        .map_err(|_| ApiError::Internal)?
        .map_err(|e| failed("copy a repository", e))?;
        copied.size += part.size;
        copied.new += part.new;
    }
    // The files no one changes in place (attachments, pictures, the folders brought in), and the keys.
    let (layout, target_folder, last_folder) = (state.layout.clone(), target.clone(), last.clone());
    let rest = tokio::task::spawn_blocking(move || {
        let mut copied = Copied::default();
        for (from, name) in [(layout.files(), "files"), (layout.avatars(), "avatars"), (layout.folders(), "folders")] {
            if from.is_dir() {
                let last = last_folder.as_ref().map(|l| l.join(name));
                copy_tree(&from, &target_folder.join(name), last.as_deref().filter(|l| l.is_dir()), &mut copied)?;
            }
        }
        // Each channel's data folder (`channels/<channel>/data` in the backup), never through a link.
        let channels = layout.channels();
        for entry in std::fs::read_dir(&channels).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let part = FsPath::new(crate::channel_data::CHANNELS).join(entry.file_name()).join(crate::channel_data::DATA);
            let source = channels.join(entry.file_name()).join(crate::channel_data::DATA);
            let Ok(from) = crate::channel_data::open_folder(&source, &[]) else { continue };
            let last = last_folder.as_ref().map(|l| l.join(&part)).filter(|l| l.is_dir());
            copy_data(&from, &target_folder.join(&part), last.as_deref(), &mut copied, 0)?;
        }
        // Polybius's other keys (the commits' signing keys), as they are: private, like the push key.
        if layout.keys().is_dir() {
            let last = last_folder.as_ref().map(|l| l.join("keys"));
            copy_tree(&layout.keys(), &target_folder.join("keys"), last.as_deref().filter(|l| l.is_dir()), &mut copied)?;
        }
        for (from, name) in [(layout.push_key(), "push.key"), (layout.environment(), "env")] {
            if let Ok(meta) = std::fs::metadata(&from)
                && meta.is_file()
            {
                copy_file(
                    &from,
                    &target_folder.join(name),
                    last_folder.as_ref().map(|l| l.join(name)).as_deref(),
                    &meta,
                    &mut copied,
                )?;
            }
        }
        Ok::<_, std::io::Error>(copied)
    })
    .await
    .map_err(|_| ApiError::Internal)?
    .map_err(|e| failed("copy the files", e))?;
    copied.size += rest.size;
    copied.new += rest.new;

    let about = About { made_at, version: env!("CARGO_PKG_VERSION").to_owned(), size: copied.size };
    let written = serde_json::to_vec_pretty(&about).map_err(|_| ApiError::Internal)?;
    tokio::fs::write(target.join("backup.json"), written).await.map_err(|e| failed("finish", e))?;
    let finished = folder.join(&name);
    tokio::fs::rename(&target, &finished).await.map_err(|e| failed("finish", e))?;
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

/// Makes the day's backup whenever it is due, as long as the server runs.
pub fn schedule(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(CHECK).await;
            let Ok(Some(folder)) = folder(&state).await else { continue };
            let latest = list(&folder).first().map(|b| b.made_at);
            if latest.is_some_and(|at| now() - at < DAILY) {
                continue;
            }
            if let Err(e) = make(&state, &folder).await {
                tracing::error!("The day's backup could not be made: {e:?}");
            }
        }
    });
}

/// A place for backups, checked: absolute, outside the workspace's own folder, and one Polybius can write in.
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
        .map_err(|e| ApiError::BadRequest(format!("{} cannot be made: {e}.", resolved.display())))?;
    if made {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&resolved, std::fs::Permissions::from_mode(0o700)).await;
    }
    let folder = resolved;
    let probe = folder.join(".polybius-probe");
    tokio::fs::write(&probe, b"")
        .await
        .map_err(|e| ApiError::BadRequest(format!("Polybius cannot write in {}: {e}.", folder.display())))?;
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
    let problem = PROBLEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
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
        set(&state, form.folder.as_deref(), form.keep).await?;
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
            set_setting(&state.db, "backup_folder", Some("")).await?;
        } else {
            let folder = check_folder(state, raw).await?;
            set_setting(&state.db, "backup_folder", Some(&folder.to_string_lossy())).await?;
        }
    }
    if let Some(keep) = keep {
        set_setting(&state.db, "backup_keep", Some(&keep.to_string())).await?;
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

/// What a restore replaces in the workspace: each by its name in a backup, and where it goes. Anything else in a backup
/// is left out (an older backup's `fonts/`, from when a workspace could upload its own), and anything else in the
/// workspace stays as it is.
fn restored(layout: &Layout) -> [(&'static str, PathBuf); 11] {
    [
        ("polybius.db", layout.database()),
        ("polybius.db-wal", layout.database_log()),
        ("polybius.db-shm", layout.database_index()),
        ("repositories", layout.repositories()),
        ("channels", layout.channels()),
        ("files", layout.files()),
        ("avatars", layout.avatars()),
        ("folders", layout.folders()),
        ("push.key", layout.push_key()),
        ("keys", layout.keys()),
        ("env", layout.environment()),
    ]
}

/// Puts a backup back in place of the workspace's data (`polybius restore`, the server stopped). The backup is first
/// copied whole beside the data (`.restoring-{moment}/`; never linked: the database changes in place), and only then
/// swapped in, by renames: what is there now goes to `.before-restore-{moment}/`. Anything failing puts the workspace
/// back as it was. Answers where the old data went.
pub fn restore(layout: &Layout, backup: &FsPath) -> std::io::Result<PathBuf> {
    if !backup.join("backup.json").is_file() {
        return Err(std::io::Error::other(format!("{} is not a backup of Polybius.", backup.display())));
    }
    let moment = stamp(now());
    let incoming = layout.root().join(format!(".restoring-{moment}"));
    let aside = layout.root().join(format!(".before-restore-{moment}"));
    let restored = restored(layout);
    let copied = (|| {
        std::fs::create_dir_all(&incoming)?;
        for entry in std::fs::read_dir(backup)?.flatten() {
            let name = entry.file_name();
            if !restored.iter().any(|(r, _)| name == *r) {
                continue;
            }
            let (from, to) = (entry.path(), incoming.join(&name));
            if std::fs::symlink_metadata(&from)?.is_dir() {
                copy_plain(&from, &to)?
            } else {
                std::fs::copy(&from, &to).map(|_| ())?
            }
        }
        Ok::<_, std::io::Error>(())
    })();
    if let Err(e) = copied {
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(std::io::Error::other(format!("the backup could not be copied ({e}); the workspace is unchanged")));
    }
    // The swap: what is there goes aside, what came in takes its place. Every rename is recorded, so a failure undoes
    // them all, newest first.
    std::fs::create_dir_all(&aside)?;
    let mut renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut swap = |from: PathBuf, to: PathBuf| -> std::io::Result<()> {
        if std::fs::symlink_metadata(&from).is_ok() {
            std::fs::rename(&from, &to)?;
            renamed.push((from, to));
        }
        Ok(())
    };
    let swapped = restored
        .iter()
        .try_for_each(|(name, place)| swap(place.clone(), aside.join(name)))
        .and_then(|()| restored.iter().try_for_each(|(name, place)| swap(incoming.join(name), place.clone())));
    if let Err(e) = swapped {
        for (from, to) in renamed.iter().rev() {
            let _ = std::fs::rename(to, from);
        }
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(std::io::Error::other(format!("the backup could not be put in place ({e}); the workspace is as it was")));
    }
    let _ = std::fs::remove_dir_all(&incoming);
    Ok(aside)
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
    fn older_backups_restore_without_their_fonts() {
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
        let aside = restore(&Layout::legacy(&data), &backup).unwrap();
        assert_eq!(std::fs::read(data.join("polybius.db")).unwrap(), b"then");
        assert_eq!(std::fs::read(data.join("files/1")).unwrap(), b"then");
        assert_eq!(std::fs::read(aside.join("files/1")).unwrap(), b"now");
        // The backup's fonts are not brought back, and the folder's own stay where they are.
        assert!(!data.join("fonts/2").exists());
        assert_eq!(std::fs::read(data.join("fonts/1")).unwrap(), b"left");
        std::fs::remove_dir_all(root).unwrap();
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
        std::fs::write(data.join("secret"), b"keys").unwrap();
        std::os::unix::fs::symlink(data.join("secret"), folder.join("runs/secret")).unwrap();
        std::os::unix::fs::symlink(&data, folder.join("everything")).unwrap();
        // What cannot be read is left out, and the backup is made all the same.
        std::fs::write(folder.join("locked"), b"x").unwrap();
        std::fs::set_permissions(folder.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::File::open(folder.join("locked")).is_ok();
        let first = make(&state, &place).await.unwrap();
        let copy = place.join(&first.name).join("channels/general/data");
        assert_eq!(std::fs::read(copy.join("runs/loss.log")).unwrap(), b"0.5\n");
        assert_eq!(std::fs::read(copy.join("model.bin")).unwrap().len(), 4096);
        assert!(std::fs::symlink_metadata(copy.join("runs/secret")).is_err());
        assert!(std::fs::symlink_metadata(copy.join("everything")).is_err());
        assert_eq!(copy.join("locked").exists(), readable);
        // The next backup links what did not change, and copies what did.
        std::fs::write(folder.join("runs/loss.log"), b"0.5\n0.4\n").unwrap();
        let second = make(&state, &place).await.unwrap();
        let again = place.join(&second.name).join("channels/general/data");
        let inode = |path: &FsPath| std::fs::metadata(path).unwrap().ino();
        assert_eq!(inode(&copy.join("model.bin")), inode(&again.join("model.bin")));
        assert_eq!(std::fs::read(again.join("runs/loss.log")).unwrap(), b"0.5\n0.4\n");
        // A restore brings the channels' data back with the rest.
        std::fs::remove_dir_all(data.join("channels")).unwrap();
        restore(&state.layout, &place.join(&second.name)).unwrap();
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
}
