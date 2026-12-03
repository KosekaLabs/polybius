//! A conversation's files. Every conversation is a git repository on the server (`repos.rs`), and its files are what is
//! tracked on its main branch (where `HEAD` points, whatever it is called). The Files pane reads them from git and
//! changes them by commits, each by whoever made it, written without a working tree under the repository's lock: a
//! folder made (git keeps no empty folder: a hidden `.keep` file holds it), an entry moved or deleted, a file
//! uploaded. These commits are not said in the conversation; they show in the history.
//!
//! A note or a whiteboard saves as one types, a second after each change: those saves go to a **draft** beside the
//! repository (what everyone opening the file then reads), and the draft becomes one commit, by its author, once the
//! file has been quiet a little while, or before anything else is committed to the repository, or when someone else
//! starts changing the file, or at the server's next start. The history reads change by change, and git stores one
//! version of the file per burst of editing, not one per second.
//!
//! The notes (notes, canvases, pages) live in the repository's `.polybius` folder, in the order people put them in by
//! dragging (`notes_order`), the same for everyone; the rest of the repository shows too when asked.
//!
//! What git does not track lives beside it in the repository's folder, under `polybius/`: the drafts, the icons people
//! give files and folders, the notes' order, and, later, the conversation itself.

use polybius_protocol::words::words;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path as FsPath, PathBuf},
    time::Duration,
};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use polybius_protocol::{Channel, Entry, EntryKind, Event, Id, MoveEntry, NewFolder, NoteContent, SaveNote, SetIcon, User};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{accessible_channel, audience},
    error::{ApiError, ApiResult, to_completion},
    repos::{Git, Identity, is_object_id},
};

/// The largest note or drawing accepted (a drawing embeds its images), and the largest read back as text.
const MAX_TEXT: usize = 50 * 1024 * 1024;
/// How long a file stays quiet before its draft is committed.
const QUIET: Duration = Duration::from_secs(30);
/// The hidden file that keeps a folder with nothing else in it.
const KEEP: &str = ".keep";

#[derive(Deserialize)]
pub struct PathQuery {
    path: String,
    #[serde(default)]
    download: bool,
}

/// A path in a conversation's files, checked: names apart by `/`, no `..`, no hidden or empty name, none of the
/// characters some systems refuse, at most 500 bytes.
fn clean_path(raw: &str) -> ApiResult<String> {
    let bad = || ApiError::BadRequest(words("The path {raw} is not valid.").with("raw", raw));
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.len() > 500 {
        return Err(bad());
    }
    for (at, name) in trimmed.split('/').enumerate() {
        // (The notes' folder, at the top, is the one hidden name allowed.)
        if !(valid_name(name) || (at == 0 && name == crate::notes_order::NOTES)) {
            return Err(bad());
        }
    }
    Ok(trimmed.to_owned())
}

/// Whether a name may be one of a path's: not empty, `..` or hidden, no space at its ends, none of the characters some
/// systems refuse, never git's own.
fn valid_name(name: &str) -> bool {
    !(name.is_empty()
        || name == ".."
        || name.starts_with('.')
        || name.trim() != name
        || name.chars().any(|c| c.is_control() || "\\:*?\"<>|".contains(c))
        || crate::edits::is_git_name(name))
}

fn entry_kind(path: &str) -> EntryKind {
    match path.rsplit_once('.').map(|(_, ext)| ext.to_lowercase()).as_deref() {
        Some("md") => EntryKind::Note,
        Some("excalidraw") => EntryKind::Drawing,
        Some("pdf") => EntryKind::Pdf,
        Some("html" | "htm") => EntryKind::Page,
        _ => EntryKind::File,
    }
}

/// Whether a file opens as text to be read and changed in Polybius: a note, a page or a drawing.
fn opens_as_text(path: &str) -> bool {
    matches!(entry_kind(path), EntryKind::Note | EntryKind::Page | EntryKind::Drawing)
}

/// Whether a path is hidden: one of its names begins with a dot (`.keep`, `.github/…`).
fn is_hidden(path: &str) -> bool {
    path.split('/').enumerate().any(|(at, name)| name.starts_with('.') && !(at == 0 && name == crate::notes_order::NOTES))
}

/// The folders a path is in, the nearest first (the top left out).
fn folders_of(path: &str) -> impl Iterator<Item = &str> {
    let mut rest = path;
    std::iter::from_fn(move || {
        let (folder, _) = rest.rsplit_once('/')?;
        rest = folder;
        Some(folder)
    })
}

/// The conversation (if one may reach it) and its repository, made if it is not there yet.
async fn files_of(state: &AppState, id: Id, me: &User) -> ApiResult<(Channel, PathBuf)> {
    let channel = accessible_channel(&state.db, id, me).await?;
    if channel.kind == polybius_protocol::ChannelKind::Direct {
        return Err(ApiError::NotFound("A direct conversation has no files.".into()));
    }
    state.git.available()?;
    let repo = state.git.path_of(id);
    if !repo.exists() {
        crate::repos::establish(state, id).await?;
    }
    Ok((channel, repo))
}

/// The main branch (`refs/heads/…`, where `HEAD` points) and its commit (none while the repository is empty).
async fn main_branch(git: &Git, repo: &FsPath) -> ApiResult<(String, Option<String>)> {
    let head = git.run(repo, &["symbolic-ref", "--quiet", "HEAD"], None, 1024).await?;
    let branch = head.text().trim().to_owned();
    if !head.ok || !branch.starts_with("refs/heads/") {
        tracing::error!("A repository's HEAD is not a branch: {}", head.stderr);
        return Err(ApiError::Internal);
    }
    let tip = git.run(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], None, 1024).await?;
    let tip = tip.text().trim().to_owned();
    Ok((branch, is_object_id(&tip).then_some(tip)))
}

/// An entry of a commit's tree: its mode, its kind (`blob`, `tree`, `commit`), its object and its size.
#[derive(Clone, Debug)]
struct Item {
    mode: String,
    kind: String,
    object: String,
    size: i64,
}

fn parse_item(line: &str) -> Option<(String, Item)> {
    let (meta, path) = line.split_once('\t')?;
    let mut meta = meta.split_whitespace();
    let (mode, kind, object, size) = (meta.next()?, meta.next()?, meta.next()?, meta.next()?);
    Some((
        path.to_owned(),
        Item { mode: mode.into(), kind: kind.into(), object: object.into(), size: size.parse().unwrap_or(0) },
    ))
}

/// Everything in a commit's tree, folders included, by path.
async fn items(git: &Git, repo: &FsPath, commit: Option<&str>) -> ApiResult<BTreeMap<String, Item>> {
    let Some(commit) = commit else { return Ok(BTreeMap::new()) };
    let ran = git.run(repo, &["ls-tree", "-r", "-t", "-z", "--long", commit], None, 64 * 1024 * 1024).await?;
    if !ran.ok || ran.truncated {
        tracing::error!("git ls-tree failed: {}", ran.stderr);
        return Err(ApiError::Internal);
    }
    Ok(ran.text().split('\0').filter_map(parse_item).collect())
}

/// One entry of a commit's tree, if it is there.
async fn item(git: &Git, repo: &FsPath, commit: Option<&str>, path: &str) -> ApiResult<Option<Item>> {
    let Some(commit) = commit else { return Ok(None) };
    let ran = git.run(repo, &["ls-tree", "-z", "--long", "--full-tree", commit, "--", path], None, 64 * 1024).await?;
    Ok(ran.text().split('\0').filter_map(parse_item).find(|(found, _)| found == path).map(|(_, item)| item))
}

/// The repository's lock (no other change to it meanwhile), waited for at most a little while.
async fn locked(state: &AppState, id: Id) -> ApiResult<OwnedMutexGuard<()>> {
    let lock = state.git.push_lock(id);
    tokio::time::timeout(Duration::from_secs(30), lock.lock_owned())
        .await
        .map_err(|_| ApiError::Conflict("Someone is changing these files: try again in a moment.".into()))
}

