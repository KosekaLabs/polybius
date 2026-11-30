//! Polybius cleaning its own build folders now and then, so they never grow without bound: Cargo only ever adds to a
//! target folder, and never takes away what an older build left there. Only the folders Polybius itself builds in,
//! each a Cargo target folder (it has Cargo's `.rustc_info.json`, or its `CACHEDIR.TAG`), are cleaned: the agent's
//! build caches (`Layout::targets`, one for each copy, which its sessions share), each shared copy's own `target`
//! (where the agent builds outside a session), the folder updates build Polybius in (`Layout::build`, only when
//! Polybius made it, and only its `target` inside it), and the previews' own target beside it (see `previews`). Never anything else: never a project's own files, nor anyone's
//! caches.
//!
//! Whole pieces go, never single files (which could leave Cargo's fingerprints saying something is built that is not);
//! the next build simply makes again what is missing. In each folder:
//! 1. the incremental caches (each crate's in a profile's `incremental/`) not used for N days, and all of them while
//!    the folder is over its size limit;
//! 2. the profiles (`debug`, `release`, `<target>/debug`, `doc`…) and the other folders a build left at its top
//!    (Trunk's `wasm-bindgen`, say) not used for N days;
//! 3. while the folder is still over its limit, the least recently used of those, one by one.
//!
//! A folder not used at all for N days is emptied whole (the folder stays, as the agent's containers have it bound).
//! "Used" is when a build last wrote a file in it (its fingerprints, its outputs). What was written in the last
//! quarter of an hour is never removed, whatever the limit: a build may be under way outside the build slot.
//!
//! Never during a build: a clean holds the build slot's lock (`Layout::build_lock`, the `flock` the agent's builds
//! take), taken without waiting (held, the clean is skipped and tried again later); it never begins while an update
//! is under way, and an update waits for one under way to end before it builds. Polybius cleans by itself once a day,
//! at a quiet moment (no restart coming, nothing the agent is doing, no update), and after each update (at the next
//! such moment); and whenever the admin asks (the settings, `polybius builds clean`). The admin sets whether it cleans
//! by itself (on unless turned off), after how many days unused a piece goes (14), and how large each folder may grow
//! (20 GB), in the settings table.

use polybius_protocol::words::words;
use std::{
    collections::HashSet,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{Json, extract::State};
use polybius_protocol::{
    BuildClean, BuildFolder, Builds, DEFAULT_BUILD_LIMIT_GB, DEFAULT_BUILD_UNUSED_DAYS, EditBuilds, MAX_BUILD_LIMIT_GB,
    MAX_BUILD_UNUSED_DAYS, User,
};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
};

/// How often the server looks whether a clean is due, and the moment quiet.
const CHECK: Duration = Duration::from_secs(10 * 60);
/// A day, in milliseconds: how long after a clean the next one is due.
const DAY: i64 = 24 * 60 * 60 * 1000;
/// What was written this recently (in milliseconds) is never removed.
const FRESH: i64 = 15 * 60 * 1000;
/// A gigabyte, as sizes are shown.
const GB: u64 = 1024 * 1024 * 1024;
/// How long a measure of the folders is shown before they are measured again, in milliseconds.
const MEASURED_FOR: i64 = 60 * 1000;
/// The file Cargo keeps at the top of its target folders.
const RUSTC_INFO: &str = ".rustc_info.json";
/// The tag Cargo leaves at the top of the target folders it makes, and what says it is Cargo's.
const CACHE_TAG: &str = "CACHEDIR.TAG";
const CACHE_TAG_BY_CARGO: &str = "created by cargo";
/// What only a profile's folder has (`debug`, `release`, `<target>/debug`…), in Cargo's layouts old and new.
const PROFILE_MARKS: [&str; 5] = [".fingerprint", "deps", "build", "incremental", ".cargo-lock"];

/// The settings' keys.
const ON: &str = "builds_on";
const UNUSED_DAYS: &str = "builds_unused_days";
const LIMIT_GB: &str = "builds_limit_gb";
const LAST: &str = "builds_last";

/// One clean at a time (an update holds it too while it builds); a clean due sooner than the day's (after an update);
/// and the last measure of the folders: of which workspace, and when it was made.
static CLEANING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static UNDER_WAY: AtomicBool = AtomicBool::new(false);
static DUE: AtomicBool = AtomicBool::new(false);
type Measure = (PathBuf, i64, Vec<BuildFolder>);
static MEASURED: LazyLock<Mutex<Option<Measure>>> = LazyLock::new(|| Mutex::new(None));

/// Held by an update while it builds: a clean under way ends first, and none begins meanwhile.
pub(crate) async fn hold() -> tokio::sync::MutexGuard<'static, ()> {
    CLEANING.lock().await
}

/// Makes a clean due at the next quiet moment (after an update), if Polybius cleans by itself.
pub(crate) fn due_now() {
    DUE.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------------------------------------------------
// The settings.

/// How Polybius cleans: by itself or only when asked, after how many days unused a piece goes, and how large a folder
/// may grow (in gigabytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    pub on: bool,
    pub unused_days: u32,
    pub limit_gb: u32,
}

/// A number setting as kept, or its default when it is not set or cannot be read (or is out of bounds).
fn number(kept: Option<String>, default: u32, max: u32) -> u32 {
    kept.and_then(|k| k.trim().parse().ok()).filter(|n| (1..=max).contains(n)).unwrap_or(default)
}

pub(crate) async fn settings(db: &Db) -> ApiResult<Settings> {
    Ok(Settings {
        on: setting(db, ON).await?.is_none_or(|on| on != "0"),
        unused_days: number(setting(db, UNUSED_DAYS).await?, DEFAULT_BUILD_UNUSED_DAYS, MAX_BUILD_UNUSED_DAYS),
        limit_gb: number(setting(db, LIMIT_GB).await?, DEFAULT_BUILD_LIMIT_GB, MAX_BUILD_LIMIT_GB),
    })
}

