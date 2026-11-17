//! Each channel's own directory in the workspace, `channels/<slug>/` in the data folder (`Layout::channel`), meant to
//! hold everything about the channel outside the database, and in it the channel's data folder, `data/`
//! (`Layout::channel_data`): the place for its large, changing files that do not belong in git (training runs, model
//! binaries, logs, datasets), never committed.
//!
//! It is made when first used. The agent's container has it beside the channel's copy, as `/workspace/<copy>.data` (see
//! `work::view`), written to when the person asking may change the channel (they are in it, or the admin), read only
//! when they are in it all the same, and not at all for anyone else (see `access`); the server's own programs read and
//! write it where it is. The channel's people see
//! it in its Files, read only (its folders and files, with their sizes and dates, a file downloaded), and its size in
//! its settings, where the admin also sees where it is. It is in Polybius's backups. Archiving the channel keeps it;
//! deleting the channel removes it.
//!
//! The agent writes there while people read it, so the server never follows a link in it: each folder and file is
//! opened from the one holding it, refusing links (`open_folder`, `child_file`), and links are not listed.

use polybius_protocol::words::words;
use std::{
    collections::HashMap,
    ffi::{CString, OsStr, OsString},
    fs::File,
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path as FsPath, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant, UNIX_EPOCH},
};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use polybius_protocol::{Channel, ChannelKind, DataEntry, DataFolder, DataListing, Id, MAX_DATA_ENTRIES, User};
use serde::Deserialize;

use crate::{
    AppState,
    agent_access::Mount,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    layout::Layout,
};

/// The folder of the channels' own directories, in the data folder.
pub const CHANNELS: &str = "channels";
/// A channel's data folder, in its own directory.
pub const DATA: &str = "data";
/// How deep the server goes into a data folder to measure it or back it up.
const DEEPEST: usize = 64;
/// How long a data folder's measure stays good.
const MEASURE_LASTS: Duration = Duration::from_secs(30);

/// The folder name a channel's slug gives, if it can name one (every slug made from a display name can).
fn folder_name(slug: &str) -> Option<&str> {
    let fits = !slug.is_empty() && !slug.starts_with('.') && !slug.contains(['/', '\0']) && slug.len() <= 255;
    fits.then_some(slug)
}

/// A channel's own directory in the workspace laid out in one data folder, `data` (see `Layout::channel`):
/// `channels/<slug>/` there, meant to hold everything about it outside the database. None for a direct conversation. (A
/// slug that could not name a folder, from before slugs were made from names, gives the channel's number instead.)
pub fn channel_folder(data: &FsPath, channel: &Channel) -> Option<PathBuf> {
    if channel.kind != ChannelKind::Channel {
        return None;
    }
    let name = folder_name(&channel.name).map_or_else(|| channel.id.to_string(), str::to_owned);
    Some(data.join(CHANNELS).join(name))
}

/// Makes a channel's data folder, if it is not there yet (every folder from the workspace's down made real: see
/// `work::real_folders`).
pub fn ready(layout: &Layout, channel: &Channel) -> Result<PathBuf, String> {
    let folder = layout.channel_data(channel).ok_or("a direct conversation has no data folder")?;
    crate::work::real_folders(layout.root(), &folder)?;
    Ok(folder)
}

/// Whether a channel's data folder is there (a folder, not a link).
fn there(folder: &FsPath) -> bool {
    std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir())
}

/// How the agent's container has a channel's data folder for a request by `asker`: written to (`Some(true)`) when they
/// may change the channel (`may_change`: they are in it, or the admin), read only when they are in it all the same,
/// and not at all when they are not in it.
pub fn access(channel: &Channel, asker: &User, may_change: bool) -> Option<bool> {
    if may_change {
        Some(true)
    } else if channel.members.contains(&asker.id) {
        Some(false)
    } else {
        None
    }
}

/// The data folders bound into the agent's container for a request by `asker`, among the channels it is given
/// (`given`, each with whether it may change it), each with its channel (see `access`): made first when written to,
/// and left out when read only and not there yet, or when it cannot be made.
pub fn mounts(layout: &Layout, asker: &User, given: &[(Channel, bool)]) -> Vec<(Channel, Mount)> {
    let mut found = Vec::new();
    for (channel, may_change) in given {
        let Some(writable) = access(channel, asker, *may_change) else { continue };
        let path = match writable {
            true => match ready(layout, channel) {
                Ok(path) => path,
                Err(problem) => {
                    tracing::warn!("The data folder of channel {} could not be made: {problem}", channel.id);
                    continue;
                }
            },
            false => match layout.channel_data(channel).filter(|f| there(f)) {
                Some(path) => path,
                None => continue,
            },
        };
        found.push((channel.clone(), Mount { path, writable }));
    }
    found
}