/// The commit of a change on the main branch, found at `tip`: `removed` taken out, `added` (mode, object, path) put
/// in, by `identity`, with `message`; none if nothing changes.
pub(crate) async fn make_commit(
    git: &Git,
    repo: &FsPath,
    tip: Option<&str>,
    removed: &[&String],
    added: &[(String, String, &String)],
    message: &str,
    identity: &Identity,
) -> ApiResult<Option<String>> {
    let tree = crate::edits::tree_with(git, repo, tip, removed, added).await?;
    if let Some(tip) = tip
        && git.tree_of(repo, tip).await.as_deref() == Some(tree.as_str())
    {
        return Ok(None);
    }
    let mut args = vec!["commit-tree", tree.as_str()];
    if let Some(tip) = tip {
        args.extend(["-p", tip]);
    }
    let made = git.run_as(repo, &args, Some(format!("{message}\n").into_bytes()), 1024, Some(identity)).await?;
    let commit = made.text().trim().to_owned();
    if !made.ok || !is_object_id(&commit) {
        tracing::error!("git commit-tree failed: {}", made.stderr);
        return Err(ApiError::Internal);
    }
    Ok(Some(commit))
}

/// Commits a change to the main branch, found at `tip` (see `make_commit`), moving the branch only from there.
/// Answers the branch's commit after it (the tip itself if nothing changed).
#[allow(clippy::too_many_arguments)]
async fn commit_change(
    git: &Git,
    repo: &FsPath,
    branch: &str,
    tip: Option<&str>,
    removed: &[&String],
    added: &[(String, String, &String)],
    message: &str,
    identity: &Identity,
) -> ApiResult<String> {
    let Some(commit) = make_commit(git, repo, tip, removed, added, message, identity).await? else {
        return Ok(tip.unwrap_or_default().to_owned());
    };
    // The branch moves only from where the change was made (an empty value: it must not exist yet).
    let moved = git
        .run_as(repo, &["update-ref", "-m", message, branch, &commit, tip.unwrap_or("")], None, 1024, Some(identity))
        .await?;
    if !moved.ok {
        tracing::warn!("git update-ref failed: {}", moved.stderr);
        return Err(ApiError::Conflict("These files changed meanwhile: try again.".into()));
    }
    Ok(commit)
}

/// The mode of `path` at `commit` (`100644`, `100755`…), if it is there.
pub(crate) async fn mode_of(git: &Git, repo: &FsPath, commit: &str, path: &str) -> ApiResult<Option<String>> {
    Ok(item(git, repo, Some(commit), path).await?.map(|i| i.mode))
}

/// Commits `added` (mode, object, path) onto `branch` (a full ref), found at `tip`, moving it only from there (see
/// `commit_change`). Answers the branch's commit after it.
pub(crate) async fn commit_on(
    git: &Git,
    repo: &FsPath,
    branch: &str,
    tip: &str,
    added: &[(String, String, &String)],
    message: &str,
    identity: &Identity,
) -> ApiResult<String> {
    commit_change(git, repo, branch, Some(tip), &[], added, message, identity).await
}

/// The `.keep` files the folders a change empties need, so they stay (those `gone` itself, and under it, aside): every
/// file of the tree, less those removed, plus those added, must leave something in each folder a removed path was in.
fn keeps_needed(all: &BTreeMap<String, Item>, removed: &[&String], added: &[&String], gone: Option<&str>) -> Vec<String> {
    let removed: HashSet<&str> = removed.iter().map(|p| p.as_str()).collect();
    let mut remaining: Vec<String> = all
        .iter()
        .filter(|(path, item)| item.kind != "tree" && !removed.contains(path.as_str()))
        .map(|(path, _)| path.clone())
        .chain(added.iter().map(|p| (*p).clone()))
        .collect();
    let mut folders: Vec<&str> = removed.iter().flat_map(|p| folders_of(p)).collect();
    folders.sort_by_key(|f| std::cmp::Reverse(f.matches('/').count()));
    folders.dedup();
    let mut keeps = Vec::new();
    for folder in folders {
        if gone.is_some_and(|g| folder == g || folder.starts_with(&format!("{g}/"))) {
            continue;
        }
        let under = format!("{folder}/");
        if !remaining.iter().any(|p| p.starts_with(&under)) {
            let keep = format!("{folder}/{KEEP}");
            remaining.push(keep.clone());
            keeps.push(keep);
        }
    }
    keeps
}

fn changed(state: &AppState, channel: &Channel, path: &str, content: bool) {
    state.live.send(audience(channel), Event::FolderChanged { channel_id: channel.id, path: path.to_owned(), content });
}

/// A note's or a whiteboard's text not committed yet: what it is now, its version, and who wrote it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Draft {
    path: String,
    content: String,
    version: String,
    /// (As a version before people had identifiers wrote it, too.)
    #[serde(deserialize_with = "polybius_protocol::id::user_as_kept")]
    user_id: Id,
    author: String,
    address: String,
}

fn drafts_folder(repo: &FsPath) -> PathBuf {
    repo.join("polybius").join("drafts")
}

fn draft_file(repo: &FsPath, path: &str) -> PathBuf {
    drafts_folder(repo).join(format!("{}.json", crate::ids::sha256_hex(path)))
}

/// A draft's version: its text's own (never one of git's ids, which are a committed file's versions).
fn draft_version(content: &str) -> String {
    format!("draft-{}", crate::ids::sha256_hex(content))
}

async fn read_draft(repo: &FsPath, path: &str) -> Option<Draft> {
    let bytes = tokio::fs::read(draft_file(repo, path)).await.ok()?;
    serde_json::from_slice::<Draft>(&bytes).ok().filter(|d| d.path == path)
}

async fn write_draft(repo: &FsPath, draft: &Draft) -> ApiResult<()> {
    let folder = drafts_folder(repo);
    tokio::fs::create_dir_all(&folder).await.map_err(|e| internal("make the folder of drafts", &e))?;
    let temporary = folder.join(crate::files::temporary_name("draft"));
    let bytes = serde_json::to_vec(draft).map_err(|_| ApiError::Internal)?;
    tokio::fs::write(&temporary, bytes).await.map_err(|e| internal("write a draft", &e))?;
    tokio::fs::rename(&temporary, draft_file(repo, &draft.path)).await.map_err(|e| internal("save a draft", &e))
}

/// Every draft of a repository, with its file.
async fn all_drafts(repo: &FsPath) -> Vec<(PathBuf, Draft)> {
    let Ok(mut entries) = tokio::fs::read_dir(drafts_folder(repo)).await else { return Vec::new() };
    let mut drafts = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file = entry.path();
        if file.extension().is_some_and(|e| e == "json")
            && let Ok(bytes) = tokio::fs::read(&file).await
            && let Ok(draft) = serde_json::from_slice::<Draft>(&bytes)
        {
            drafts.push((file, draft));
        }
    }
    drafts
}

/// Commits a draft at the main branch's `tip`, by its author, and forgets it (the repository's lock held). Answers
/// the branch's commit after it.
async fn commit_draft(
    git: &Git,
    repo: &FsPath,
    branch: &str,
    tip: Option<&str>,
    file: &FsPath,
    draft: &Draft,
) -> ApiResult<Option<String>> {
    let existing = item(git, repo, tip, &draft.path).await?;
    let mode = match &existing {
        Some(found) if found.kind == "blob" && matches!(found.mode.as_str(), "100644" | "100755") => found.mode.clone(),
        None => "100644".to_owned(),
        Some(_) => {
            // A folder or a link took its path meanwhile: the draft cannot be written there.
            tracing::warn!("A draft of {} was dropped: something else is at its path.", draft.path);
            let _ = tokio::fs::remove_file(file).await;
            return Ok(tip.map(str::to_owned));
        }
    };
    let blob = git.write_blob(repo, draft.content.clone().into_bytes()).await?;
    let identity = Identity { name: draft.author.clone(), address: draft.address.clone() };
    let message = if existing.is_some() { format!("Update {}", draft.path) } else { format!("Add {}", draft.path) };
    let added = [(mode, blob, &draft.path)];
    let commit = commit_change(git, repo, branch, tip, &[], &added, &message, &identity).await?;
    let _ = tokio::fs::remove_file(file).await;
    Ok(Some(commit).filter(|c| !c.is_empty()))
}