/// The last clean, if one was made.
async fn last(db: &Db) -> ApiResult<Option<BuildClean>> {
    Ok(setting(db, LAST).await?.and_then(|kept| serde_json::from_str(&kept).ok()))
}

/// Sets each setting given, checked first.
pub(crate) async fn set(state: &AppState, form: &EditBuilds) -> ApiResult<Settings> {
    if let Some(days) = form.unused_days
        && !(1..=MAX_BUILD_UNUSED_DAYS).contains(&days)
    {
        return Err(ApiError::BadRequest(
            words("Remove what was not used for 1 to {max} days.").with("max", MAX_BUILD_UNUSED_DAYS),
        ));
    }
    if let Some(limit) = form.limit_gb
        && !(1..=MAX_BUILD_LIMIT_GB).contains(&limit)
    {
        return Err(ApiError::BadRequest(words("Keep each folder under 1 to {max} GB.").with("max", MAX_BUILD_LIMIT_GB)));
    }
    if let Some(on) = form.on {
        set_setting(&state.accounts, ON, Some(if on { "1" } else { "0" })).await?;
    }
    if let Some(days) = form.unused_days {
        set_setting(&state.accounts, UNUSED_DAYS, Some(&days.to_string())).await?;
    }
    if let Some(limit) = form.limit_gb {
        set_setting(&state.accounts, LIMIT_GB, Some(&limit.to_string())).await?;
    }
    settings(&state.accounts).await
}

// ---------------------------------------------------------------------------------------------------------------------
// The folders, and what they hold.

/// One of the build folders Polybius cleans: what it is called (the copy it builds, or `updates`), where it is, and
/// whether updates build in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Folder {
    pub name: String,
    pub path: PathBuf,
    pub updates: bool,
}

/// Whether `path` is a real folder (not a link to one).
fn real_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Whether a folder is a Cargo target folder: Cargo's own files are at its top.
fn is_cargo_target(folder: &Path) -> bool {
    let file = |name: &str| std::fs::symlink_metadata(folder.join(name)).is_ok_and(|m| m.is_file());
    file(RUSTC_INFO)
        || (file(CACHE_TAG)
            && std::fs::read_to_string(folder.join(CACHE_TAG)).is_ok_and(|tag| tag.contains(CACHE_TAG_BY_CARGO)))
}

/// The build folders Polybius builds in itself, each a Cargo target folder on disk now: the agent's build caches, each
/// shared copy's own, then the updates' and the previews'.
pub(crate) fn folders(layout: &Layout) -> Vec<Folder> {
    let mut found: Vec<Folder> = layout
        .copy_build_folders()
        .into_iter()
        .filter(|(_, path)| real_folder(path))
        .map(|(name, path)| Folder { name, path, updates: false })
        .collect();
    if let Some(path) = crate::deploy::update_target(layout).filter(|t| real_folder(t)) {
        found.push(Folder { name: "updates".into(), path, updates: true });
    }
    if let Some(path) = crate::deploy::previews_target(layout).filter(|t| real_folder(t)) {
        found.push(Folder { name: "previews".into(), path, updates: false });
    }
    found.retain(|f| is_cargo_target(&f.path));
    found
}

/// When a file was last written, in milliseconds since 1970.
fn written(meta: &std::fs::Metadata) -> i64 {
    meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
}

/// What a folder holds on disk (each file once, however many links it has; links never followed), and when a build
/// last wrote a file in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Usage {
    size: u64,
    used: Option<i64>,
}

impl Usage {
    fn add(&mut self, meta: &std::fs::Metadata, seen: &mut HashSet<(u64, u64)>) {
        if meta.nlink() <= 1 || seen.insert((meta.dev(), meta.ino())) {
            self.size += meta.blocks() * 512;
        }
        if meta.is_file() {
            self.used = self.used.max(Some(written(meta)));
        }
    }

    fn join(&mut self, other: Usage) {
        self.size += other.size;
        self.used = self.used.max(other.used);
    }
}

/// Measures what is in `root`, leaving out the folder `skip` in it, if any.
fn measure(root: &Path, skip: Option<&Path>, seen: &mut HashSet<(u64, u64)>) -> Usage {
    let mut usage = Usage::default();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            // (A directory entry's metadata never follows a link.)
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                let path = entry.path();
                if skip != Some(path.as_path()) {
                    folders.push(path);
                }
            } else {
                usage.add(&meta, seen);
            }
        }
    }
    usage
}

/// A piece of a build folder, removed whole: a profile, another folder a build left, or a crate's incremental cache in
/// a profile (each a piece of its own, inside it).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    path: PathBuf,
    size: u64,
    /// When a build last wrote in it (else when the folder itself last changed).
    used: i64,
    incremental: Vec<Piece>,
}

/// When a folder itself last changed (for one that holds no file).
fn changed(path: &Path) -> i64 {
    std::fs::symlink_metadata(path).map(|m| written(&m)).unwrap_or(0)
}

/// Measures a piece: a profile's incremental caches as pieces of their own.
fn piece(path: &Path, seen: &mut HashSet<(u64, u64)>) -> Piece {
    let incremental_folder = path.join("incremental");
    let mut incremental = Vec::new();
    let mut usage = Usage::default();
    if real_folder(&incremental_folder) {
        for entry in std::fs::read_dir(&incremental_folder).into_iter().flatten().flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let inner = entry.path();
            if meta.is_dir() {
                let of = measure(&inner, None, seen);
                usage.join(of);
                incremental.push(Piece {
                    used: of.used.unwrap_or_else(|| changed(&inner)),
                    path: inner,
                    size: of.size,
                    incremental: Vec::new(),
                });
            } else {
                usage.add(&meta, seen);
            }
        }
        incremental.sort_by(|a, b| a.path.cmp(&b.path));
    }
    usage.join(measure(path, Some(&incremental_folder), seen));
    Piece { path: path.to_path_buf(), size: usage.size, used: usage.used.unwrap_or_else(|| changed(path)), incremental }
}