/// What the agent is told of the data folders bound into its container (`mounts`, see above), each where its
/// container shows it (`shown`).
pub fn told(mounts: &[(Channel, Mount)], shown: impl Fn(&Channel) -> PathBuf) -> String {
    if mounts.is_empty() {
        return String::new();
    }
    let listed: Vec<String> = mounts
        .iter()
        .map(|(channel, mount)| {
            let how = if mount.writable { "read and write" } else { "read only" };
            format!("- #{}: {} ({how})", channel.name, shown(channel).display())
        })
        .collect();
    format!(
        "\n\nEach channel's data folder is the place for its large, changing files that do not belong in git (training \
         runs, model binaries, logs, datasets): outside its repository, never committed, kept in Polybius's backups, and \
         shown to the channel's people, read only, in its Files. What you change there is not undone, and other programs \
         on the server may read it. Yours for this request:\n{}",
        listed.join("\n")
    )
}

/// Removes a deleted channel's data folder (nothing in it followed through a link), and its own directory with it once
/// that holds nothing more.
pub async fn forget(layout: &Layout, channel: &Channel) {
    let (Some(own), Some(folder)) = (layout.channel(channel), layout.channel_data(channel)) else { return };
    if let Ok(meta) = tokio::fs::symlink_metadata(&folder).await {
        let removed =
            if meta.is_dir() { tokio::fs::remove_dir_all(&folder).await } else { tokio::fs::remove_file(&folder).await };
        if let Err(e) = removed {
            tracing::error!("The data folder of the deleted channel {} could not be removed: {e}", channel.id);
        }
    }
    // (Kept if anything else is in it.)
    let _ = tokio::fs::remove_dir(&own).await;
}

// ---------------------------------------------------------------------------------------------------------------------
// Reading a data folder, never through a link.

/// The flags every opening takes: read only, never through a link, never as the controlling terminal.
const OPENING: libc::c_int = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NOCTTY;

/// Opens `name` in the folder `dir` with `flags` (and those of every opening).
fn open_in(dir: &File, name: &OsStr, flags: libc::c_int) -> std::io::Result<File> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(std::io::Error::from_raw_os_error(libc::ENOENT));
    }
    let name = CString::new(name.as_bytes()).map_err(|_| std::io::Error::from_raw_os_error(libc::ENOENT))?;
    // SAFETY: `dir` is an open folder, and `name` a string ended by a zero byte, both alive for the call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), OPENING | flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened, and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Opens the folder `name` in the folder `dir`, never through a link.
pub(crate) fn child_folder(dir: &File, name: &OsStr) -> std::io::Result<File> {
    open_in(dir, name, libc::O_DIRECTORY)
}

/// Opens the file `name` in the folder `dir`, never through a link (and without waiting, should it be a pipe): refused
/// unless it is a plain file.
pub(crate) fn child_file(dir: &File, name: &OsStr) -> std::io::Result<File> {
    let file = open_in(dir, name, libc::O_NONBLOCK)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::from_raw_os_error(libc::EISDIR));
    }
    Ok(file)
}

/// Opens the folder `root` itself (not through a link), then `parts` below it, one at a time, never through a link.
pub(crate) fn open_folder(root: &FsPath, parts: &[String]) -> std::io::Result<File> {
    let mut at = std::fs::OpenOptions::new().read(true).custom_flags(OPENING | libc::O_DIRECTORY).open(root)?;
    for part in parts {
        at = child_folder(&at, OsStr::new(part))?;
    }
    Ok(at)
}

/// What the folder opened `dir` holds: each entry's name and what it is, links not followed (as themselves).
pub(crate) fn entries(dir: &File) -> std::io::Result<Vec<(OsString, std::fs::Metadata)>> {
    // (The folder opened, by its descriptor; each entry is looked at from it, never following a link.)
    let listed = std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?;
    Ok(listed.flatten().filter_map(|entry| entry.metadata().ok().map(|meta| (entry.file_name(), meta))).collect())
}