/// The text of the file `path` on the channel `id`'s main branch, as committed: none if it is not there (or the
/// repository is empty, or does not exist yet), or is not a file of text.
pub(crate) async fn committed_text(state: &AppState, id: Id, path: &str) -> ApiResult<Option<String>> {
    let repo = state.git.path_of(id);
    if !repo.exists() {
        return Ok(None);
    }
    let (_, tip) = main_branch(&state.git, &repo).await?;
    text_at(&state.git, &repo, tip.as_deref(), path).await
}

/// The text of the file `path` at `commit`, if it is a file of text there.
async fn text_at(git: &Git, repo: &FsPath, commit: Option<&str>, path: &str) -> ApiResult<Option<String>> {
    let Some(found) = item(git, repo, commit, path).await? else { return Ok(None) };
    if found.kind != "blob" || !matches!(found.mode.as_str(), "100644" | "100755") {
        return Ok(None);
    }
    let read = git.run(repo, &["cat-file", "blob", &found.object], None, 1 << 20).await?;
    if !read.ok || read.truncated {
        return Ok(None);
    }
    Ok(String::from_utf8(read.stdout).ok())
}

/// Writes the file `path` on the channel `id`'s main branch as `make` makes it from its text there now (none: no such
/// file), in one commit by `identity` with `message`, under the repository's lock and after what is being written in
/// its Files pane is committed. `make` answers the text to write (none: nothing to write), or why it is not written.
/// Answers what `make` answered, with the commit when one was made.
pub(crate) async fn rewrite_text<T, E>(
    state: &AppState,
    id: Id,
    path: &str,
    message: &str,
    identity: &Identity,
    make: impl FnOnce(Option<&str>) -> Result<(T, Option<String>), E>,
) -> ApiResult<Result<(T, Option<String>), E>> {
    let _lock = locked(state, id).await?;
    let repo = state.git.path_of(id);
    if !repo.exists() {
        crate::repos::establish(state, id).await?;
    }
    flush_drafts(state, id, &repo).await?;
    let (branch, tip) = main_branch(&state.git, &repo).await?;
    let now = text_at(&state.git, &repo, tip.as_deref(), path).await?;
    let (made, text) = match make(now.as_deref()) {
        Ok(made) => made,
        Err(why) => return Ok(Err(why)),
    };
    let Some(text) = text else { return Ok(Ok((made, None))) };
    let blob = state.git.write_blob(&repo, text.into_bytes()).await?;
    let path = path.to_owned();
    let added = [("100644".to_owned(), blob, &path)];
    let commit = commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, message, identity).await?;
    if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, id).await {
        changed(state, &channel, &path, true);
    }
    Ok(Ok((made, Some(commit))))
}

/// Commits every draft of a conversation's repository, each by its author: before anything else is committed there
/// (the caller holds the repository's lock), so nothing written is lost or overwritten.
pub async fn flush_drafts(state: &AppState, id: Id, repo: &FsPath) -> ApiResult<()> {
    let drafts = all_drafts(repo).await;
    if drafts.is_empty() {
        return Ok(());
    }
    let (branch, mut tip) = main_branch(&state.git, repo).await?;
    let mut paths = Vec::new();
    for (file, draft) in &drafts {
        tip = commit_draft(&state.git, repo, &branch, tip.as_deref(), file, draft).await?.or(tip);
        paths.push(draft.path.clone());
    }
    if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, id).await {
        for path in paths {
            changed(state, &channel, &path, true);
        }
    }
    Ok(())
}

/// Commits the draft of `path`, once the file has been quiet a while, if it is still the one at `version`.
fn commit_when_quiet(state: AppState, id: Id, path: String, version: String) {
    tokio::spawn(async move {
        tokio::time::sleep(QUIET).await;
        let Ok(_lock) = locked(&state, id).await else { return };
        let repo = state.git.path_of(id);
        let Some(draft) = read_draft(&repo, &path).await.filter(|d| d.version == version) else { return };
        let committed = async {
            let (branch, tip) = main_branch(&state.git, &repo).await?;
            commit_draft(&state.git, &repo, &branch, tip.as_deref(), &draft_file(&repo, &path), &draft).await
        };
        match committed.await {
            Ok(_) => {
                if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, id).await {
                    changed(&state, &channel, &path, true);
                }
            }
            Err(e) => tracing::error!("The draft of {path} could not be committed: {e:?}"),
        }
    });
}

/// Commits what drafts the server left when it stopped, at its start.
pub async fn flush_all_drafts(state: &AppState) {
    if state.git.available().is_err() {
        return;
    }
    for (id, repo) in state.git.repositories() {
        if all_drafts(&repo).await.is_empty() {
            continue;
        }
        let flushed = async {
            let _lock = locked(state, id).await?;
            flush_drafts(state, id, &repo).await
        };
        if let Err(e) = flushed.await {
            tracing::error!("The drafts of conversation {id} could not be committed: {e:?}");
        }
    }
}

/// The icons given to files and folders, by path, kept beside the repository (git does not track them).
fn icons_file(repo: &FsPath) -> PathBuf {
    repo.join("polybius").join("icons.json")
}

async fn read_icons(repo: &FsPath) -> BTreeMap<String, String> {
    match tokio::fs::read(icons_file(repo)).await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => BTreeMap::new(),
    }
}

async fn write_icons(repo: &FsPath, icons: &BTreeMap<String, String>) -> ApiResult<()> {
    let file = icons_file(repo);
    let folder = file.parent().ok_or(ApiError::Internal)?;
    tokio::fs::create_dir_all(folder).await.map_err(|e| internal("make the folder of icons", &e))?;
    let temporary = folder.join(crate::files::temporary_name("icons"));
    let bytes = serde_json::to_vec_pretty(icons).map_err(|_| ApiError::Internal)?;
    tokio::fs::write(&temporary, bytes).await.map_err(|e| internal("write the icons", &e))?;
    tokio::fs::rename(&temporary, &file).await.map_err(|e| internal("save the icons", &e))
}

/// The icons once `from` (a file or a folder) is moved to `to` (or deleted, with none): its own and those under it.
fn icons_moved(icons: &mut BTreeMap<String, String>, from: &str, to: Option<&str>) {
    let under = format!("{from}/");
    let moved: Vec<(String, String)> = icons
        .iter()
        .filter(|(path, _)| *path == from || path.starts_with(&under))
        .map(|(p, i)| (p.clone(), i.clone()))
        .collect();
    for (path, icon) in moved {
        icons.remove(&path);
        if let Some(to) = to {
            icons.insert(format!("{to}{}", &path[from.len()..]), icon);
        }
    }
}

/// Moves the icons along with a change already committed (a failure is told in the log: the change itself is made).
pub(crate) async fn follow_icons(repo: &FsPath, from: &str, to: Option<&str>) {
    let mut icons = read_icons(repo).await;
    let before = icons.clone();
    icons_moved(&mut icons, from, to);
    if icons != before
        && let Err(e) = write_icons(repo, &icons).await
    {
        tracing::error!("The icons of {from} could not follow it: {e:?}");
    }
}

fn internal(what: &str, error: &std::io::Error) -> ApiError {
    tracing::error!("Could not {what}: {error}");
    ApiError::Internal
}

