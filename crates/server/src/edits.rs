//! Changes to a hosted repository's files made from Polybius, for whoever has no git at hand (on a phone, say): files
//! written, uploaded, moved or deleted become one commit, by whoever made them, said in the channel as a push is.
//!
//! The commit is written without a working tree: the files of the commit it builds on go into an index of its own
//! (`GIT_INDEX_FILE`), the changes are applied to that index, git writes its tree and then the commit, and the branch
//! moves only if it is still where it was found, under the repository's push lock.

use polybius_protocol::words::words;
use std::{
    collections::{HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
    time::Duration,
};

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{CommitSummary, Committed, FileEdit, NewCommit, UploadedBlob};

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult, to_completion},
    repos::{Git, Identity, MAX_BLOB, Refs, clean_path, hosted, is_object_id},
};

/// How many files one commit from here changes at most.
const MAX_EDITS: usize = 200;
/// The longest commit message, in characters.
const MAX_MESSAGE: usize = 10_000;
/// The longest path a file written from here may have, in bytes, and the longest name in it.
const MAX_PATH: usize = 1024;
const MAX_NAME: usize = 255;

/// `POST /api/channels/{id}/repository/blobs`: a file to write in a commit, uploaded first (the commit names it by the
/// id answered). Git keeps it until a commit uses it, and forgets it after a while if none does.
pub async fn upload(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    body: Body,
) -> ApiResult<(StatusCode, Json<UploadedBlob>)> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, _, repo) = hosted(&state, id, &me).await?;
    // Streamed to a file beside the repository's objects (removed once git has read it), never held in memory.
    let (_, temporary) = crate::files::store_body(body, &repo.join(crate::files::temporary_name("upload")), MAX_BLOB).await?;
    let id = state.git.write_blob_from(&repo, temporary.path()).await?;
    Ok((StatusCode::CREATED, Json(UploadedBlob { id })))
}

/// A file written: its text, or a file uploaded beforehand.
enum Content {
    Text(String),
    Blob(String),
}

/// One change, its paths checked.
enum Edit {
    Write { path: String, content: Content, new: bool },
    Delete { path: String },
    Move { from: String, to: String },
}

impl Edit {
    fn paths(&self) -> Vec<&String> {
        match self {
            Self::Write { path, .. } | Self::Delete { path } => vec![path],
            Self::Move { from, to } => vec![from, to],
        }
    }
}