/// What the files in the folder opened `dir` weigh, and how many there are, added to `total`, folders within it
/// included (`depth`: how deep it is). What cannot be read is left out.
fn measure(dir: &File, depth: usize, total: &mut Measure) {
    let Ok(listed) = entries(dir) else { return };
    for (name, meta) in listed {
        if meta.is_file() {
            total.0 += meta.len();
            total.1 += 1;
        } else if meta.is_dir()
            && depth < DEEPEST
            && let Ok(child) = child_folder(dir, &name)
        {
            measure(&child, depth + 1, total);
        }
    }
}

/// A data folder's measure: what its files weigh, and how many there are.
type Measure = (u64, u64);

/// The data folders' measures lately made, by folder: when, and what.
static MEASURES: LazyLock<Mutex<HashMap<PathBuf, (Instant, Measure)>>> = LazyLock::new(Mutex::default);

/// What a data folder's files weigh, and how many there are (measured again once `MEASURE_LASTS` has passed).
async fn measured(folder: PathBuf) -> Measure {
    let kept = MEASURES.lock().unwrap_or_else(PoisonError::into_inner).get(&folder).copied();
    if let Some((at, measure)) = kept
        && at.elapsed() < MEASURE_LASTS
    {
        return measure;
    }
    let path = folder.clone();
    let measure = tokio::task::spawn_blocking(move || {
        let mut total = (0, 0);
        if let Ok(root) = open_folder(&path, &[]) {
            measure(&root, 0, &mut total);
        }
        total
    })
    .await
    .unwrap_or_default();
    let mut measures = MEASURES.lock().unwrap_or_else(PoisonError::into_inner);
    measures.retain(|_, (at, _)| at.elapsed() < MEASURE_LASTS);
    measures.insert(folder, (Instant::now(), measure));
    measure
}

/// A path in a data folder (`/` between names), as its names: none of them `.` or `..`.
fn parts_of(path: &str) -> ApiResult<Vec<String>> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .map(|part| match part {
            "." | ".." => Err(ApiError::BadRequest("A path in the data folder never goes up.".into())),
            part if part.contains('\0') => Err(ApiError::BadRequest("A path in the data folder has no such character.".into())),
            part => Ok(part.to_owned()),
        })
        .collect()
}

/// When something was changed last, in milliseconds since 1970.
fn modified(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// What the folder `parts` of the data folder `root` holds: its folders, then its files, by name (links and the like
/// left out), `MAX_DATA_ENTRIES` at most.
fn listing(root: &FsPath, parts: &[String]) -> std::io::Result<DataListing> {
    let dir = open_folder(root, parts)?;
    let mut entries: Vec<DataEntry> = entries(&dir)?
        .into_iter()
        .filter(|(_, meta)| meta.is_dir() || meta.is_file())
        .map(|(name, meta)| DataEntry {
            name: name.to_string_lossy().into_owned(),
            folder: meta.is_dir(),
            size: if meta.is_file() { meta.len() } else { 0 },
            modified: modified(&meta),
        })
        .collect();
    entries.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase(), e.name.clone()));
    let left_out = entries.len().saturating_sub(MAX_DATA_ENTRIES) as u64;
    entries.truncate(MAX_DATA_ENTRIES);
    Ok(DataListing { entries, left_out })
}

// ---------------------------------------------------------------------------------------------------------------------
// The routes: a channel's people only.

/// The channel `id`, if `me` is in it, and its data folder.
async fn data_of(state: &AppState, id: Id, me: &User) -> ApiResult<(Channel, PathBuf)> {
    let channel = crate::chat::accessible_channel(&state.db, id, me).await?;
    let folder = state
        .layout
        .channel_data(&channel)
        .ok_or_else(|| ApiError::NotFound("A direct conversation has no data folder.".into()))?;
    Ok((channel, folder))
}

/// What an opening that failed means for the one asking: not there (or through a link), or a fault of the server.
fn not_there(path: &str, e: &std::io::Error) -> ApiError {
    match e.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::EISDIR | libc::EACCES) => {
            ApiError::NotFound(words("{path} is not in the data folder.").with("path", path))
        }
        _ => {
            tracing::error!("A data folder could not be read at {path}: {e}");
            ApiError::Internal
        }
    }
}

#[derive(Deserialize)]
pub struct DataQuery {
    #[serde(default)]
    path: String,
    /// For a file: the most it may weigh, in bytes, to be sent (a channel's page reading it asks no more than it can
    /// hold); a larger file is refused. None: any size.
    #[serde(default)]
    largest: Option<u64>,
}