/// `GET /api/channels/{id}/tree`: everything in the conversation's files (hidden ones aside), folders before files.
pub async fn tree(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<Json<Vec<Entry>>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, repo) = files_of(&state, id, &me).await?;
    let (_, tip) = main_branch(&state.git, &repo).await?;
    let found = items(&state.git, &repo, tip.as_deref()).await?;
    let icons = read_icons(&repo).await;
    let mut entries: Vec<Entry> = found
        .iter()
        .filter(|(path, item)| !is_hidden(path) && matches!(item.kind.as_str(), "blob" | "tree"))
        .map(|(path, item)| Entry {
            path: path.clone(),
            kind: if item.kind == "tree" { EntryKind::Folder } else { entry_kind(path) },
            size: item.size,
            icon: icons.get(path).cloned(),
        })
        .collect();
    // Depth first, each folder's folders before its files, names in order.
    entries.sort_by_cached_key(|e| {
        let names: Vec<&str> = e.path.split('/').collect();
        names
            .iter()
            .enumerate()
            .map(|(at, name)| (!(at + 1 < names.len() || e.kind == EntryKind::Folder), name.to_lowercase()))
            .collect::<Vec<_>>()
    });
    // The notes' folder in the order people gave it.
    let mut order = crate::notes_order::read(&repo).await;
    if crate::notes_order::arrange(&mut entries, &mut order)
        && let Err(e) = crate::notes_order::write(&repo, &order).await
    {
        tracing::warn!("Could not keep the order of the notes of {id}: {e}");
    }
    Ok(Json(entries))
}

/// `GET /api/channels/{id}/note?path=`: a note's, a page's or a drawing's text (its draft, if someone is writing it),
/// and its version (what a save is checked against).
pub async fn read_note(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
) -> ApiResult<Json<NoteContent>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, repo) = files_of(&state, id, &me).await?;
    let path = clean_path(&query.path)?;
    if !opens_as_text(&path) {
        return Err(ApiError::BadRequest("Only notes, pages and drawings open as text.".into()));
    }
    if let Some(draft) = read_draft(&repo, &path).await {
        return Ok(Json(NoteContent { path, content: draft.content, version: draft.version }));
    }
    let (_, tip) = main_branch(&state.git, &repo).await?;
    let not_found = || ApiError::NotFound(words("{path} does not exist.").with("path", &query.path));
    let found = item(&state.git, &repo, tip.as_deref(), &path).await?.filter(|i| i.kind == "blob").ok_or_else(not_found)?;
    if found.size > MAX_TEXT as i64 {
        return Err(ApiError::BadRequest("This file is too large to open here.".into()));
    }
    let ran = state.git.run(&repo, &["cat-file", "blob", &found.object], None, MAX_TEXT).await?;
    if !ran.ok || ran.truncated {
        return Err(not_found());
    }
    let content = String::from_utf8(ran.stdout).map_err(|_| ApiError::BadRequest("This file is not text.".into()))?;
    Ok(Json(NoteContent { path, content, version: found.object }))
}

/// `PUT /api/channels/{id}/note?path=`: saves a note, a page or a drawing. A new one is committed at once; a change to
/// one goes to its draft, committed once the file is quiet (see the module's notes). With a version, the save is refused
/// if the file changed since that version was read.
pub async fn save_note(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
    Json(form): Json<SaveNote>,
) -> ApiResult<Json<NoteContent>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let path = clean_path(&query.path)?;
        if !opens_as_text(&path) {
            return Err(ApiError::BadRequest("A note ends in .md, a page in .html, a drawing in .excalidraw.".into()));
        }
        if form.content.len() > MAX_TEXT {
            return Err(ApiError::BadRequest("This file is too large.".into()));
        }
        let _lock = locked(&state, id).await?;
        let (branch, tip) = main_branch(&state.git, &repo).await?;
        let existing = item(&state.git, &repo, tip.as_deref(), &path).await?;
        let draft = read_draft(&repo, &path).await;
        let current = draft.as_ref().map(|d| d.version.clone()).or_else(|| existing.as_ref().map(|e| e.object.clone()));
        if form.create {
            if current.is_some() {
                return Err(ApiError::Conflict(words("{path} already exists.").with("path", path)));
            }
            let blob = state.git.write_blob(&repo, form.content.clone().into_bytes()).await?;
            let identity = Identity::of(&me, &state.public_origin);
            let added = [("100644".to_owned(), blob.clone(), &path)];
            commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, &format!("Add {path}"), &identity).await?;
            changed(&state, &channel, &path, false);
            return Ok(Json(NoteContent { path, content: form.content, version: blob }));
        }
        match (&current, &form.base_version) {
            (None, _) => return Err(ApiError::NotFound(words("{path} does not exist (any more).").with("path", path))),
            // A save says which version it changes: one that says none is refused.
            (Some(_), None) => {
                return Err(ApiError::Conflict(
                    "This file changed since you opened it: reload it to see its latest version.".into(),
                ));
            }
            (Some(current), Some(base)) if current != base => {
                return Err(ApiError::Conflict(
                    "Someone else changed this file since you opened it. Reload it to see their version.".into(),
                ));
            }
            _ => {}
        }
        match &existing {
            Some(found) if found.kind == "blob" && matches!(found.mode.as_str(), "100644" | "100755") => {}
            Some(found) if found.kind == "blob" => {
                return Err(ApiError::BadRequest(words("{path} is a link: change it with git.").with("path", path)));
            }
            Some(_) => return Err(ApiError::Conflict(words("{path} is a folder.").with("path", path))),
            None => {}
        }
        // Someone else's draft of it is theirs: committed by them first, and this one starts on top.
        if let Some(theirs) = draft.filter(|d| d.user_id != me.id) {
            commit_draft(&state.git, &repo, &branch, tip.as_deref(), &draft_file(&repo, &path), &theirs).await?;
        }
        let identity = Identity::of(&me, &state.public_origin);
        let version = draft_version(&form.content);
        let draft = Draft {
            path: path.clone(),
            content: form.content.clone(),
            version: version.clone(),
            user_id: me.id,
            author: identity.name,
            address: identity.address,
        };
        write_draft(&repo, &draft).await?;
        commit_when_quiet(state.clone(), id, path.clone(), version.clone());
        changed(&state, &channel, &path, true);
        Ok(Json(NoteContent { path, content: form.content, version }))
    })
    .await
}

/// `POST /api/channels/{id}/folders`: makes a folder (held by a hidden `.keep` file until something else is in it).
pub async fn create_folder(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<NewFolder>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let path = clean_path(&form.path)?;
        let empty = state.git.write_blob(&repo, Vec::new()).await?;
        let _lock = locked(&state, id).await?;
        let (branch, tip) = main_branch(&state.git, &repo).await?;
        if item(&state.git, &repo, tip.as_deref(), &path).await?.is_some() {
            return Err(ApiError::Conflict(words("{path} already exists.").with("path", path)));
        }
        let keep = format!("{path}/{KEEP}");
        let identity = Identity::of(&me, &state.public_origin);
        let added = [("100644".to_owned(), empty, &keep)];
        commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, &format!("Add the folder {path}"), &identity)
            .await?;
        changed(&state, &channel, &path, false);
        Ok(StatusCode::CREATED)
    })
    .await
}