/// Whether a folder in a Cargo target folder is a profile's.
fn is_profile(path: &Path) -> bool {
    PROFILE_MARKS.iter().any(|mark| std::fs::symlink_metadata(path.join(mark)).is_ok())
}

/// What a build folder holds: its loose files (Cargo's own at its top), and its pieces.
#[derive(Clone, Debug)]
struct Measured {
    path: PathBuf,
    loose: Usage,
    pieces: Vec<Piece>,
}

impl Measured {
    fn size(&self) -> u64 {
        self.loose.size + self.pieces.iter().map(|p| p.size).sum::<u64>()
    }

    /// When a build last wrote anything in it.
    fn used(&self) -> Option<i64> {
        self.pieces.iter().map(|p| p.used).max().max(self.loose.used)
    }
}

/// The entries of a folder, by name, each with its metadata (links not followed).
fn entries(folder: &Path) -> Vec<(String, PathBuf, std::fs::Metadata)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.path(), e.metadata().ok()?)))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// Measures a build folder, piece by piece: each profile (`debug`, `release`, `doc`), each folder in a target's own
/// folder (`wasm32-unknown-unknown/release`), and each other folder at its top as one piece.
fn measure_folder(path: &Path) -> Measured {
    let mut seen = HashSet::new();
    let mut loose = Usage::default();
    let mut pieces = Vec::new();
    for (name, inner, meta) in entries(path) {
        if !meta.is_dir() {
            loose.add(&meta, &mut seen);
        } else if name == "doc" || is_profile(&inner) {
            pieces.push(piece(&inner, &mut seen));
        } else if entries(&inner).iter().any(|(_, p, m)| m.is_dir() && is_profile(p)) {
            // A target's own folder: its profiles and its other folders are pieces, its files loose.
            for (_, part, meta) in entries(&inner) {
                if meta.is_dir() {
                    pieces.push(piece(&part, &mut seen));
                } else {
                    loose.add(&meta, &mut seen);
                }
            }
        } else {
            pieces.push(piece(&inner, &mut seen));
        }
    }
    Measured { path: path.to_path_buf(), loose, pieces }
}

// ---------------------------------------------------------------------------------------------------------------------
// What goes.

/// Why a piece goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// It was not used for the days set.
    Unused,
    /// The folder is over its limit.
    OverLimit,
    /// Nothing in the folder was used for the days set: all it holds goes.
    FolderUnused,
}

/// A piece to remove (for the whole folder, all it holds, the folder kept), what it holds and when it was last used.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Removal {
    path: PathBuf,
    size: u64,
    used: Option<i64>,
    why: Why,
}

/// What a clean takes into account: the moment, how long unused a piece goes (in milliseconds), and how large a folder
/// may grow (in bytes).
#[derive(Clone, Copy, Debug)]
struct Policy {
    now: i64,
    unused: i64,
    limit: u64,
}

impl Policy {
    fn of(settings: Settings, now: i64) -> Self {
        Self { now, unused: i64::from(settings.unused_days) * DAY, limit: u64::from(settings.limit_gb) * GB }
    }
}

/// What goes from a measured folder, in the order it goes (see the module's words).
fn plan(measured: &Measured, policy: Policy) -> Vec<Removal> {
    let unused_before = policy.now - policy.unused;
    let fresh_from = policy.now - FRESH;
    let mut total = measured.size();
    if total == 0 {
        return Vec::new();
    }
    let used = measured.used().unwrap_or_else(|| changed(&measured.path));
    if used < unused_before && used < fresh_from {
        return vec![Removal { path: measured.path.clone(), size: total, used: Some(used), why: Why::FolderUnused }];
    }
    let mut removals = Vec::new();
    let mut left = measured.pieces.clone();
    // 1. The incremental caches not used, then, while the folder is over its limit, all of them.
    let mut incremental = |left: &mut Vec<Piece>, total: &mut u64, over: bool| {
        for piece in left.iter_mut() {
            let (gone, kept): (Vec<Piece>, Vec<Piece>) = std::mem::take(&mut piece.incremental)
                .into_iter()
                .partition(|cache| cache.used < fresh_from && (over || cache.used < unused_before));
            piece.incremental = kept;
            for cache in gone {
                piece.size = piece.size.saturating_sub(cache.size);
                *total = total.saturating_sub(cache.size);
                let why = if cache.used < unused_before { Why::Unused } else { Why::OverLimit };
                removals.push(Removal { path: cache.path, size: cache.size, used: Some(cache.used), why });
            }
        }
    };
    incremental(&mut left, &mut total, false);
    if total > policy.limit {
        incremental(&mut left, &mut total, true);
    }
    // A piece removed whole takes the removals of its incremental caches with it.
    let whole = |removals: &mut Vec<Removal>, piece: &Piece, why: Why| {
        let inside: u64 = removals.iter().filter(|r| r.path.starts_with(&piece.path)).map(|r| r.size).sum();
        removals.retain(|r| !r.path.starts_with(&piece.path));
        removals.push(Removal { path: piece.path.clone(), size: piece.size + inside, used: Some(piece.used), why });
    };
    // 2. The pieces not used.
    let mut kept = Vec::new();
    for piece in left {
        if piece.used < unused_before && piece.used < fresh_from {
            total = total.saturating_sub(piece.size);
            whole(&mut removals, &piece, Why::Unused);
        } else {
            kept.push(piece);
        }
    }
    // 3. While the folder is over its limit, the least recently used ones (never what was just written).
    kept.sort_by_key(|piece| piece.used);
    for piece in kept {
        if total <= policy.limit || piece.used >= fresh_from {
            break;
        }
        total = total.saturating_sub(piece.size);
        whole(&mut removals, &piece, Why::OverLimit);
    }
    removals
}