/// `POST /api/channels/{id}/repository/commits`: a member commits changes to files, on a branch or on a new one made
/// for them. If the branch moved since the changes began, the commit goes on top of it, unless the same files changed
/// meanwhile (then only a new branch takes them, from where they began, to be proposed).
pub async fn commit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<NewCommit>,
) -> ApiResult<(StatusCode, Json<Committed>)> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        hosted(&state, id, &me).await?;
        let message = clean_message(&form.message)?;
        let edits = clean_edits(form.changes)?;
        let branch = form.branch.trim().to_owned();
        if !state.git.valid_branch(&branch).await {
            return Err(ApiError::BadRequest(words("{branch} cannot be a branch's name.").with("branch", branch)));
        }
        let new_branch = match form.new_branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(name) if !state.git.valid_branch(name).await => {
                return Err(ApiError::BadRequest(
                    words("{name} cannot be a branch's name: use letters, digits and - _ . / (no spaces).").with("name", name),
                ));
            }
            Some(name) if name == branch => {
                return Err(ApiError::BadRequest(
                    words("The new branch needs a name other than {branch}.").with("branch", branch),
                ));
            }
            other => other.map(str::to_owned),
        };
        let base = match form.base.as_deref() {
            Some(base) if is_object_id(base) => Some(base.to_lowercase()),
            Some(_) => {
                return Err(ApiError::BadRequest("These changes say they began on a commit that does not exist.".into()));
            }
            None => None,
        };

        // No push, merge or other commit moves the branches meanwhile.
        let lock = state.git.push_lock(id);
        let Ok(_push) = tokio::time::timeout(Duration::from_secs(30), lock.lock()).await else {
            return Err(ApiError::Conflict("A push to this repository is under way: try again in a moment.".into()));
        };
        // Still the channel's (it may have been removed while this waited).
        let (_, repository, repo) = hosted(&state, id, &me).await?;
        // What is being written in the Files pane is committed first, so this change goes on top of it.
        crate::folders::flush_drafts(&state, id, &repo).await?;
        let before = state.git.refs(&repo).await?;
        let tip = before.get(&format!("refs/heads/{branch}")).map(|(_, commit)| commit.clone());
        // A branch made here (a new one, or the first of an empty repository) must not clash with one that exists.
        let made = new_branch.as_ref().or(if tip.is_none() { Some(&branch) } else { None });
        if let Some(name) = made
            && let Some(clash) = clashing_branch(&before, name)
        {
            return Err(ApiError::Conflict(if clash == *name {
                words("A branch named {name} exists already.").with("name", name)
            } else {
                words("A branch cannot be named {name} while the branch {clash} exists.")
                    .with("name", name)
                    .with("clash", clash)
            }));
        }
        let parent = match (&base, &tip) {
            // The first commit of an empty repository (someone may have pushed meanwhile, to another branch).
            (None, None) if before.keys().any(|r| r.starts_with("refs/heads/")) => {
                return Err(ApiError::Conflict("This repository has commits now: open it again to start from them.".into()));
            }
            (None, None) => None,
            (None, Some(_)) => {
                return Err(ApiError::Conflict(
                    words("{branch} has commits now: open it again to start from them.").with("branch", branch),
                ));
            }
            (Some(base), _) if state.git.kind_of(&repo, base).await.as_deref() != Some("commit") => {
                return Err(ApiError::Conflict(
                    "The version these changes began on is gone (a push replaced it): open the file again.".into(),
                ));
            }
            (Some(base), None) if new_branch.is_some() => Some(base.clone()),
            (Some(_), None) => {
                return Err(ApiError::NotFound(words("The branch {branch} no longer exists.").with("branch", branch)));
            }
            (Some(base), Some(tip)) if base == tip => Some(tip.clone()),
            (Some(base), Some(tip)) => {
                let touched: Vec<&String> = edits.iter().flat_map(Edit::paths).collect();
                let changed = changed_since(&state.git, &repo, base, tip, &touched).await?;
                if changed.is_empty() {
                    Some(tip.clone())
                } else if new_branch.is_some() {
                    Some(base.clone())
                } else {
                    let shown = changed.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                    return Err(ApiError::Conflict(
                        words(
                            "{shown} changed on {branch} since you began: commit to a new branch to propose your version, \
                         or open it again.",
                        )
                        .with("shown", shown)
                        .with("branch", branch),
                    ));
                }
            }
        };
        let identity = Identity::of(&me, &state.public_origin);
        let commit = write_commit(&state.git, &repo, parent.as_deref(), &edits, &message, &identity).await?;
        // The branch moves only from where it was found; a new one is made only if it still does not exist.
        let target = new_branch.clone().unwrap_or_else(|| branch.clone());
        let full = format!("refs/heads/{target}");
        let old = if new_branch.is_some() { String::new() } else { tip.clone().unwrap_or_default() };
        let moved = state
            .git
            .run_as(&repo, &["update-ref", "-m", "commit from Polybius", &full, &commit, &old], None, 1024, Some(&identity))
            .await?;
        if !moved.ok {
            tracing::warn!("git update-ref failed: {}", moved.stderr);
            return Err(ApiError::Conflict(words("{target} moved meanwhile: try again.").with("target", target)));
        }
        crate::announce::said_in_channel(&state, &me, id, &repository.name, &repo, &before).await;
        let summary = message.lines().next().unwrap_or_default().chars().take(300).collect();
        Ok((
            StatusCode::CREATED,
            Json(Committed {
                branch: target,
                commit: CommitSummary {
                    id: commit,
                    summary,
                    author: identity.name,
                    time: now(),
                    committer: None,
                    author_id: Some(me.id),
                    committer_id: None,
                },
            }),
        ))
    })
    .await
}

/// The branch a new branch named `name` would clash with: itself, or one its name contains as a folder, or one under
/// it (`a` and `a/b` cannot both be branches).
fn clashing_branch(refs: &Refs, name: &str) -> Option<String> {
    refs.keys().filter_map(|r| r.strip_prefix("refs/heads/")).find_map(|existing| {
        let clashes =
            existing == name || existing.starts_with(&format!("{name}/")) || name.starts_with(&format!("{existing}/"));
        clashes.then(|| existing.to_owned())
    })
}

/// A commit's message: its lines kept, control characters dropped, at most `MAX_MESSAGE` characters.
fn clean_message(raw: &str) -> ApiResult<String> {
    let text: String = raw.replace("\r\n", "\n").chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    let text = text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Say what the change is: a commit needs a message.".into()));
    }
    if text.chars().count() > MAX_MESSAGE {
        return Err(ApiError::BadRequest(words("A commit's message holds at most {max} characters.").with("max", MAX_MESSAGE)));
    }
    Ok(format!("{text}\n"))
}