/// `POST /api/channels/{id}/move`: renames or moves a file or a folder (with all it holds), and its icons with it.
pub async fn move_entry(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<MoveEntry>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let (from, to) = (clean_path(&form.from)?, clean_path(&form.to)?);
        // (Only its place among the notes beside it.)
        if to == from {
            let _lock = locked(&state, id).await?;
            let mut order = crate::notes_order::read(&repo).await;
            crate::notes_order::place(&mut order, &to, form.before.as_deref());
            crate::notes_order::write(&repo, &order).await.map_err(|_| ApiError::Internal)?;
            changed(&state, &channel, &to, false);
            return Ok(StatusCode::NO_CONTENT);
        }
        if to.starts_with(&format!("{from}/")) {
            return Err(ApiError::BadRequest("A folder cannot move into itself.".into()));
        }
        let empty = state.git.write_blob(&repo, Vec::new()).await?;
        let _lock = locked(&state, id).await?;
        // What is being written goes in first, at its old path, so it moves with the rest.
        flush_drafts(&state, id, &repo).await?;
        let (branch, tip) = main_branch(&state.git, &repo).await?;
        let all = items(&state.git, &repo, tip.as_deref()).await?;
        let Some(moved) = all.get(&from) else {
            return Err(ApiError::NotFound(words("{path} does not exist.").with("path", &form.from)));
        };
        if all.contains_key(&to) {
            return Err(ApiError::Conflict(words("{path} already exists.").with("path", &form.to)));
        }
        // A file where a folder of the new path would be is refused by git (`tree_with`).
        let under = format!("{from}/");
        let files: Vec<(&String, &Item)> = if moved.kind == "tree" {
            all.iter().filter(|(p, i)| p.starts_with(&under) && i.kind != "tree").collect()
        } else {
            all.get_key_value(&from).into_iter().collect()
        };
        let new_paths: Vec<String> = files.iter().map(|(p, _)| format!("{to}{}", &p[from.len()..])).collect();
        let removed: Vec<&String> = files.iter().map(|(p, _)| *p).collect();
        let mut added: Vec<(String, String, &String)> =
            files.iter().zip(&new_paths).map(|((_, i), new)| (i.mode.clone(), i.object.clone(), new)).collect();
        // A note renamed takes its new name as its title (see `polybius_protocol::titles`), in the same commit.
        if moved.kind == "blob"
            && let Some(name) = note_name(&to)
            && note_name(&from) != Some(name)
            && let Some(first) = added.first_mut()
            && let Some(retitled) = retitled(&state.git, &repo, &first.1, name).await?
        {
            first.1 = retitled;
        }
        // The folder it leaves stays, even if this was all it held.
        let keeps = keeps_needed(&all, &removed, &new_paths.iter().collect::<Vec<_>>(), Some(&from));
        added.extend(keeps.iter().map(|k| ("100644".to_owned(), empty.clone(), k)));
        let identity = Identity::of(&me, &state.public_origin);
        let message = format!("Move {from} to {to}");
        commit_change(&state.git, &repo, &branch, tip.as_deref(), &removed, &added, &message, &identity).await?;
        follow_icons(&repo, &from, Some(&to)).await;
        let mut order = crate::notes_order::read(&repo).await;
        crate::notes_order::moved(&mut order, &from, &to);
        if form.before.is_some() {
            crate::notes_order::place(&mut order, &to, form.before.as_deref());
        }
        if let Err(e) = crate::notes_order::write(&repo, &order).await {
            tracing::warn!("Could not keep the order of the notes of {id}: {e}");
        }
        changed(&state, &channel, &from, false);
        changed(&state, &channel, &to, false);
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// A note's name (its file's, without `.md`), when `path` is a Markdown note in the notes' folder.
pub(crate) fn note_name(path: &str) -> Option<&str> {
    if !crate::notes_order::in_notes(path) {
        return None;
    }
    path.rsplit('/').next()?.strip_suffix(".md").filter(|name| !name.is_empty())
}

/// The note `object` with `name` as its title, written to the repository: none when it already has it, or is not text.
async fn retitled(git: &Git, repo: &FsPath, object: &str, name: &str) -> ApiResult<Option<String>> {
    let ran = git.run(repo, &["cat-file", "blob", object], None, MAX_TEXT).await?;
    let Ok(text) = String::from_utf8(ran.stdout) else { return Ok(None) };
    if !ran.ok || ran.truncated || polybius_protocol::titles::title(&text) == Some(name) {
        return Ok(None);
    }
    let text = polybius_protocol::titles::with_title(&text, name);
    Ok(Some(git.write_blob(repo, text.into_bytes()).await?))
}

/// `DELETE /api/channels/{id}/entry?path=`: deletes a file, or an empty folder (its history keeps it). A folder
/// holding anything but `.keep` files, hidden ones included, is not empty.
pub async fn delete_entry(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let path = clean_path(&query.path)?;
        let empty = state.git.write_blob(&repo, Vec::new()).await?;
        let _lock = locked(&state, id).await?;
        flush_drafts(&state, id, &repo).await?;
        let (branch, tip) = main_branch(&state.git, &repo).await?;
        let all = items(&state.git, &repo, tip.as_deref()).await?;
        let Some(found) = all.get(&path) else {
            return Err(ApiError::NotFound(words("{path} does not exist.").with("path", &query.path)));
        };
        let under = format!("{path}/");
        let removed: Vec<&String> = if found.kind == "tree" {
            let inside: Vec<&String> =
                all.iter().filter(|(p, i)| p.starts_with(&under) && i.kind != "tree").map(|(p, _)| p).collect();
            if inside.iter().any(|p| p.rsplit('/').next() != Some(KEEP)) {
                return Err(ApiError::Conflict("Only an empty folder can be deleted.".into()));
            }
            inside
        } else {
            all.get_key_value(&path).map(|(p, _)| p).into_iter().collect()
        };
        let keeps = keeps_needed(&all, &removed, &[], Some(&path));
        let added: Vec<(String, String, &String)> = keeps.iter().map(|k| ("100644".to_owned(), empty.clone(), k)).collect();
        let identity = Identity::of(&me, &state.public_origin);
        commit_change(&state.git, &repo, &branch, tip.as_deref(), &removed, &added, &format!("Delete {path}"), &identity)
            .await?;
        follow_icons(&repo, &path, None).await;
        changed(&state, &channel, &path, false);
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// `POST /api/channels/{id}/entry/archive?path=`: archives a file or a folder (see `archive_path`).
pub async fn archive_entry(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
) -> ApiResult<Json<polybius_protocol::Archived>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let kept = archive_path(&state, &channel, &repo, &query.path, &me, None).await?;
        Ok(Json(polybius_protocol::Archived { path: clean_path(&query.path)?, kept: kept.to_string_lossy().into_owned() }))
    })
    .await
}

/// Archives a file or a folder of `channel`'s repository, `repo`: copies it as the main branch holds it into the
/// archive (`archiving`), then takes it out of the branch in a commit by `who` (an agent says for whom, `for_whom`, in
/// the commit's message), and says so in the channel's log. Answers where it is kept. Nothing is taken out unless the
/// copy is whole; a copy whose path could not be taken out is dropped.
pub async fn archive_path(
    state: &AppState,
    channel: &Channel,
    repo: &FsPath,
    raw: &str,
    who: &User,
    for_whom: Option<&User>,
) -> ApiResult<PathBuf> {
    let path = clean_path(raw)?;
    let empty = state.git.write_blob(repo, Vec::new()).await?;
    let _lock = locked(state, channel.id).await?;
    flush_drafts(state, channel.id, repo).await?;
    let (branch, tip) = main_branch(&state.git, repo).await?;
    let all = items(&state.git, repo, tip.as_deref()).await?;
    let not_found = || ApiError::NotFound(words("{path} does not exist.").with("path", raw));
    let (Some(found), Some(tip)) = (all.get(&path), tip.as_deref()) else { return Err(not_found()) };
    let under = format!("{path}/");
    let removed: Vec<&String> = if found.kind == "tree" {
        all.iter().filter(|(p, i)| p.starts_with(&under) && i.kind != "tree").map(|(p, _)| p).collect()
    } else {
        all.get_key_value(&path).map(|(p, _)| p).into_iter().collect()
    };
    // (What git keeps of a submodule is only a commit's id: there is no file to copy.)
    let files: Vec<&String> = removed.iter().copied().filter(|p| all.get(*p).is_some_and(|i| i.kind == "blob")).collect();
    let copy = crate::archiving::copy(state, channel, repo, tip, &files).await?;
    let keeps = keeps_needed(&all, &removed, &[], Some(&path));
    let added: Vec<(String, String, &String)> = keeps.iter().map(|k| ("100644".to_owned(), empty.clone(), k)).collect();
    let author = for_whom.unwrap_or(who);
    let identity = Identity::of(author, &state.public_origin);
    let message = match for_whom {
        Some(asker) => format!("Archive {path}\n\nArchived by {} for {}.", who.display_name, asker.display_name),
        None => format!("Archive {path}"),
    };
    let committed = commit_change(&state.git, repo, &branch, Some(tip), &removed, &added, &message, &identity).await;
    let commit = match committed {
        Ok(commit) => commit,
        Err(e) => {
            copy.drop_it().await;
            return Err(e);
        }
    };
    let kept = copy.done(channel, &path, tip, &commit, who, for_whom).await?;
    follow_icons(repo, &path, None).await;
    // (The notes' order lets it go by itself: see `notes_order`.)
    changed(state, channel, &path, false);
    let by = match for_whom {
        Some(asker) => format!("{} for {}", who.display_name, asker.display_name),
        None => who.display_name.clone(),
    };
    let short = &commit[..commit.len().min(8)];
    let text = format!("**Archived `{path}`**\n\nTaken out of the repository in {short}, kept in the archive at `{}`.", kept.display());
    let entry = crate::logbook::Entry::new(crate::logbook::kind::NOTE, &by, text);
    crate::logbook::write(state, &crate::logbook::Book::Channel(channel.clone()), entry).await;
    tracing::info!("{by} archived {path} of channel {} into {}", channel.id, kept.display());
    Ok(kept)
}