/// `GET /api/channels/{id}/data`: a channel's data folder: whether it is there, what its files weigh and how many there
/// are, and where it is, for an admin.
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<DataFolder>> {
    let (_, folder) = data_of(&state, id, &me).await?;
    let exists = there(&folder);
    let (size, files) = if exists { measured(folder.clone()).await } else { (0, 0) };
    let standing = crate::access::standing(&state.db, &me).await?;
    let shown = polybius_protocol::access::may(&standing, polybius_protocol::access::Act::SeeServerPaths, None);
    let path = if shown { folder.display().to_string() } else { String::new() };
    Ok(Json(DataFolder { path, exists, size, files }))
}

/// `GET /api/channels/{id}/data/list?path=`: what a folder of a channel's data folder holds (its top, by default).
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Query(query): Query<DataQuery>,
) -> ApiResult<Json<DataListing>> {
    let (_, folder) = data_of(&state, id, &me).await?;
    let parts = parts_of(&query.path)?;
    if parts.is_empty() && !there(&folder) {
        return Ok(Json(DataListing::default()));
    }
    let listed = tokio::task::spawn_blocking(move || listing(&folder, &parts)).await.map_err(|_| ApiError::Internal)?;
    listed.map(Json).map_err(|e| not_there(&query.path, &e))
}