/// Whether a name is git's own folder or its list of submodules, under any spelling Windows or macOS reads as one
/// (git refuses the first in any tree; the second, which tells a clone what else to fetch, is changed with git).
pub(crate) fn is_git_name(name: &str) -> bool {
    // macOS ignores these characters in names; Windows, trailing dots and spaces, and reads short names (`GIT~1`).
    let ignored =
        |c: char| matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}');
    let name: String = name.chars().filter(|c| !ignored(*c)).collect::<String>().to_lowercase();
    let name = name.trim_end_matches([' ', '.']);
    matches!(name, ".git" | "git~1" | ".gitmodules") || name.starts_with("gitmod~")
}

/// The path of a file to write: names apart by `/`, none empty, `.`, `..`, `.git` or `.gitmodules`, no control
/// character or backslash, at most `MAX_PATH` bytes.
fn clean_target(raw: &str) -> ApiResult<String> {
    let path = raw.trim_matches('/');
    let valid = !path.is_empty()
        && path.len() <= MAX_PATH
        && !path.chars().any(|c| c.is_control() || c == '\\')
        && path
            .split('/')
            .all(|name| !name.is_empty() && name.len() <= MAX_NAME && name != "." && name != ".." && !is_git_name(name));
    if !valid {
        return Err(ApiError::BadRequest(words("“{path}” cannot be a file's path.").with("path", path)));
    }
    Ok(path.to_owned())
}

/// The path of a file that exists (to delete or move): any path the repository may hold.
fn clean_existing(raw: &str) -> ApiResult<String> {
    let path = clean_path(raw).map_err(|_| ApiError::BadRequest(words("“{raw}” is not a file's path.").with("raw", raw)))?;
    if path.is_empty() {
        return Err(ApiError::BadRequest("Name the file.".into()));
    }
    Ok(path)
}

/// The changes, checked: at most `MAX_EDITS`, each path changed once.
fn clean_edits(changes: Vec<FileEdit>) -> ApiResult<Vec<Edit>> {
    if changes.is_empty() {
        return Err(ApiError::BadRequest("Nothing to commit.".into()));
    }
    if changes.len() > MAX_EDITS {
        return Err(ApiError::BadRequest(
            words("At most {max} files change in one commit from here: push the rest with git.").with("max", MAX_EDITS),
        ));
    }
    let mut seen = HashSet::new();
    let mut edits = Vec::with_capacity(changes.len());
    for change in changes {
        let edit = match change {
            FileEdit::Write { path, text, blob, new } => {
                let content = match (text, blob) {
                    (Some(text), None) => Content::Text(text),
                    (None, Some(blob)) if is_object_id(&blob) => Content::Blob(blob.to_lowercase()),
                    _ => return Err(ApiError::BadRequest("A file written needs its text, or a file uploaded.".into())),
                };
                Edit::Write { path: clean_target(&path)?, content, new }
            }
            FileEdit::Delete { path } => Edit::Delete { path: clean_existing(&path)? },
            FileEdit::Move { from, to } => Edit::Move { from: clean_existing(&from)?, to: clean_target(&to)? },
        };
        for path in edit.paths() {
            if !seen.insert(path.clone()) {
                return Err(ApiError::BadRequest(words("{path} is changed twice in this commit.").with("path", path)));
            }
        }
        edits.push(edit);
    }
    Ok(edits)
}

/// Which of `paths` (or what is under them) changed from the commit `from` to `to`.
async fn changed_since(git: &Git, repo: &FsPath, from: &str, to: &str, paths: &[&String]) -> ApiResult<Vec<String>> {
    let mut args = vec!["diff-tree", "-r", "-z", "--name-only", "--no-renames", from, to, "--"];
    args.extend(paths.iter().map(|p| p.as_str()));
    let ran = git.run(repo, &args, None, 1 << 20).await?;
    if !ran.ok {
        tracing::error!("git diff-tree failed: {}", ran.stderr);
        return Err(ApiError::Internal);
    }
    Ok(ran.text().split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect())
}

/// An entry of a tree: its mode, its kind and its object.
struct Entry {
    mode: String,
    kind: String,
    object: String,
}