/// `GET /api/channels/{id}/raw?path=&download=`: a file as committed. Images show in the page and PDFs in the
/// browser's own viewer; anything else (or anything asked with `download`) downloads, so no stored page runs on our
/// origin.
pub async fn raw(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
) -> ApiResult<Response> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, repo) = files_of(&state, id, &me).await?;
    let path = clean_path(&query.path)?;
    let (_, tip) = main_branch(&state.git, &repo).await?;
    let not_found = || ApiError::NotFound(words("{path} does not exist.").with("path", &query.path));
    let found = item(&state.git, &repo, tip.as_deref(), &path).await?.filter(|i| i.kind == "blob").ok_or_else(not_found)?;
    if found.size > crate::files::MAX_UPLOAD as i64 {
        return Err(ApiError::BadRequest("This file is too large to open here.".into()));
    }
    let ran = state.git.run(&repo, &["cat-file", "blob", &found.object], None, crate::files::MAX_UPLOAD).await?;
    if !ran.ok || ran.truncated {
        return Err(not_found());
    }
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let head = &ran.stdout[..ran.stdout.len().min(64)];
    let (content_type, shown) = match crate::profile::sniff_image(head) {
        Some(image) => (image, true),
        None if head.starts_with(b"%PDF-") => ("application/pdf", true),
        None => ("application/octet-stream", false),
    };
    let pdf = content_type == "application/pdf";
    let mut response = ran.stdout.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_DISPOSITION, crate::files::disposition(shown && !query.download, &name));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    // A PDF opens in the browser's viewer, which a sandbox would stop (what a PDF's form could send to the server is
    // refused: the API takes changes only from Polybius's own page, see `same_origin`); anything else stays inert
    // under the sandbox.
    if !pdf {
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(crate::files::SANDBOX));
    }
    Ok(response.into_response())
}

/// `GET /api/channels/{id}/archive?path=`: a folder of the files, downloaded whole as a ZIP of what the main branch holds
/// there.
pub async fn archive(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
) -> ApiResult<Response> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, repo) = files_of(&state, id, &me).await?;
    let path = clean_path(&query.path)?;
    let (_, tip) = main_branch(&state.git, &repo).await?;
    let not_found = || ApiError::NotFound(words("{path} does not exist.").with("path", &query.path));
    let tip = tip.ok_or_else(not_found)?;
    item(&state.git, &repo, Some(&tip), &path).await?.filter(|i| i.kind == "tree").ok_or_else(not_found)?;
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let (tree, prefix) = (format!("{tip}:{path}"), format!("--prefix={name}/"));
    let ran = state.git.run(&repo, &["archive", "--format=zip", &prefix, &tree], None, ARCHIVE_MOST).await?;
    if !ran.ok {
        return Err(not_found());
    }
    if ran.truncated {
        return Err(ApiError::BadRequest("This folder is too large to download here.".into()));
    }
    let mut response = ran.stdout.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    headers.insert(header::CONTENT_DISPOSITION, crate::files::disposition(false, &format!("{name}.zip")));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    Ok(response.into_response())
}

/// The largest folder downloaded whole, as a ZIP.
const ARCHIVE_MOST: usize = 4 * crate::files::MAX_UPLOAD;

/// `POST /api/channels/{id}/raw?path=`: adds a file (the body), replacing one of the same name, as a commit.
pub async fn upload_raw(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<PathQuery>,
    body: Body,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, repo) = files_of(&state, id, &me).await?;
    let path = clean_path(&query.path)?;
    // Streamed beside the repository under a name of its own, then written into it by git (and removed).
    let (_, temporary) =
        crate::files::store_body(body, &repo.join(crate::files::temporary_name("upload")), crate::files::MAX_UPLOAD).await?;
    let blob = state.git.write_blob_from(&repo, temporary.path()).await?;
    drop(temporary);
    // An upload takes a while: whoever sent it must still be in the conversation once it is in.
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let _lock = locked(&state, id).await?;
        flush_drafts(&state, id, &repo).await?;
        let (branch, tip) = main_branch(&state.git, &repo).await?;
        let existing = item(&state.git, &repo, tip.as_deref(), &path).await?;
        let mode = match &existing {
            None => "100644".to_owned(),
            Some(found) if found.kind == "blob" && matches!(found.mode.as_str(), "100644" | "100755") => found.mode.clone(),
            Some(found) if found.kind == "tree" => {
                return Err(ApiError::Conflict(words("{path} is a folder.").with("path", path)));
            }
            Some(_) => {
                return Err(ApiError::BadRequest(
                    words("{path} is a link or another repository: change it with git.").with("path", path),
                ));
            }
        };
        let identity = Identity::of(&me, &state.public_origin);
        let message = if existing.is_some() { format!("Replace {path}") } else { format!("Upload {path}") };
        let added = [(mode, blob, &path)];
        commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, &message, &identity).await?;
        changed(&state, &channel, &path, false);
        Ok(StatusCode::CREATED)
    })
    .await
}