/// `GET /api/channels/{id}/data/file?path=&largest=`: a file of a channel's data folder, downloaded as it is then,
/// however large, unless `largest` says the most it may weigh.
pub async fn file(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Query(query): Query<DataQuery>,
) -> ApiResult<Response> {
    let (_, folder) = data_of(&state, id, &me).await?;
    let mut parts = parts_of(&query.path)?;
    let name = parts.pop().ok_or_else(|| ApiError::NotFound("Name a file of the data folder.".into()))?;
    let opened = {
        let name = name.clone();
        tokio::task::spawn_blocking(move || child_file(&open_folder(&folder, &parts)?, OsStr::new(&name)))
            .await
            .map_err(|_| ApiError::Internal)?
    };
    let file = opened.map_err(|e| not_there(&query.path, &e))?;
    if let Some(largest) = query.largest {
        let size = file.metadata().map_err(|e| not_there(&query.path, &e))?.len();
        if size > largest {
            return Err(ApiError::BadRequest(
                words("{path} is too large to read here: {size} bytes, more than {largest}.")
                    .with("path", &query.path)
                    .with("size", size)
                    .with("largest", largest),
            ));
        }
    }
    // Read in pieces as it is sent, never whole in memory.
    let chunks = futures_util::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let read = tokio::task::spawn_blocking(move || {
            let mut piece = vec![0u8; 256 * 1024];
            let read = file.read(&mut piece).map(|n| {
                piece.truncate(n);
                piece
            });
            (read, file)
        })
        .await;
        match read {
            Ok((Ok(piece), _)) if piece.is_empty() => None,
            Ok((Ok(piece), file)) => Some((Ok(axum::body::Bytes::from(piece)), Some(file))),
            Ok((Err(e), _)) => Some((Err(e), None)),
            Err(_) => Some((Err(std::io::Error::other("the file could not be read")), None)),
        }
    });
    let mut response = Body::from_stream(chunks).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_DISPOSITION, crate::files::disposition(false, &name));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(crate::files::SANDBOX));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data folder to read: folders and files, a link to a folder outside and one to a file outside.
    fn filled(root: &FsPath) -> PathBuf {
        let folder = root.join("channels/general/data");
        std::fs::create_dir_all(folder.join("runs/b3")).unwrap();
        std::fs::create_dir_all(folder.join("Models")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(folder.join("runs/b3/loss.log"), b"0.5\n0.4\n").unwrap();
        std::fs::write(folder.join("notes.txt"), b"hi").unwrap();
        std::fs::write(folder.join("Models/unit.genes"), vec![7u8; 1000]).unwrap();
        std::fs::write(root.join("outside/secret"), b"keys").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), folder.join("away")).unwrap();
        std::os::unix::fs::symlink(root.join("outside/secret"), folder.join("runs/secret")).unwrap();
        folder
    }

    #[tokio::test]
    async fn each_channel_has_its_own_folder_and_its_data_in_it() {
        let (state, data, users) = crate::agent_tools::tests::workspace("channel-data").await;
        let channels = crate::chat::all_channels(&state.db).await.unwrap();
        let general = channels.iter().find(|c| c.name == "general").unwrap().clone();
        assert_eq!(channel_folder(&data, &general), Some(data.join("channels/general")));
        assert_eq!(state.layout.channel_data(&general), Some(data.join("channels/general/data")));
        let direct = crate::chat::channel_by_id(&state.db, 4).await.unwrap().unwrap();
        assert_eq!(state.layout.channel_data(&direct), None, "a direct conversation has none");
        let odd = Channel { name: "../up".into(), ..general.clone() };
        assert_eq!(channel_folder(&data, &odd), Some(data.join("channels").join(general.id.to_string())));
        // Made when first used, as a real folder: a link left in the way is taken away, never followed.
        std::fs::create_dir_all(data.join("channels")).unwrap();
        std::os::unix::fs::symlink(std::env::temp_dir(), data.join("channels/general")).unwrap();
        assert_eq!(ready(&state.layout, &general), Ok(data.join("channels/general/data")));
        assert!(std::fs::symlink_metadata(data.join("channels/general")).unwrap().is_dir());
        // Who gets it: written to for those who may change it, read only for its other people, nothing for the rest.
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        assert_eq!(access(&general, ada, true), Some(true));
        assert_eq!(access(&general, bo, true), Some(true));
        assert_eq!(access(&general, bo, false), Some(false));
        assert_eq!(access(&general, cy, false), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_container_gets_the_data_of_the_askers_channels() {
        let (state, data, users) = crate::agent_tools::tests::workspace("data-mounts").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let given = |asker: &User| {
            let (state, asker) = (state.clone(), asker.clone());
            async move { crate::work::copied_channels(&state, &asker).await.unwrap() }
        };
        let shown = |mounts: Vec<(Channel, Mount)>| -> Vec<(String, bool)> {
            let mut shown: Vec<(String, bool)> = mounts.into_iter().map(|(c, m)| (c.name, m.writable)).collect();
            shown.sort();
            shown
        };
        // The admin's request: every channel's, written to, made as needed.
        let all = mounts(&state.layout, ada, &given(ada).await);
        for (channel, mount) in &all {
            assert_eq!(mount.path, data.join("channels").join(&channel.name).join("data"));
            assert!(mount.path.is_dir());
        }
        assert_eq!(shown(all), [("design".into(), true), ("general".into(), true), ("team".into(), true)]);
        // A member's: only the channels they are in (the agent may read the others, never their data).
        crate::db::set_setting(&state.db, crate::space::AGENT_READS_OWN, Some("0")).await.unwrap();
        assert_eq!(given(bo).await.len(), 3, "it reads every channel");
        assert_eq!(shown(mounts(&state.layout, bo, &given(bo).await)), [("general".into(), true), ("team".into(), true)]);
        assert_eq!(shown(mounts(&state.layout, cy, &given(cy).await)), [("design".into(), true), ("team".into(), true)]);
        // In a channel without the right to change it (not a rule Polybius has yet), read only, and only once made.
        let team: Vec<(Channel, bool)> = given(cy).await.into_iter().map(|(c, _)| (c, false)).collect();
        assert_eq!(shown(mounts(&state.layout, cy, &team)), [("design".into(), false), ("team".into(), false)]);
        let told = told(&mounts(&state.layout, bo, &given(bo).await), |c| PathBuf::from(format!("/workspace/{}.data", c.name)));
        assert!(told.contains("#general: /workspace/general.data (read and write)") && !told.contains("#design"), "{told}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_data_folder_is_read_without_following_links() {
        let root = std::env::temp_dir().join(format!("polybius-data-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = filled(&root);
        let names = |listing: DataListing| -> Vec<(String, bool, u64)> {
            listing.entries.into_iter().map(|e| (e.name, e.folder, e.size)).collect()
        };
        // Folders first, then files, by name; links are not listed.
        assert_eq!(
            names(listing(&folder, &[]).unwrap()),
            [("Models".into(), true, 0), ("runs".into(), true, 0), ("notes.txt".into(), false, 2)]
        );
        assert_eq!(names(listing(&folder, &["runs".into()]).unwrap()), [("b3".into(), true, 0)]);
        let log = &listing(&folder, &["runs".into(), "b3".into()]).unwrap().entries[0];
        assert!(log.modified > 0);
        // Never through a link, to a folder or a file.
        let refused = |e: std::io::Error| e.raw_os_error();
        // (A link opened as a folder is refused as no folder, as a file as a link.)
        assert_eq!(listing(&folder, &["away".into()]).map_err(refused).unwrap_err(), Some(libc::ENOTDIR));
        let runs = open_folder(&folder, &["runs".into()]).unwrap();
        assert_eq!(child_file(&runs, OsStr::new("secret")).map_err(refused).unwrap_err(), Some(libc::ELOOP));
        assert!(child_file(&runs, OsStr::new("..")).is_err());
        assert!(child_file(&runs, OsStr::new("b3")).is_err(), "a folder is no file");
        let mut text = String::new();
        let notes = child_file(&open_folder(&folder, &[]).unwrap(), OsStr::new("notes.txt")).unwrap();
        std::io::BufReader::new(notes).read_to_string(&mut text).unwrap();
        assert_eq!(text, "hi");
        // Its measure counts its own files only.
        let mut total = (0, 0);
        measure(&open_folder(&folder, &[]).unwrap(), 0, &mut total);
        assert_eq!(total, (2 + 1000 + 8, 3));
        // A path never goes up.
        assert!(parts_of("runs/../..").is_err());
        assert_eq!(parts_of("/runs//b3/").unwrap(), ["runs", "b3"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_channels_people_read_its_data_and_download_its_files() {
        let (state, data, users) = crate::agent_tools::tests::workspace("data-routes").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let general = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let get = |who: &User| view(State(state.clone()), CurrentUser(who.clone()), Path(general.id));
        let list_at = |who: &User, path: &str| {
            let query = Query(DataQuery { path: path.to_owned(), largest: None });
            list(State(state.clone()), CurrentUser(who.clone()), Path(general.id), query)
        };
        let download_at_most = |who: &User, path: &str, largest: Option<u64>| {
            let query = Query(DataQuery { path: path.to_owned(), largest });
            file(State(state.clone()), CurrentUser(who.clone()), Path(general.id), query)
        };
        let download = |who: &User, path: &str| download_at_most(who, path, None);
        // Not there yet: nothing in it, and nothing to list.
        let none = get(bo).await.unwrap().0;
        assert!(!none.exists && none.size == 0 && none.path.is_empty());
        assert!(list_at(bo, "").await.unwrap().0.entries.is_empty());
        let folder = filled(&data);
        // Its people only; where it is, for the admin only.
        assert!(matches!(get(cy).await, Err(ApiError::NotFound(_))));
        assert!(matches!(list_at(cy, "").await, Err(ApiError::NotFound(_))));
        assert!(matches!(download(cy, "notes.txt").await, Err(ApiError::NotFound(_))));
        let seen = get(bo).await.unwrap().0;
        assert_eq!((seen.exists, seen.size, seen.files, seen.path.as_str()), (true, 1010, 3, ""));
        assert_eq!(get(ada).await.unwrap().0.path, folder.display().to_string());
        assert_eq!(list_at(bo, "runs/b3").await.unwrap().0.entries[0].name, "loss.log");
        assert!(matches!(list_at(bo, "away").await, Err(ApiError::NotFound(_))));
        assert!(matches!(list_at(bo, "../..").await, Err(ApiError::BadRequest(_))));
        // A file downloads whole; a link or a folder does not.
        let response = download(bo, "runs/b3/loss.log").await.unwrap();
        assert!(response.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment"));
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], b"0.5\n0.4\n");
        let big = axum::body::to_bytes(download(bo, "Models/unit.genes").await.unwrap().into_body(), usize::MAX).await;
        assert_eq!(big.unwrap().len(), 1000);
        assert!(matches!(download(bo, "runs/secret").await, Err(ApiError::NotFound(_))));
        assert!(matches!(download(bo, "away/secret").await, Err(ApiError::NotFound(_))));
        assert!(matches!(download(bo, "runs").await, Err(ApiError::NotFound(_))));
        // Asked for no more than it can hold (a page reading it), a file larger is refused, one as large is sent.
        let refused = download_at_most(bo, "Models/unit.genes", Some(999)).await;
        assert!(
            matches!(&refused, Err(ApiError::BadRequest(e)) if e.english().contains("1000 bytes")),
            "{:?}",
            refused.as_ref().err().map(ToString::to_string)
        );
        let sent = download_at_most(bo, "Models/unit.genes", Some(1000)).await.unwrap();
        assert_eq!(axum::body::to_bytes(sent.into_body(), usize::MAX).await.unwrap().len(), 1000);
        assert!(matches!(download_at_most(cy, "notes.txt", Some(10)).await, Err(ApiError::NotFound(_))));
        // Archived, it stays; deleted, it goes, and its channel's own folder with it.
        crate::archive::archive(&state, ada, general.id).await.unwrap();
        assert!(folder.is_dir());
        crate::archive::delete(&state, ada, general.id).await.unwrap();
        assert!(!data.join("channels/general").exists());
        assert!(data.join("outside/secret").exists(), "nothing was followed");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