/// Removes an entry: a folder with all it holds (links in it removed, never followed), a file or a link.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Removes a piece (for a whole folder, everything in it, the folder itself kept).
fn remove(removal: &Removal) -> std::io::Result<()> {
    if removal.why != Why::FolderUnused {
        return remove_entry(&removal.path);
    }
    for entry in std::fs::read_dir(&removal.path)? {
        remove_entry(&entry?.path())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// A clean.

/// The build slot's lock, held while it lives.
struct Slot(#[allow(dead_code)] std::fs::File);

/// Takes the build slot's lock without waiting: none if a build holds it.
fn take_slot(layout: &Layout) -> Result<Option<Slot>, String> {
    use std::os::fd::AsRawFd;
    let lock = layout.build_lock();
    if let Some(locks) = lock.parent() {
        if locks.starts_with(layout.base_of(locks)) {
            crate::work::real_folders(layout.base_of(locks), locks)?;
        } else {
            std::fs::create_dir_all(locks).map_err(|e| format!("could not make {}: {e}", locks.display()))?;
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock)
        .map_err(|e| format!("could not open {}: {e}", lock.display()))?;
    // SAFETY: flock only uses the descriptor, which `file` keeps open meanwhile (and until the lock is let go).
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(Slot(file)));
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(format!("could not lock {}: {error}", lock.display()))
    }
}

/// Why a clean did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Another is under way.
    Cleaning,
    /// An update is under way.
    Updating,
    /// A build holds the build slot.
    Building,
    /// Something went wrong.
    Failed(String),
}

impl Refused {
    /// In words, for whoever asked.
    pub(crate) fn said(&self) -> String {
        match self {
            Self::Cleaning => "A clean of the build folders is under way already.".into(),
            Self::Updating => "An update is under way: clean once it is done.".into(),
            Self::Building => "A build is under way: clean once it is done.".into(),
            Self::Failed(problem) => format!("The build folders could not be cleaned: {problem}."),
        }
    }
}

impl From<Refused> for ApiError {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Failed(_) => {
                tracing::warn!("{}", refused.said());
                ApiError::Internal
            }
            _ => ApiError::Conflict(refused.said().into()),
        }
    }
}

/// A piece a clean removed (or would have), in the folder named so.
#[derive(Clone, Debug)]
pub(crate) struct Removed {
    folder: String,
    within: PathBuf,
    removal: Removal,
    /// What went wrong removing it, if anything did (then it freed nothing).
    problem: Option<String>,
}

/// What a clean did (or, for a dry run, would do).
#[derive(Clone, Debug, Default)]
pub(crate) struct Report {
    pub removed: Vec<Removed>,
    pub freed: u64,
    pub updates: bool,
    pub dry: bool,
}

/// Cleans the folders found (or, for a dry run, says what would go), holding the build slot's lock unless it is a dry
/// run.
fn clean_folders(layout: &Layout, folders: &[Folder], policy: Policy, dry: bool) -> Result<Report, Refused> {
    let _slot = if dry { None } else { Some(take_slot(layout).map_err(Refused::Failed)?.ok_or(Refused::Building)?) };
    let mut report = Report { dry, ..Report::default() };
    for folder in folders {
        let measured = measure_folder(&folder.path);
        for removal in plan(&measured, policy) {
            let problem = if dry { None } else { remove(&removal).err().map(|e| e.to_string()) };
            let size = crate::cli::size(i64::try_from(removal.size).unwrap_or(i64::MAX));
            let shown = removal.path.strip_prefix(&folder.path).unwrap_or(&removal.path).display().to_string();
            match &problem {
                None if !dry => {
                    report.freed += removal.size;
                    report.updates |= folder.updates;
                    tracing::info!(
                        "Cleaned the build folder {}: removed {} ({size})",
                        folder.path.display(),
                        shown_or_all(&shown)
                    );
                }
                None => {}
                Some(problem) => tracing::warn!(
                    "Could not remove {} from the build folder {}: {problem}",
                    shown_or_all(&shown),
                    folder.path.display()
                ),
            }
            report.removed.push(Removed { folder: folder.name.clone(), within: folder.path.clone(), removal, problem });
        }
    }
    if !dry {
        let freed = crate::cli::size(i64::try_from(report.freed).unwrap_or(i64::MAX));
        tracing::info!("Cleaned the build folders: {freed} freed, {} pieces removed", report.removed.len());
    }
    Ok(report)
}

/// A piece's place in its folder, as said ("all it held" for the whole folder).
fn shown_or_all(shown: &str) -> &str {
    if shown.is_empty() { "all it held" } else { shown }
}