/// `PUT /api/channels/{id}/icon`: gives a file or a folder an icon (a Solar icon's name), or takes it away.
pub async fn set_icon(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<SetIcon>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (channel, repo) = files_of(&state, id, &me).await?;
        let path = clean_path(&form.path)?;
        let icon = match form.icon.as_deref().map(str::trim).filter(|i| !i.is_empty()) {
            Some(icon) if crate::chat::valid_icon(icon) => Some(icon.to_owned()),
            Some(_) => {
                return Err(ApiError::BadRequest("This is not an icon of the set.".into()));
            }
            None => None,
        };
        let _lock = locked(&state, id).await?;
        let (_, tip) = main_branch(&state.git, &repo).await?;
        if item(&state.git, &repo, tip.as_deref(), &path).await?.is_none() {
            return Err(ApiError::NotFound(words("{path} does not exist.").with("path", path)));
        }
        let mut icons = read_icons(&repo).await;
        match icon {
            Some(icon) => icons.insert(path.clone(), icon),
            None => icons.remove(&path),
        };
        write_icons(&repo, &icons).await?;
        changed(&state, &channel, &path, false);
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// A file's path in a folder brought in, as the repository may hold it: each name made valid (characters some systems
/// refuse, and spaces at its ends, replaced; a leading dot kept out); none if a name cannot be made so.
fn repository_path(relative: &str) -> Option<String> {
    let names: Option<Vec<String>> = relative
        .split('/')
        .map(|name| {
            let name: String =
                name.trim().chars().map(|c| if c.is_control() || "\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
            let name = name.trim_start_matches('.').to_owned();
            valid_name(&name).then_some(name)
        })
        .collect();
    names.map(|n| n.join("/")).filter(|p| p.len() <= 500)
}

/// The files of a folder (each path in the repository, and where the file is) and its folders holding nothing.
type Walked = (Vec<(String, PathBuf)>, Vec<String>);

/// The files of a folder on the server (`polybius import` of a project that is not a git repository; hidden ones left
/// out), committed to a channel's main branch as one commit by `who`, and said in the channel. A path the channel has
/// already refuses it. Answers how many files came in.
pub async fn bring_in_files(state: &AppState, id: Id, folder: &FsPath, who: &User) -> ApiResult<usize> {
    let repo = state.git.path_of(id);
    let (files, folders) = tokio::task::spawn_blocking({
        let folder = folder.to_path_buf();
        move || walk_folder(&folder)
    })
    .await
    .map_err(|_| ApiError::Internal)?
    .map_err(|e| ApiError::BadRequest(format!("{}: {e}.", folder.display()).into()))?;
    if files.is_empty() && folders.is_empty() {
        return Err(ApiError::BadRequest(
            words("{folder} holds nothing to bring in.").with("folder", folder.display().to_string()),
        ));
    }
    let _lock = locked(state, id).await?;
    flush_drafts(state, id, &repo).await?;
    let (branch, tip) = main_branch(&state.git, &repo).await?;
    let all = items(&state.git, &repo, tip.as_deref()).await?;
    // A path the channel has, or a file of the channel where a folder of the project would be.
    let clashing: Vec<&str> = files
        .iter()
        .map(|(p, _)| p.as_str())
        .filter(|p| all.contains_key(*p) || folders_of(p).any(|f| all.get(f).is_some_and(|i| i.kind != "tree")))
        .take(5)
        .collect();
    if !clashing.is_empty() {
        return Err(ApiError::Conflict(
            words("The channel has {files} already: rename or move its files, then bring this in again.")
                .with("files", clashing.join(", ")),
        ));
    }
    let empty = state.git.write_blob(&repo, Vec::new()).await?;
    let mut paths = Vec::new();
    let mut objects = Vec::new();
    for (path, full) in &files {
        objects.push(state.git.write_blob_from(&repo, full).await?);
        paths.push(path.clone());
    }
    for path in &folders {
        objects.push(empty.clone());
        paths.push(format!("{path}/{KEEP}"));
    }
    let added: Vec<(String, String, &String)> =
        objects.into_iter().zip(&paths).map(|(o, p)| ("100644".to_owned(), o, p)).collect();
    let before = state.git.refs(&repo).await?;
    let identity = Identity::of(who, &state.public_origin);
    let name = folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned());
    commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, &format!("Bring in {name}"), &identity).await?;
    if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, id).await {
        crate::announce::said_in_channel(state, who, id, &channel.name, &repo, &before).await;
        changed(state, &channel, "", false);
    }
    Ok(files.len())
}