/// What `paths` are in the commit `commit` (those that exist).
async fn entries(git: &Git, repo: &FsPath, commit: &str, paths: &[&String]) -> ApiResult<HashMap<String, Entry>> {
    // With -t, the folders on the way too (a path asked for may be one).
    let mut args = vec!["ls-tree", "-t", "-z", commit, "--"];
    args.extend(paths.iter().map(|p| p.as_str()));
    let ran = git.run(repo, &args, None, 1 << 20).await?;
    if !ran.ok {
        tracing::error!("git ls-tree failed: {}", ran.stderr);
        return Err(ApiError::Internal);
    }
    let mut found = HashMap::new();
    for line in ran.text().split('\0') {
        let Some((meta, path)) = line.split_once('\t') else { continue };
        let mut meta = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(object)) = (meta.next(), meta.next(), meta.next()) else { continue };
        found.insert(path.to_owned(), Entry { mode: mode.to_owned(), kind: kind.to_owned(), object: object.to_owned() });
    }
    Ok(found)
}

/// An index of its own, in the repository's folder, removed once the commit is written.
struct TemporaryIndex(PathBuf);

impl Drop for TemporaryIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(lock);
    }
}

/// Commits `files` (path, text: each already there, written anew) on `branch`, on top of `parent`, as `identity`; answers
/// the commit. Refused (a conflict) when the branch moved meanwhile: nothing is lost, it is for the caller to try again.
/// (The tests' way to put files in a repository.)
#[cfg(test)]
pub(crate) async fn commit_texts(
    git: &Git,
    repo: &FsPath,
    branch: &str,
    parent: &str,
    files: &[(String, String)],
    message: &str,
    identity: &Identity,
) -> ApiResult<String> {
    let commit = texts_commit(git, repo, parent, files, message, identity).await?;
    let full = format!("refs/heads/{branch}");
    let moved = git.run_as(repo, &["update-ref", "-m", "commit", &full, &commit, parent], None, 1024, Some(identity)).await?;
    if !moved.ok {
        tracing::warn!("git update-ref failed: {}", moved.stderr);
        return Err(ApiError::Conflict(words("{target} moved meanwhile: try again.").with("target", branch)));
    }
    Ok(commit)
}

/// Writes the commit of `files` (path, text: each already there, written anew) on top of `parent`, as `identity`, and
/// answers it, without moving any branch to it: for a caller that records it before it moves the branch (see `slugs`).
pub(crate) async fn texts_commit(
    git: &Git,
    repo: &FsPath,
    parent: &str,
    files: &[(String, String)],
    message: &str,
    identity: &Identity,
) -> ApiResult<String> {
    let edits: Vec<Edit> = files
        .iter()
        .map(|(path, text)| Edit::Write { path: path.clone(), content: Content::Text(text.clone()), new: false })
        .collect();
    write_commit(git, repo, Some(parent), &edits, message, identity).await
}

/// Makes a new, empty repository's first commit on `branch`, holding `files` (path, text), as `identity`; answers it.
pub(crate) async fn first_commit(
    git: &Git,
    repo: &FsPath,
    branch: &str,
    files: &[(&str, &str)],
    message: &str,
    identity: &Identity,
) -> ApiResult<String> {
    let edits: Vec<Edit> = files
        .iter()
        .map(|(path, text)| Edit::Write { path: (*path).to_owned(), content: Content::Text((*text).to_owned()), new: true })
        .collect();
    let commit = write_commit(git, repo, None, &edits, message, identity).await?;
    let full = format!("refs/heads/{branch}");
    let moved = git.run_as(repo, &["update-ref", "-m", "first commit", &full, &commit, ""], None, 1024, Some(identity)).await?;
    if !moved.ok {
        tracing::warn!("git update-ref failed: {}", moved.stderr);
        return Err(ApiError::Conflict(words("{target} moved meanwhile: try again.").with("target", branch)));
    }
    Ok(commit)
}