/// Cleans the build folders now (`asked`: someone asked for it), or says what would go (`dry`). Refused while another
/// clean or an update is under way, or a build holds the build slot.
pub(crate) async fn clean(state: &AppState, asked: bool, dry: bool) -> Result<Report, Refused> {
    // (An update holds the clean's lock while it builds: said as an update under way.)
    if crate::deploy::under_way() {
        return Err(Refused::Updating);
    }
    let Ok(_cleaning) = CLEANING.try_lock() else { return Err(Refused::Cleaning) };
    let _under_way = UnderWay::new();
    let settings = settings(&state.accounts).await.map_err(|e| Refused::Failed(e.to_string()))?;
    let policy = Policy::of(settings, now());
    let layout = state.layout.clone();
    // (Each channel's folder named by its slug, as people read it: see `by_channel`.)
    let channels = crate::chat::all_channels(&state.db).await.unwrap_or_default();
    let report = tokio::task::spawn_blocking(move || {
        let mut found = folders(&layout);
        for folder in &mut found {
            if let Some(channel) = channels.iter().find(|c| crate::layout::channel_folder(c.id) == folder.name) {
                folder.name = format!("#{}", channel.name);
            }
        }
        clean_folders(&layout, &found, policy, dry)
    })
        .await
        .map_err(|_| Refused::Failed("the clean stopped".into()))??;
    if !dry {
        let done = BuildClean {
            at: policy.now,
            freed: i64::try_from(report.freed).unwrap_or(i64::MAX),
            removed: u32::try_from(report.removed.iter().filter(|r| r.problem.is_none()).count()).unwrap_or(u32::MAX),
            updates: report.updates,
            asked,
        };
        let kept = serde_json::to_string(&done).unwrap_or_default();
        set_setting(&state.accounts, LAST, Some(&kept)).await.map_err(|e| Refused::Failed(e.to_string()))?;
        *MEASURED.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
    Ok(report)
}

/// Says a clean is under way while it lives.
struct UnderWay;

impl UnderWay {
    fn new() -> Self {
        UNDER_WAY.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        UNDER_WAY.store(false, Ordering::SeqCst);
    }
}

/// A build folder's place, as shown: in the workspace's folder if it is there (`channels/notes/copies/claude@cache`),
/// else in full.
fn shown_path(layout: &Layout, path: &Path) -> String {
    path.strip_prefix(layout.root()).unwrap_or(path).to_string_lossy().into_owned()
}

/// Whether the moment is quiet: no restart coming, no update under way, nothing the agent is doing (no piece of work,
/// no session at work or with something in the background, no subagent).
fn quiet() -> bool {
    !crate::deploy::under_way()
        && !crate::work::paused()
        && crate::jobs::snapshot().is_empty()
        && crate::subagents::at_work() == 0
        && crate::resident::activity()
            .into_iter()
            .all(|(agent, busy, _, subagents)| !busy && subagents == 0 && !crate::resident::in_background(agent))
}

/// Cleans the build folders by itself, as long as the server runs: once a day and after an update, each at the first
/// quiet moment, while the admin lets it.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(CHECK).await;
            let Ok(settings) = settings(&state.accounts).await else { continue };
            if !settings.on {
                DUE.store(false, Ordering::SeqCst);
                continue;
            }
            let Ok(last) = last(&state.accounts).await else { continue };
            let due = DUE.load(Ordering::SeqCst) || last.is_none_or(|last| now() - last.at >= DAY);
            if !due || !quiet() {
                continue;
            }
            match clean(&state, false, false).await {
                Ok(_) => DUE.store(false, Ordering::SeqCst),
                // (Tried again at the next quiet moment.)
                Err(refused) => tracing::debug!("The build folders' clean waits: {}", refused.said()),
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------------------------------
// The settings' card, and the command line.

/// The folders as people read them: a channel's by its slug (`#site`), its folder's identifier never shown, in its
/// name and its path (`#site/copies/claude@cache`).
async fn by_channel(state: &crate::AppState, folders: Vec<BuildFolder>) -> Vec<BuildFolder> {
    let channels = crate::chat::all_channels(&state.db).await.unwrap_or_default();
    let slug_of = |folder: &str| channels.iter().find(|c| crate::layout::channel_folder(c.id) == folder).map(|c| format!("#{}", c.name));
    folders
        .into_iter()
        .map(|mut folder| {
            if let Some(slug) = slug_of(&folder.name) {
                let inside = format!("{}/{}/", crate::channel_data::CHANNELS, folder.name);
                if let Some(rest) = folder.path.strip_prefix(&inside) {
                    folder.path = format!("{slug}/{rest}");
                }
                folder.name = slug;
            }
            folder
        })
        .collect()
}

/// The folders as measured (measured again when the last measure is old, or `again`).
async fn measured(layout: &Layout, again: bool) -> ApiResult<Vec<BuildFolder>> {
    if !again
        && let Some((of, at, folders)) = MEASURED.lock().unwrap_or_else(PoisonError::into_inner).clone()
        && of == layout.root()
        && now() - at < MEASURED_FOR
    {
        return Ok(folders);
    }
    let root = layout.root().to_path_buf();
    let layout = layout.clone();
    let folders = tokio::task::spawn_blocking(move || {
        folders(&layout)
            .into_iter()
            .map(|folder| {
                let measured = measure_folder(&folder.path);
                BuildFolder {
                    name: folder.name,
                    updates: folder.updates,
                    path: shown_path(&layout, &folder.path),
                    size: i64::try_from(measured.size()).unwrap_or(i64::MAX),
                    used_at: measured.used(),
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|_| ApiError::Internal)?;
    *MEASURED.lock().unwrap_or_else(PoisonError::into_inner) = Some((root, now(), folders.clone()));
    Ok(folders)
}

/// The build folders, their settings and the last clean.
pub(crate) async fn overview(state: &AppState) -> ApiResult<Builds> {
    let settings = settings(&state.accounts).await?;
    let folders = by_channel(state, measured(&state.layout, false).await?).await;
    Ok(Builds {
        on: settings.on,
        unused_days: settings.unused_days,
        limit_gb: settings.limit_gb,
        size: folders.iter().map(|f| f.size).sum(),
        folders,
        last: last(&state.accounts).await?,
        cleaning: UNDER_WAY.load(Ordering::SeqCst),
    })
}

/// `me` is an admin, or `403`.
async fn admin_only(state: &AppState, me: &User) -> ApiResult<()> {
    crate::access::require_of(&state.db, me, polybius_protocol::access::Act::CleanBuilds).await
}

/// `GET /api/builds`: the build folders, what they hold, how they are cleaned and the last clean (admins only).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Builds>> {
    admin_only(&state, &me).await?;
    Ok(Json(overview(&state).await?))
}

/// `PUT /api/builds`: whether Polybius cleans by itself, after how many days unused, and the size limit (admins
/// only).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditBuilds>,
) -> ApiResult<Json<Builds>> {
    admin_only(&state, &me).await?;
    to_completion(async move {
        let settings = set(&state, &form).await?;
        tracing::info!("{} set the build folders' clean: {settings:?}", me.username);
        Ok(Json(overview(&state).await?))
    })
    .await
}

/// `POST /api/builds`: cleans the build folders now (admins only), then answers as `GET` does.
pub async fn clean_now(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Builds>> {
    admin_only(&state, &me).await?;
    to_completion(async move {
        tracing::info!("{} cleans the build folders", me.username);
        clean(&state, true, false).await?;
        Ok(Json(overview(&state).await?))
    })
    .await
}

/// A moment, as the command line says it: "3 h ago", "12 days ago".
fn ago(at: i64) -> String {
    crate::backups::age(at)
}

/// The build folders, in words, for `polybius builds`.
pub(crate) async fn described(state: &AppState) -> ApiResult<String> {
    let settings = settings(&state.accounts).await?;
    let folders = by_channel(state, measured(&state.layout, true).await?).await;
    let total: i64 = folders.iter().map(|f| f.size).sum();
    let how = if settings.on { "by itself, once a day and after each update" } else { "only when asked" };
    let mut lines = vec![format!(
        "Polybius cleans its build folders {how}: it removes what was not used for {} days, and keeps each folder under \
         {} GB.",
        settings.unused_days, settings.limit_gb
    )];
    if folders.is_empty() {
        lines.push("No build folder yet.".into());
    } else {
        lines.push(format!("{} in {} folders:", crate::cli::size(total), folders.len()));
    }
    for folder in &folders {
        let used = folder.used_at.map(|at| format!(", built in {}", ago(at))).unwrap_or_default();
        // (In full: joined to the workspace's folder if it is in it.)
        let path = state.layout.root().join(&folder.path);
        lines.push(format!("  {:<16} {:>9}  {}{used}", folder.name, crate::cli::size(folder.size), path.display()));
    }
    lines.push(match last(&state.accounts).await? {
        None => "Not cleaned yet.".into(),
        Some(last) => last_in_words(&last),
    });
    Ok(lines.join("\n"))
}

/// The last clean, in words.
fn last_in_words(last: &BuildClean) -> String {
    let freed = if last.freed > 0 { format!("{} freed", crate::cli::size(last.freed)) } else { "nothing to remove".into() };
    let updates = if last.updates { " The updates' build folder was cleaned: the next update takes longer." } else { "" };
    format!("Last cleaned {}: {freed}.{updates}", ago(last.at))
}

/// What a clean did, or would do, in words, for `polybius builds clean`.
pub(crate) fn report_in_words(report: &Report) -> String {
    let mut lines = Vec::new();
    for removed in &report.removed {
        let what = removed.removal.path.strip_prefix(&removed.within).unwrap_or(&removed.removal.path).display().to_string();
        let what = if what.is_empty() { "all it held".to_owned() } else { what };
        let why = match removed.removal.why {
            Why::Unused | Why::FolderUnused => match removed.removal.used {
                Some(at) => format!("last built {}", ago(at)),
                None => "never built".into(),
            },
            Why::OverLimit => "over the size limit".into(),
        };
        let size = crate::cli::size(i64::try_from(removed.removal.size).unwrap_or(i64::MAX));
        let line = match (&removed.problem, report.dry) {
            (_, true) => format!("  {}: would remove {what} ({size}, {why})", removed.folder),
            (None, false) => format!("  {}: removed {what} ({size}, {why})", removed.folder),
            (Some(problem), false) => format!("  {}: could not remove {what}: {problem}", removed.folder),
        };
        lines.push(line);
    }
    let size = |bytes: u64| crate::cli::size(i64::try_from(bytes).unwrap_or(i64::MAX));
    let summary = if report.dry {
        let would: u64 = report.removed.iter().map(|r| r.removal.size).sum();
        if report.removed.is_empty() {
            "Nothing would be removed.".to_owned()
        } else {
            format!("A clean would free {} (nothing was removed).", size(would))
        }
    } else if report.removed.is_empty() {
        "Nothing to remove.".to_owned()
    } else {
        let updates = if report.updates { " The updates' build folder was cleaned: the next update takes longer." } else { "" };
        format!("Freed {}.{updates}", size(report.freed))
    };
    lines.push(summary);
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 60 * 60 * 1000;

    /// A fresh folder for a test.
    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("polybius-builds-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// Writes a file of `size` bytes at `path`, last written `at` (milliseconds since 1970).
    fn file(path: &Path, size: usize, at: i64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; size]).unwrap();
        let at = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at).unwrap());
        std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    /// A Cargo target folder, with a profile in Cargo's old layout and its incremental caches, a profile in the new
    /// layout, a target's own folder, and Trunk's folder; each last built at the times given.
    fn target(root: &Path, debug: i64, release: i64, wasm: i64, cache: i64) {
        file(&root.join(RUSTC_INFO), 100, debug.max(release));
        file(&root.join("debug/.fingerprint/a-1/lib-a"), 100, debug);
        file(&root.join("debug/deps/liba-1.rlib"), 40_000, debug);
        file(&root.join("debug/incremental/a-1/s-1/query.bin"), 30_000, cache);
        file(&root.join("debug/incremental/b-2/s-2/query.bin"), 30_000, debug);
        file(&root.join("release/build/a/1/fingerprint/lib-a"), 100, release);
        file(&root.join("release/build/a/1/out/liba-1.rlib"), 80_000, release);
        file(&root.join("release/.cargo-lock"), 0, release);
        file(&root.join("wasm32-unknown-unknown/CACHEDIR.TAG"), 10, wasm);
        file(&root.join("wasm32-unknown-unknown/release/.fingerprint/w-1/lib-w"), 100, wasm);
        file(&root.join("wasm32-unknown-unknown/release/deps/w.wasm"), 60_000, wasm);
        file(&root.join("wasm-bindgen/release/w_bg.wasm"), 20_000, wasm);
    }

    fn paths(removals: &[Removal], root: &Path) -> Vec<(String, Why)> {
        removals.iter().map(|r| (r.path.strip_prefix(root).unwrap().display().to_string(), r.why)).collect()
    }

    #[test]
    fn a_folder_is_cut_into_whole_pieces() {
        let root = folder("pieces");
        let now = now();
        target(&root, now - HOUR, now - 2 * HOUR, now - 3 * HOUR, now - 4 * HOUR);
        let measured = measure_folder(&root);
        let names: Vec<String> =
            measured.pieces.iter().map(|p| p.path.strip_prefix(&root).unwrap().display().to_string()).collect();
        assert_eq!(names, ["debug", "release", "wasm-bindgen", "wasm32-unknown-unknown/release"]);
        let debug = &measured.pieces[0];
        assert_eq!(debug.incremental.len(), 2);
        assert_eq!(debug.used / 1000, (now - HOUR) / 1000);
        assert_eq!(debug.incremental[0].used / 1000, (now - 4 * HOUR) / 1000);
        // (Everything is counted once: the pieces and the loose files make the whole.)
        assert_eq!(measured.size(), measure(&root, None, &mut HashSet::new()).size);
        assert!(debug.size >= 100_000 && debug.size < 200_000, "{}", debug.size);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn what_was_not_used_goes_and_what_is_over_the_limit_goes_least_recently_used_first() {
        let root = folder("policy");
        let now = now();
        let days = |n: i64| now - n * DAY;
        // Debug used today, but one of its incremental caches 20 days ago; release 30 days ago; wasm 2 days ago.
        target(&root, days(0) - HOUR, days(30), days(2), days(20));
        let measured = measure_folder(&root);
        let roomy = Policy { now, unused: 14 * DAY, limit: 100 * GB };
        assert_eq!(
            paths(&plan(&measured, roomy), &root),
            [("debug/incremental/a-1".to_owned(), Why::Unused), ("release".to_owned(), Why::Unused)]
        );
        // Over a small limit: every incremental cache goes, then the least recently used pieces, until it is under.
        let tight = Policy { now, unused: 14 * DAY, limit: 100_000 };
        let removals = plan(&measured, tight);
        assert_eq!(
            paths(&removals, &root),
            [
                ("debug/incremental/a-1".to_owned(), Why::Unused),
                ("debug/incremental/b-2".to_owned(), Why::OverLimit),
                ("release".to_owned(), Why::Unused),
                ("wasm-bindgen".to_owned(), Why::OverLimit),
                ("wasm32-unknown-unknown/release".to_owned(), Why::OverLimit),
            ]
        );
        let left = measured.size() - removals.iter().map(|r| r.size).sum::<u64>();
        assert!(left <= 100_000, "{left}");
        // A piece written in the last quarter of an hour stays, whatever the limit.
        let tiny = Policy { now: now - HOUR + 5 * 60 * 1000, unused: 14 * DAY, limit: 1 };
        assert!(!plan(&measure_folder(&root), tiny).iter().any(|r| r.path.ends_with("debug")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_piece_removed_whole_takes_its_incremental_caches_with_it() {
        let root = folder("whole");
        let now = now();
        target(&root, now - 30 * DAY, now, now, now - 30 * DAY);
        let removals = plan(&measure_folder(&root), Policy { now, unused: 14 * DAY, limit: 100 * GB });
        assert_eq!(paths(&removals, &root), [("debug".to_owned(), Why::Unused)]);
        assert!(removals[0].size >= 100_000);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_folder_not_used_at_all_is_emptied_and_kept() {
        let root = folder("unused");
        let now = now();
        target(&root, now - 20 * DAY, now - 30 * DAY, now - 40 * DAY, now - 20 * DAY);
        let measured = measure_folder(&root);
        let removals = plan(&measured, Policy { now, unused: 14 * DAY, limit: 100 * GB });
        assert_eq!(removals.len(), 1);
        assert_eq!((removals[0].why, removals[0].size), (Why::FolderUnused, measured.size()));
        for removal in &removals {
            remove(removal).unwrap();
        }
        assert!(real_folder(&root) && std::fs::read_dir(&root).unwrap().next().is_none());
        // (Nothing to do in an empty folder.)
        assert!(plan(&measure_folder(&root), Policy { now, unused: DAY, limit: 1 }).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A channel named `slug`, for where the layout keeps the agent's copies of it.
    fn channel(id: i64, slug: &str) -> polybius_protocol::Channel {
        crate::layout::tests::channel(id, slug, polybius_protocol::ChannelKind::Channel)
    }

    #[test]
    fn only_cargo_target_folders_of_polybius_are_cleaned() {
        let data = folder("layout");
        let layout = Layout::within(&data);
        layout.establish().unwrap();
        let now = now();
        let old = now - 60 * DAY;
        let (notes, site, plain) = (channel(1, "notes"), channel(2, "site"), channel(3, "plain"));
        let (cache, copy) = (layout.cache_of(&notes), layout.copy_of(&notes, None));
        // The agent's cache for #notes, the shared copy's own target, and what is not a build folder of Polybius's.
        target(&cache, old, old, old, old);
        target(&copy.join("target"), old, old, old, old);
        file(&copy.join("README.md"), 10, old);
        file(&copy.join("src/main.rs"), 10, old);
        file(&layout.copy_of(&site, None).join("target/index.html"), 10, old);
        file(&layout.cache_of(&plain).join("notes.md"), 10, old);
        file(&layout.agent_home().join("target/.rustc_info.json"), 10, old);
        // (A copy that is a link, and a copy whose target is one: never followed.)
        let (linked, shown) = (layout.copy_of(&channel(4, "linked"), None), layout.copy_of(&channel(5, "shown"), None));
        std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&cache, &linked).unwrap();
        std::fs::create_dir_all(&shown).unwrap();
        std::os::unix::fs::symlink(&cache, shown.join("target")).unwrap();
        let found = folders(&layout);
        assert_eq!(
            found,
            [
                Folder { name: crate::layout::channel_folder(1), path: cache.clone(), updates: false },
                Folder { name: crate::layout::channel_folder(1), path: copy.join("target"), updates: false },
            ]
        );
        let policy = Policy { now, unused: 14 * DAY, limit: 100 * GB };
        let report = clean_folders(&layout, &found, policy, true).unwrap();
        assert_eq!(report.removed.len(), 2);
        assert!(report.removed.iter().all(|r| r.removal.why == Why::FolderUnused) && report.freed == 0);
        assert!(cache.join("debug").is_dir(), "a dry run removes nothing");
        let report = clean_folders(&layout, &found, policy, false).unwrap();
        assert!(report.freed > 0 && !report.updates);
        assert!(std::fs::read_dir(&cache).unwrap().next().is_none());
        assert!(std::fs::read_dir(copy.join("target")).unwrap().next().is_none());
        // What is not Polybius's build folder is as it was.
        for kept in [
            copy.join("README.md"),
            copy.join("src/main.rs"),
            layout.copy_of(&site, None).join("target/index.html"),
            layout.cache_of(&plain).join("notes.md"),
            layout.agent_home().join("target/.rustc_info.json"),
        ] {
            assert!(kept.is_file(), "{} was removed", kept.display());
        }
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_clean_waits_while_a_build_holds_the_slot() {
        use std::os::fd::AsRawFd;
        let data = folder("slot");
        let layout = Layout::within(&data);
        layout.establish().unwrap();
        let old = now() - 60 * DAY;
        let cache = layout.cache_of(&channel(1, "notes"));
        target(&cache, old, old, old, old);
        let found = folders(&layout);
        // A build holds the slot, as the build slot's `flock` does.
        std::fs::create_dir_all(layout.build_lock().parent().unwrap()).unwrap();
        let held = std::fs::File::create(layout.build_lock()).unwrap();
        // SAFETY: flock only uses the descriptor, which `held` keeps open.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        let policy = Policy { now: now(), unused: 14 * DAY, limit: 100 * GB };
        assert_eq!(clean_folders(&layout, &found, policy, false).unwrap_err(), Refused::Building);
        assert!(cache.join("debug").is_dir());
        // (What would go can still be told.)
        assert_eq!(clean_folders(&layout, &found, policy, true).unwrap().removed.len(), 1);
        drop(held);
        assert!(clean_folders(&layout, &found, policy, false).unwrap().freed > 0);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn the_settings_read_back_within_their_bounds() {
        assert_eq!(number(None, 14, 365), 14);
        assert_eq!(number(Some("30".into()), 14, 365), 30);
        assert_eq!(number(Some("0".into()), 14, 365), 14);
        assert_eq!(number(Some("400".into()), 14, 365), 14);
        assert_eq!(number(Some("soon".into()), 14, 365), 14);
    }

    #[tokio::test]
    async fn only_the_admin_sees_sets_and_cleans_them() {
        let _updates = crate::deploy::tests::one_update_at_a_time().await;
        let (state, data, users) = crate::deploy::tests::people("builds").await;
        let (admin, member, agent) = (&users[0], &users[1], &users[3]);
        assert!(crate::access::powers(&state.db, admin).await.unwrap().admin && agent.is_agent);
        assert!(!crate::access::powers(&state.db, member).await.unwrap().admin);
        let old = now() - 60 * DAY;
        let cache = state.layout.cache_of(&channel(1, "notes"));
        target(&cache, old, old, old, old);
        for who in [member, agent] {
            assert!(matches!(view(State(state.clone()), CurrentUser(who.clone())).await, Err(ApiError::Forbidden(_))));
            let form = EditBuilds { on: Some(false), ..EditBuilds::default() };
            let edited = edit(State(state.clone()), CurrentUser(who.clone()), Json(form)).await;
            assert!(matches!(edited, Err(ApiError::Forbidden(_))));
            let cleaned = clean_now(State(state.clone()), CurrentUser(who.clone())).await;
            assert!(matches!(cleaned, Err(ApiError::Forbidden(_))));
        }
        assert!(cache.join("debug").is_dir());
        let seen = view(State(state.clone()), CurrentUser(admin.clone())).await.unwrap().0;
        assert_eq!((seen.on, seen.unused_days, seen.limit_gb), (true, 14, 20));
        assert_eq!(seen.folders.len(), 1);
        assert!(seen.size > 0 && seen.last.is_none() && !seen.cleaning);
        let bad = EditBuilds { unused_days: Some(0), ..EditBuilds::default() };
        assert!(matches!(
            edit(State(state.clone()), CurrentUser(admin.clone()), Json(bad)).await,
            Err(ApiError::BadRequest(_))
        ));
        let bad = EditBuilds { limit_gb: Some(MAX_BUILD_LIMIT_GB + 1), ..EditBuilds::default() };
        assert!(matches!(
            edit(State(state.clone()), CurrentUser(admin.clone()), Json(bad)).await,
            Err(ApiError::BadRequest(_))
        ));
        let form = EditBuilds { on: Some(false), unused_days: Some(30), limit_gb: Some(50) };
        let set = edit(State(state.clone()), CurrentUser(admin.clone()), Json(form)).await.unwrap().0;
        assert_eq!((set.on, set.unused_days, set.limit_gb), (false, 30, 50));
        let cleaned = clean_now(State(state.clone()), CurrentUser(admin.clone())).await.unwrap().0;
        let last = cleaned.last.unwrap();
        assert!(last.asked && last.freed > 0 && !last.updates);
        assert_eq!(cleaned.size, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