/// Every file under a folder (hidden ones left out), with its path made fit for the repository, and the folders holding
/// nothing; links are not followed, and what cannot come in is told in the log.
fn walk_folder(root: &FsPath) -> std::io::Result<Walked> {
    fn visit(
        root: &FsPath,
        dir: &FsPath,
        files: &mut Vec<(String, PathBuf)>,
        folders: &mut Vec<String>,
    ) -> std::io::Result<()> {
        let mut held = 0;
        for child in std::fs::read_dir(dir)?.flatten() {
            let path = child.path();
            let name = child.file_name().to_string_lossy().into_owned();
            let kind = std::fs::symlink_metadata(&path)?.file_type();
            if name.ends_with(".part") || name.starts_with('.') {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let slashed = relative.components().filter_map(|c| c.as_os_str().to_str()).collect::<Vec<_>>().join("/");
            if kind.is_symlink() {
                tracing::warn!("Not brought in (a link): {}", path.display());
            } else if kind.is_dir() {
                held += 1;
                visit(root, &path, files, folders)?;
            } else if kind.is_file() {
                match repository_path(&slashed) {
                    Some(fit) => {
                        held += 1;
                        files.push((fit, path));
                    }
                    None => tracing::warn!("Not brought in (its name): {}", path.display()),
                }
            }
        }
        if held == 0 && dir != root {
            let relative = dir.strip_prefix(root).unwrap_or(dir);
            let slashed = relative.components().filter_map(|c| c.as_os_str().to_str()).collect::<Vec<_>>().join("/");
            if let Some(fit) = repository_path(&slashed) {
                folders.push(fit);
            }
        }
        Ok(())
    }
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    visit(root, root, &mut files, &mut folders)?;
    files.sort();
    files.dedup_by(|a, b| a.0 == b.0);
    folders.sort();
    Ok((files, folders))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    #[test]
    fn paths_are_checked() {
        assert_eq!(clean_path(" Notes/Plan.md ").unwrap(), "Notes/Plan.md");
        // (The notes' folder, at the top only, is the one hidden name allowed.)
        assert_eq!(clean_path(".polybius/Base.md").unwrap(), ".polybius/Base.md");
        assert!(!is_hidden(".polybius/Ideas/One.md") && is_hidden(".polybius/Ideas/.keep") && is_hidden("a/.polybius"));
        for bad in
            ["", "../x", "a//b", ".git/config", "a/.hidden", "a\\b", "a:b", "sub/.GitModules", "a /b", "a/.polybius/x.md"]
        {
            assert!(clean_path(bad).is_err(), "{bad:?}");
        }
        assert_eq!(repository_path("Notes /a:b.md").as_deref(), Some("Notes/a_b.md"));
        assert_eq!(repository_path(".hidden/x.md").as_deref(), Some("hidden/x.md"));
        assert!(repository_path("../x").is_none());
        assert_eq!(folders_of("a/b/c.md").collect::<Vec<_>>(), vec!["a/b", "a"]);
    }

    #[test]
    fn pages_open_as_text() {
        assert_eq!(entry_kind("Dashboard.html"), EntryKind::Page);
        assert_eq!(entry_kind("site/Index.HTM"), EntryKind::Page);
        for text in ["Plan.md", "Board.excalidraw", "Page.html"] {
            assert!(opens_as_text(text), "{text}");
        }
        for other in ["Paper.pdf", "main.rs", "photo.png", "html"] {
            assert!(!opens_as_text(other), "{other}");
        }
    }

    #[test]
    fn icons_follow_their_files() {
        let mut icons = BTreeMap::from([
            ("Docs".to_owned(), "linear/folder".to_owned()),
            ("Docs/Plan.md".to_owned(), "linear/map".to_owned()),
            ("Docsx.md".to_owned(), "linear/file".to_owned()),
        ]);
        icons_moved(&mut icons, "Docs", Some("Archive/Docs"));
        assert_eq!(icons.get("Archive/Docs/Plan.md").map(String::as_str), Some("linear/map"));
        assert!(icons.contains_key("Docsx.md") && !icons.contains_key("Docs"));
        icons_moved(&mut icons, "Archive", None);
        assert_eq!(icons.len(), 1);
    }

    #[test]
    fn emptied_folders_keep_a_file() {
        let file =
            |path: &str| (path.to_owned(), Item { mode: "100644".into(), kind: "blob".into(), object: String::new(), size: 0 });
        let all: BTreeMap<String, Item> = [file("a/one.md"), file("a/b/two.md"), file("top.md")].into_iter().collect();
        let (one, two) = ("a/one.md".to_owned(), "a/b/two.md".to_owned());
        // The last file of a/b moved out: a/b keeps a .keep; a still holds one.md.
        assert_eq!(keeps_needed(&all, &[&two], &[], None), vec!["a/b/.keep".to_owned()]);
        // Both gone: only the deepest folder needs one (it then holds a).
        assert_eq!(keeps_needed(&all, &[&one, &two], &[], None), vec!["a/b/.keep".to_owned()]);
        // a/b deleted itself: a, left empty, keeps one.
        let moved = "elsewhere.md".to_owned();
        assert_eq!(keeps_needed(&all, &[&one, &two], &[&moved], Some("a/b")), vec!["a/.keep".to_owned()]);
    }

    /// The files of `repo`'s main branch, by path, with their text.
    async fn files_in(state: &AppState, repo: &FsPath) -> BTreeMap<String, String> {
        let (_, tip) = main_branch(&state.git, repo).await.unwrap();
        let mut found = BTreeMap::new();
        for (path, item) in items(&state.git, repo, tip.as_deref()).await.unwrap() {
            if item.kind == "blob" {
                let ran = state.git.run(repo, &["cat-file", "blob", &item.object], None, 1 << 20).await.unwrap();
                found.insert(path, ran.text());
            }
        }
        found
    }

    #[tokio::test]
    async fn a_note_renamed_takes_its_name_as_its_title() {
        let (state, _data, users) = crate::agent_tools::tests::workspace("note-title").await;
        let ada = &users[0];
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        crate::repos::establish(&state, general.id).await.unwrap();
        let repo = state.git.path_of(general.id);
        let seeded = [(".polybius/Plan.md", "---\ntags: [a]\n---\n# Plan\n\nText\n"), ("notes/Plan.md", "# Plan\n")];
        let paths: Vec<String> = seeded.iter().map(|(p, _)| (*p).to_owned()).collect();
        let mut added = Vec::new();
        for ((_, text), path) in seeded.iter().zip(&paths) {
            let blob = state.git.write_blob(&repo, text.as_bytes().to_vec()).await.unwrap();
            added.push(("100644".to_owned(), blob, path));
        }
        let (branch, tip) = main_branch(&state.git, &repo).await.unwrap();
        let identity = Identity::of(ada, &state.public_origin);
        commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, "Seed", &identity).await.unwrap();
        let rename = |from: &str, to: &str| {
            let form = MoveEntry { from: from.to_owned(), to: to.to_owned(), before: None };
            move_entry(State(state.clone()), CurrentUser(ada.clone()), Path(polybius_protocol::Named::Id(general.id)), Json(form))
        };

        // A note renamed: its title follows, in the same commit, its front matter and text kept.
        rename(".polybius/Plan.md", ".polybius/The plan.md").await.unwrap();
        // A Markdown file outside the notes is not a note: left as it is.
        rename("notes/Plan.md", "notes/Other.md").await.unwrap();
        let files = files_in(&state, &repo).await;
        assert_eq!(files[".polybius/The plan.md"], "---\ntags: [a]\n---\n# The plan\n\nText\n");
        assert_eq!(files["notes/Other.md"], "# Plan\n");
    }

    #[tokio::test]
    async fn a_path_archived_is_kept_whole_outside_then_taken_out_of_the_repository() {
        let (state, data, users) = crate::agent_tools::tests::workspace("archive-path").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        crate::repos::establish(&state, general.id).await.unwrap();
        let repo = state.git.path_of(general.id);
        // Four files, one of them in a folder inside another.
        let seeded = [
            (".polybius/Old plan.md", "the old plan"),
            ("drafts/a.txt", "a"),
            ("drafts/deep/b.txt", "b"),
            ("keep.md", "stays"),
        ];
        let mut added = Vec::new();
        let paths: Vec<String> = seeded.iter().map(|(p, _)| (*p).to_owned()).collect();
        for ((_, text), path) in seeded.iter().zip(&paths) {
            let blob = state.git.write_blob(&repo, text.as_bytes().to_vec()).await.unwrap();
            added.push(("100644".to_owned(), blob, path));
        }
        let (branch, tip) = main_branch(&state.git, &repo).await.unwrap();
        let identity = Identity::of(ada, &state.public_origin);
        commit_change(&state.git, &repo, &branch, tip.as_deref(), &[], &added, "Seed", &identity).await.unwrap();

        // No archive yet: refused, nothing taken out.
        let refused = archive_path(&state, &general, &repo, "drafts", bo, None).await.unwrap_err();
        assert!(matches!(refused, ApiError::BadRequest(_)), "{refused:?}");
        assert_eq!(files_in(&state, &repo).await.len(), 5, "the four seeded, and the .gitignore a channel starts with");

        // The archive's folder must be Polybius's own: a full path, empty at first.
        let archive = std::env::temp_dir().join(format!("polybius-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&archive);
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::write(archive.join("someone's.txt"), "not ours").unwrap();
        assert!(crate::archiving::set(&state, &archive.to_string_lossy()).await.is_err());
        assert!(crate::archiving::set(&state, "relative/archive").await.is_err());
        assert!(crate::archiving::set(&state, &data.join("inside").to_string_lossy()).await.is_err());
        std::fs::remove_file(archive.join("someone's.txt")).unwrap();
        let chosen = crate::archiving::set(&state, &archive.to_string_lossy()).await.unwrap().unwrap();
        assert!(crate::space::shown(&state).await.unwrap().archive);

        // A folder archived: copied whole, with what it was beside it, then gone from the branch, the rest kept.
        let kept = archive_path(&state, &general, &repo, "drafts/", bo, None).await.unwrap();
        let place = chosen.join(state.layout.workspace()).join(crate::layout::channel_folder(general.id));
        assert!(kept.starts_with(&place), "{}", kept.display());
        assert_eq!(std::fs::read_to_string(kept.join("drafts/a.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(kept.join("drafts/deep/b.txt")).unwrap(), "b");
        let about: serde_json::Value =
            serde_json::from_slice(&std::fs::read(kept.with_extension("json")).unwrap()).unwrap();
        assert_eq!((about["path"].as_str(), about["by"].as_str()), (Some("drafts"), Some("bo")));
        let left: Vec<String> = files_in(&state, &repo).await.into_keys().collect();
        assert_eq!(left, [".gitignore", ".polybius/Old plan.md", "keep.md"]);
        let said = state.git.run(&repo, &["log", "-1", "--format=%an|%s"], None, 4096).await.unwrap().text();
        assert_eq!(said.trim(), "Bo|Archive drafts");
        // (Nothing half made is left beside it.)
        let beside: Vec<String> = std::fs::read_dir(kept.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(beside.is_empty(), "{beside:?}");

        // What is not there any more is not found.
        assert!(matches!(archive_path(&state, &general, &repo, "drafts", bo, None).await, Err(ApiError::NotFound(_))));

        // The agent's tool: only once a head lets it, and only for someone who may change the channel.
        let call = |asker: usize, args: serde_json::Value| {
            let state = state.clone();
            let caller = crate::agent_tools::tests::caller(&users, asker);
            async move {
                crate::agent_tools::call(&state, &caller, &crate::agent_tools::Calls::default(), "archive", &args).await
            }
        };
        let note = serde_json::json!({ "channel": "#general", "path": ".polybius/Old plan.md" });
        assert!(call(1, note.clone()).await.unwrap_err().contains("heads have not let you"));
        crate::db::set_setting(&state.db, &format!("agent_archiving_{}", claude.id), Some("1")).await.unwrap();
        assert!(crate::archiving::agent_may(&state, claude.id).await);
        assert!(!crate::access::may_change_channel(cy, &general));
        assert!(call(2, note.clone()).await.unwrap_err().contains("may not change #general"));
        let done = call(1, note).await.unwrap();
        assert_eq!(done["archived"], ".polybius/Old plan.md");
        let kept = PathBuf::from(done["kept"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(kept.join(".polybius/Old plan.md")).unwrap(), "the old plan");
        let said = state.git.run(&repo, &["log", "-1", "--format=%an|%B"], None, 4096).await.unwrap().text();
        assert_eq!(said.trim(), "Bo|Archive .polybius/Old plan.md\n\nArchived by Claude for Bo.");
        let left: Vec<String> = files_in(&state, &repo).await.into_keys().collect();
        assert_eq!(left, [".gitignore", ".polybius/.keep", "keep.md"]);

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&archive);
    }
}