/// Writes the commit of `edits` on `parent` (none: the first commit), and answers its id.
async fn write_commit(
    git: &Git,
    repo: &FsPath,
    parent: Option<&str>,
    edits: &[Edit],
    message: &str,
    identity: &Identity,
) -> ApiResult<String> {
    let touched: Vec<&String> = edits.iter().flat_map(Edit::paths).collect();
    let existing = match parent {
        Some(parent) => entries(git, repo, parent, &touched).await?,
        None => HashMap::new(),
    };
    // What the index loses (first, so a file may take the place of a folder's last file, or the reverse), then gains.
    let mut removed: Vec<&String> = Vec::new();
    let mut added: Vec<(String, String, &String)> = Vec::new();
    for edit in edits {
        match edit {
            Edit::Write { path, content, new } => {
                if *new && existing.contains_key(path) {
                    return Err(ApiError::Conflict(words("{path} exists already.").with("path", path)));
                }
                let mode = match existing.get(path) {
                    None => "100644".to_owned(),
                    Some(entry) if matches!(entry.mode.as_str(), "100644" | "100755") => entry.mode.clone(),
                    Some(entry) if entry.kind == "tree" => {
                        return Err(ApiError::Conflict(
                            words("{path} is a folder: a file cannot take its name.").with("path", path),
                        ));
                    }
                    Some(entry) if entry.mode == "120000" => {
                        return Err(ApiError::BadRequest(words("{path} is a link: change it with git.").with("path", path)));
                    }
                    Some(_) => {
                        return Err(ApiError::BadRequest(
                            words("{path} is another repository (a submodule): change it with git.").with("path", path),
                        ));
                    }
                };
                let object = match content {
                    Content::Text(text) => git.write_blob(repo, text.clone().into_bytes()).await?,
                    Content::Blob(id) => {
                        if git.kind_of(repo, id).await.as_deref() != Some("blob") {
                            return Err(ApiError::BadRequest("An uploaded file is missing: upload it again.".into()));
                        }
                        id.clone()
                    }
                };
                added.push((mode, object, path));
            }
            Edit::Delete { path } => match existing.get(path) {
                Some(entry) if entry.kind != "tree" => removed.push(path),
                Some(_) => {
                    return Err(ApiError::BadRequest(words("{path} is a folder: delete its files instead.").with("path", path)));
                }
                None => return Err(ApiError::NotFound(words("{path} does not exist (any more).").with("path", path))),
            },
            Edit::Move { from, to } => {
                let Some(entry) = existing.get(from).filter(|e| e.kind == "blob") else {
                    return Err(ApiError::NotFound(words("{from} does not exist (any more).").with("from", from)));
                };
                if existing.contains_key(to) {
                    return Err(ApiError::Conflict(words("{to} exists already.").with("to", to)));
                }
                removed.push(from);
                added.push((entry.mode.clone(), entry.object.clone(), to));
            }
        }
    }

    let tree = tree_with(git, repo, parent, &removed, &added).await?;
    if let Some(parent) = parent {
        let before = git.tree_of(repo, parent).await.ok_or(ApiError::Internal)?;
        if before == tree {
            return Err(ApiError::BadRequest("These changes leave the files as they were.".into()));
        }
    }
    let mut args = vec!["commit-tree", tree.as_str()];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let made = git.run_as(repo, &args, Some(message.as_bytes().to_vec()), 1024, Some(identity)).await?;
    let commit = made.text().trim().to_owned();
    if !made.ok || !is_object_id(&commit) {
        tracing::error!("git commit-tree failed: {}", made.stderr);
        return Err(ApiError::Internal);
    }
    Ok(commit)
}

/// The tree of `start` (a commit or a tree; none: nothing) once `removed` are taken out of it and `added` (mode,
/// object, path) put in, written by git from an index of its own. Nothing else changes: git never replaces a folder by
/// a file, or the reverse, on its own.
pub(crate) async fn tree_with(
    git: &Git,
    repo: &FsPath,
    start: Option<&str>,
    removed: &[&String],
    added: &[(String, String, &String)],
) -> ApiResult<String> {
    let index = TemporaryIndex(repo.join(format!("polybius-index{}", crate::files::temporary_name(""))));
    let env = vec![("GIT_INDEX_FILE".to_owned(), index.0.to_string_lossy().into_owned())];
    let read = match start {
        Some(start) => git.run_with(repo, &["read-tree", start], None, 1024, &env).await?,
        None => git.run_with(repo, &["read-tree", "--empty"], None, 1024, &env).await?,
    };
    if !read.ok {
        tracing::error!("git read-tree failed: {}", read.stderr);
        return Err(ApiError::Internal);
    }
    // What the index loses first (so a file may take the place of a folder's last file, or the reverse), then gains:
    // one line per path, ended by a NUL, mode 0 removing it.
    let zero = "0".repeat(start.map_or(40, str::len));
    let mut lines = Vec::new();
    for path in removed {
        lines.extend_from_slice(format!("0 {zero}\t{path}\0").as_bytes());
    }
    for (mode, object, path) in added {
        lines.extend_from_slice(format!("{mode} {object}\t{path}\0").as_bytes());
    }
    let updated = git.run_with(repo, &["update-index", "--add", "-z", "--index-info"], Some(lines), 64 * 1024, &env).await?;
    if !updated.ok || updated.stderr.contains("Ignoring path") {
        tracing::info!("git update-index refused a change: {}", updated.stderr);
        let path = updated
            .stderr
            .lines()
            .find_map(|l| l.strip_prefix("Ignoring path ").or_else(|| l.split_once("unable to update ").map(|(_, p)| p)))
            .unwrap_or("A path");
        return Err(ApiError::BadRequest(
            words("{path} cannot be written: git refuses its name, or a file and a folder there would share one.")
                .with("path", path.trim()),
        ));
    }
    let written = git.run_with(repo, &["write-tree"], None, 1024, &env).await?;
    let tree = written.text().trim().to_owned();
    if !written.ok || !is_object_id(&tree) {
        tracing::error!("git write-tree failed: {}", written.stderr);
        return Err(ApiError::Internal);
    }
    if let Some(start) = start {
        let before = git.tree_of(repo, start).await.ok_or(ApiError::Internal)?;
        let diff =
            git.run(repo, &["diff-tree", "-r", "-z", "--no-renames", "--name-status", &before, &tree], None, 1 << 20).await?;
        let asked_gone: HashSet<&String> = removed.iter().copied().collect();
        let asked_written: HashSet<&String> = added.iter().map(|(_, _, path)| *path).collect();
        let text = diff.text();
        let mut tokens = text.split('\0').filter(|t| !t.is_empty());
        while let (Some(status), Some(path)) = (tokens.next(), tokens.next()) {
            let path = path.to_owned();
            let expected = if status == "D" { asked_gone.contains(&path) } else { asked_written.contains(&path) };
            if !expected || diff.truncated || !diff.ok {
                return Err(ApiError::BadRequest(
                    words("This would change {path} too: a file and a folder cannot share a name.").with("path", path),
                ));
            }
        }
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_written_from_here() {
        assert_eq!(clean_target("docs/notes.md ").unwrap(), "docs/notes.md ");
        assert_eq!(clean_target("/a/b/").unwrap(), "a/b");
        for bad in [
            "",
            "/",
            "a//b",
            "../a",
            "a/./b",
            ".git/config",
            "a/.GIT/x",
            "a/.git. /x",
            "GIT~1/x",
            ".git\u{200c}/config",
            ".gitmodules",
            "sub/.GitModules ",
            "a\\b",
            "a\nb",
        ] {
            assert!(clean_target(bad).is_err(), "{bad:?} was accepted");
        }
        assert!(clean_target(&"a".repeat(256)).is_err());
        assert!(clean_target(".github/workflows/ci.yaml").is_ok());
        assert!(clean_target(".gitignore").is_ok());
    }

    #[test]
    fn messages() {
        assert_eq!(clean_message("  Fix\r\n\r\nBody\u{7}  ").unwrap(), "Fix\n\nBody\n");
        assert!(clean_message(" \n ").is_err());
    }

    #[test]
    fn each_path_once() {
        let write = |path: &str| FileEdit::Write { path: path.into(), text: Some(String::new()), blob: None, new: false };
        assert!(clean_edits(vec![write("a"), write("b")]).is_ok());
        assert!(clean_edits(vec![write("a"), FileEdit::Delete { path: "a".into() }]).is_err());
        assert!(clean_edits(vec![FileEdit::Move { from: "a".into(), to: "b".into() }, write("b")]).is_err());
        assert!(clean_edits(vec![]).is_err());
        let both = FileEdit::Write { path: "a".into(), text: Some(String::new()), blob: Some("0".repeat(40)), new: true };
        assert!(clean_edits(vec![both]).is_err());
    }

    #[test]
    fn branch_names_that_clash() {
        let mut refs = crate::repos::Refs::new();
        refs.insert("refs/heads/dev".into(), (String::new(), String::new()));
        refs.insert("refs/heads/feature/one".into(), (String::new(), String::new()));
        assert_eq!(clashing_branch(&refs, "dev").as_deref(), Some("dev"));
        assert_eq!(clashing_branch(&refs, "feature").as_deref(), Some("feature/one"));
        assert_eq!(clashing_branch(&refs, "dev/next").as_deref(), Some("dev"));
        assert_eq!(clashing_branch(&refs, "feature/two"), None);
    }
}
