//! A pull request's conflicts, resolved from Polybius (a phone has no git): what git leaves when the target is merged
//! into the pull request's branch, each file in pieces when both its versions are text, and the resolution committed to
//! that branch as a merge of the target into it, by whoever resolved them (what `git merge`, then a push, would do).
//!
//! Git merges without a working tree (`git merge-tree`), and `git merge-file` cuts each text file into what both
//! versions agree on and what conflicts, with markers too long to be mistaken for a line of the file. The resolution
//! starts from the tree git merged, the files that conflict replaced by what was chosen.

use polybius_protocol::words::words;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{
    CommitSummary, Committed, ConflictFile, FileVersion, OldId, MergePiece, PullConflicts, PullState, ResolvePull, Resolved,
};

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult, to_completion},
    pulls::{accessible_pull, pull_by_id},
    repos::{Git, Identity, hosted, is_object_id},
};

/// How many files may conflict for Polybius to resolve them (beyond, git does).
const MAX_FILES: usize = 100;
/// The largest version of a file cut into pieces, in bytes (larger ones are resolved by keeping a version).
const MAX_TEXT: i64 = 1024 * 1024;
/// The longest text a file is resolved with, in bytes.
const MAX_RESOLVED: usize = 2 * 1024 * 1024;
/// How much of the files' versions, in bytes, all the files cut into pieces may hold together (beyond, the others are
/// resolved by keeping a version): what is answered, and sent back resolved, stays well within the requests' limits.
const MAX_TEXTS: i64 = 12 * 1024 * 1024;
/// How long the conflict markers are at least: longer than any run of marker characters a line of the files begins
/// with, so no line is taken for one.
const MARKER: usize = 51;

/// A version of a file in a merge: its mode and its object.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Staged {
    mode: String,
    object: String,
}

/// What git left of a merge with conflicts: the tree it wrote (the files that conflict in it with git's markers), each
/// file that conflicts with its versions (where the branches part, on the target, on the pull request's branch), and
/// what git said of each.
#[derive(Debug, Default)]
struct Conflicted {
    tree: String,
    files: BTreeMap<String, [Option<Staged>; 3]>,
    /// For each file: the kind of conflict and git's message, as many as git said.
    notes: HashMap<String, Vec<(String, String)>>,
}

/// Reads `git merge-tree --write-tree -z` (without `--name-only`): the tree, then each version of a file that conflicts
/// (`mode object stage\tpath`), an empty field, then what git said (how many paths, the paths, the kind, the message).
fn parse_merge_tree(output: &str) -> Option<Conflicted> {
    let mut fields = output.split('\0');
    let tree = fields.next()?.trim().to_owned();
    if !is_object_id(&tree) {
        return None;
    }
    let mut conflicted = Conflicted { tree, ..Default::default() };
    for field in fields.by_ref() {
        if field.is_empty() {
            break;
        }
        let (meta, path) = field.split_once('\t')?;
        let mut meta = meta.split(' ');
        let (mode, object, stage) = (meta.next()?, meta.next()?, meta.next()?);
        let stage: usize = stage.parse().ok().filter(|s| (1..=3).contains(s))?;
        if !is_object_id(object) || path.is_empty() {
            return None;
        }
        conflicted.files.entry(path.to_owned()).or_default()[stage - 1] =
            Some(Staged { mode: mode.to_owned(), object: object.to_owned() });
    }
    while let Some(count) = fields.next() {
        let Ok(count) = count.trim().parse::<usize>() else { break };
        let paths: Vec<&str> = fields.by_ref().take(count).collect();
        let (Some(kind), Some(message)) = (fields.next(), fields.next()) else { break };
        if kind.starts_with("CONFLICT") {
            for path in paths {
                conflicted.notes.entry(path.to_owned()).or_default().push((kind.to_owned(), message.trim().to_owned()));
            }
        }
    }
    Some(conflicted)
}

/// Cuts what `git merge-file --zdiff3` wrote (with the labels `target`, `base` and `source`, and markers `marker` long)
/// into pieces; none if its markers do not pair up.
fn pieces(merged: &str, marker: usize) -> Option<Vec<MergePiece>> {
    enum At {
        Same,
        Target,
        Base,
        Source,
    }
    let open = format!("{} target", "<".repeat(marker));
    let parted = format!("{} base", "|".repeat(marker));
    let divider = "=".repeat(marker);
    let close = format!("{} source", ">".repeat(marker));
    let mut pieces = Vec::new();
    let (mut same, mut target, mut base, mut source) = (String::new(), String::new(), String::new(), String::new());
    let mut at = At::Same;
    for line in merged.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        match at {
            At::Same if bare == open => {
                if !same.is_empty() {
                    pieces.push(MergePiece::Same { text: std::mem::take(&mut same) });
                }
                at = At::Target;
            }
            At::Same => same.push_str(line),
            At::Target if bare == parted => at = At::Base,
            At::Target if bare == divider => at = At::Source,
            At::Target => target.push_str(line),
            At::Base if bare == divider => at = At::Source,
            At::Base => base.push_str(line),
            At::Source if bare == close => {
                pieces.push(MergePiece::Conflict {
                    target: std::mem::take(&mut target),
                    source: std::mem::take(&mut source),
                    base: std::mem::take(&mut base),
                });
                at = At::Same;
            }
            At::Source => source.push_str(line),
        }
    }
    if !matches!(at, At::Same) {
        return None;
    }
    if !same.is_empty() {
        pieces.push(MergePiece::Same { text: same });
    }
    Some(pieces)
}

/// Whether a mode is a file's (not a link's, or another repository's).
fn is_file(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

/// The mode of a file written from both its versions: the one changed from where they part, if one is.
fn merged_mode(base: Option<&Staged>, target: &Staged, source: &Staged) -> String {
    if target.mode == source.mode || base.is_some_and(|b| b.mode == target.mode) {
        source.mode.clone()
    } else {
        target.mode.clone()
    }
}

/// The length of markers no line of `texts` can be taken for: longer than any run of `<`, `|`, `=` or `>` a line begins
/// with.
fn marker_length(texts: &[&str]) -> usize {
    let longest = texts
        .iter()
        .flat_map(|text| text.lines())
        .filter_map(|line| {
            let first = line.chars().next().filter(|c| matches!(c, '<' | '|' | '=' | '>'))?;
            Some(line.chars().take_while(|c| *c == first).count())
        })
        .max()
        .unwrap_or(0);
    MARKER.max(longest + 1)
}

/// Git ends each side of a conflict with a line end, even at the end of a file that had none: taken off again there,
/// for each version that had none.
fn keep_final_line_ends(pieces: &mut [MergePiece], base: &str, target: &str, source: &str) {
    let Some(MergePiece::Conflict { target: ours, source: theirs, base: parted }) = pieces.last_mut() else { return };
    for (side, original) in [(ours, target), (theirs, source), (parted, base)] {
        if !original.is_empty() && !original.ends_with('\n') {
            let cut = side.strip_suffix("\r\n").or_else(|| side.strip_suffix('\n')).map(str::len);
            if let Some(cut) = cut {
                side.truncate(cut);
            }
        }
    }
}

/// Merges `source` into `target` without a working tree: none if it merges cleanly.
async fn merge(git: &Git, repo: &FsPath, target: &str, source: &str) -> ApiResult<Option<Conflicted>> {
    let ran = git.run(repo, &["merge-tree", "--write-tree", "-z", target, source], None, 4 << 20).await?;
    if ran.truncated {
        return Err(ApiError::BadRequest("Too many files conflict to resolve them here: merge with git.".into()));
    }
    match ran.code {
        Some(0) => Ok(None),
        Some(1) => {
            let conflicted = parse_merge_tree(&ran.text()).ok_or_else(|| {
                tracing::error!("git merge-tree said what Polybius could not read");
                ApiError::Internal
            })?;
            // A name that is not UTF-8 would be written back changed: such files are resolved with git.
            if let Some(path) = conflicted.files.keys().find(|p| p.contains('\u{fffd}')) {
                return Err(ApiError::BadRequest(
                    words("{path} has a name Polybius cannot write back: resolve these conflicts with git.").with("path", path),
                ));
            }
            Ok(Some(conflicted))
        }
        _ => {
            tracing::error!("git merge-tree failed: {}", ran.stderr);
            Err(ApiError::BadRequest("These branches cannot be merged by Polybius.".into()))
        }
    }
}

/// The size of each object (those git has).
async fn sizes(git: &Git, repo: &FsPath, objects: &HashSet<&String>) -> ApiResult<HashMap<String, i64>> {
    let input: String = objects.iter().map(|o| format!("{o}\n")).collect();
    let ran =
        git.run(repo, &["cat-file", "--batch-check=%(objectname) %(objectsize)"], Some(input.into_bytes()), 1 << 20).await?;
    Ok(ran
        .text()
        .lines()
        .filter_map(|line| {
            let (object, size) = line.split_once(' ')?;
            Some((object.to_owned(), size.trim().parse().ok()?))
        })
        .collect())
}

/// A file's bytes as text: none if they are not (not UTF-8, or with a NUL as binary files have), or too long.
async fn text_of(git: &Git, repo: &FsPath, object: &str) -> ApiResult<Option<String>> {
    let ran = git.run(repo, &["cat-file", "blob", object], None, MAX_TEXT as usize).await?;
    if !ran.ok || ran.truncated || ran.stdout.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(ran.stdout).ok())
}

/// A folder of its own, in the repository's folder, removed once git has read what was written in it.
struct TemporaryFolder(PathBuf);

impl Drop for TemporaryFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Two text versions of a file and where they part (an empty text: the file began empty) merged by git, in pieces.
/// Git reads them from files: `git merge-file --object-id`, which would read them from the repository, stops on a bug
/// of git's own (as of 2.53).
async fn merged_pieces(git: &Git, repo: &FsPath, base: &str, target: &str, source: &str) -> ApiResult<Option<Vec<MergePiece>>> {
    merged_pieces_as(git, repo, "--zdiff3", base, target, source).await
}

/// `merged_pieces`, in the style `style` (`--zdiff3`, or `--diff3`, where each conflict keeps every line each side
/// wrote, even those both sides share).
async fn merged_pieces_as(
    git: &Git,
    repo: &FsPath,
    style: &str,
    base: &str,
    target: &str,
    source: &str,
) -> ApiResult<Option<Vec<MergePiece>>> {
    let folder = TemporaryFolder(repo.join(format!("polybius-merge{}", crate::files::temporary_name(""))));
    let written = async {
        tokio::fs::create_dir(&folder.0).await?;
        for (name, text) in [("target", target), ("base", base), ("source", source)] {
            tokio::fs::write(folder.0.join(name), text).await?;
        }
        Ok::<_, std::io::Error>(())
    };
    if let Err(e) = written.await {
        tracing::error!("Could not write the versions to merge: {e}");
        return Err(ApiError::Internal);
    }
    let path = |name: &str| folder.0.join(name).to_string_lossy().into_owned();
    let (target_path, base_path, source_path) = (path("target"), path("base"), path("source"));
    let marker = marker_length(&[base, target, source]);
    let marker_size = format!("--marker-size={marker}");
    // As git merges (histogram), with what both sides share kept out of the conflicts (zdiff3), unless asked otherwise.
    let args = [
        "merge-file",
        "-p",
        style,
        "--diff-algorithm=histogram",
        &marker_size,
        "-L",
        "target",
        "-L",
        "base",
        "-L",
        "source",
        &target_path,
        &base_path,
        &source_path,
    ];
    let ran = git.run(repo, &args, None, 4 * MAX_TEXT as usize).await?;
    // Its exit code counts the conflicts (at most 127); beyond, git failed.
    if ran.truncated || !matches!(ran.code, Some(0..=127)) {
        tracing::warn!("git merge-file failed: {}", ran.stderr);
        return Ok(None);
    }
    let Some(mut cut) = String::from_utf8(ran.stdout).ok().and_then(|text| pieces(&text, marker)) else { return Ok(None) };
    keep_final_line_ends(&mut cut, base, target, source);
    Ok(Some(cut))
}

/// Whether a file is an append-only log, where each side only adds entries at the end: `Log.md`, a name ending so
/// (`DevLog.md`), or `LOG.md`, in any folder.
pub(crate) fn is_log(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with("Log.md") || name == "LOG.md"
}

/// What came of merging two commits, the conflicts in append-only logs resolved (see `merge_keeping_logs`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Merged {
    /// The merged tree, and the logs whose conflicts were resolved by keeping both sides (none: it merged cleanly).
    Tree { tree: String, logs: Vec<String> },
    /// Other files conflict, or a log that cannot be merged so: every file that conflicts.
    Conflicts(Vec<String>),
}

/// A log merged with both sides kept: what both versions agree on, and in each conflict the target's lines, then the
/// source's, without markers.
fn both_kept(pieces: &[MergePiece]) -> String {
    let mut text = String::new();
    for piece in pieces {
        match piece {
            MergePiece::Same { text: same } => text.push_str(same),
            MergePiece::Conflict { target, source, .. } => {
                text.push_str(target);
                if !target.is_empty() && !target.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(source);
            }
        }
    }
    text
}

/// Merges `source` into `target` without a working tree. When only append-only logs conflict (see `is_log`), each is
/// resolved by keeping both sides: in each conflict, the target's lines first, then the source's, so the entries both
/// added at the end stay, the newest last. Any other conflict is left to a person.
pub(crate) async fn merge_keeping_logs(git: &Git, repo: &FsPath, target: &str, source: &str) -> ApiResult<Merged> {
    let ran = git.run(repo, &["merge-tree", "--write-tree", "-z", target, source], None, 4 << 20).await?;
    let text = ran.text();
    let conflicted = match ran.code {
        Some(0 | 1) if ran.truncated => return Err(ApiError::BadRequest("Too many files conflict to merge here.".into())),
        Some(0) => {
            let tree = text.split('\0').next().unwrap_or_default().trim().to_owned();
            if !is_object_id(&tree) {
                tracing::error!("git merge-tree said what Polybius could not read");
                return Err(ApiError::Internal);
            }
            return Ok(Merged::Tree { tree, logs: Vec::new() });
        }
        Some(1) => parse_merge_tree(&text).ok_or_else(|| {
            tracing::error!("git merge-tree said what Polybius could not read");
            ApiError::Internal
        })?,
        _ => {
            tracing::error!("git merge-tree failed: {}", ran.stderr);
            return Err(ApiError::BadRequest("These branches cannot be merged by Polybius.".into()));
        }
    };
    let mut files: Vec<String> = conflicted.files.keys().chain(conflicted.notes.keys()).cloned().collect();
    files.sort();
    files.dedup();
    let unresolvable = files.is_empty()
        || files.len() > MAX_FILES
        || files
            .iter()
            .any(|path| !is_log(path) || path.contains('\u{fffd}') || path.split('/').any(crate::edits::is_git_name));
    if unresolvable {
        return Ok(Merged::Conflicts(files));
    }
    let mut written = Vec::new();
    for path in &files {
        // Only a conflict in a text file's lines (not a file deleted on one side, renamed, or where a folder is).
        let Some([base, Some(ours), Some(theirs)]) = conflicted.files.get(path) else { return Ok(Merged::Conflicts(files)) };
        let in_lines =
            conflicted.notes.get(path).is_none_or(|notes| notes.iter().all(|(kind, _)| kind == "CONFLICT (contents)"));
        if !in_lines || !is_file(&ours.mode) || !is_file(&theirs.mode) || base.as_ref().is_some_and(|b| !is_file(&b.mode)) {
            return Ok(Merged::Conflicts(files));
        }
        let parted = match base {
            Some(base) => text_of(git, repo, &base.object).await?,
            None => Some(String::new()),
        };
        let (Some(parted), Some(target_text), Some(source_text)) =
            (parted, text_of(git, repo, &ours.object).await?, text_of(git, repo, &theirs.object).await?)
        else {
            return Ok(Merged::Conflicts(files));
        };
        // (diff3: each side keeps the blank line it began its entry with.)
        let Some(cut) = merged_pieces_as(git, repo, "--diff3", &parted, &target_text, &source_text).await? else {
            return Ok(Merged::Conflicts(files));
        };
        let object = git.write_blob(repo, both_kept(&cut).into_bytes()).await?;
        written.push((merged_mode(base.as_ref(), ours, theirs), object, path));
    }
    let tree = crate::edits::tree_with(git, repo, Some(&conflicted.tree), &[], &written).await?;
    Ok(Merged::Tree { tree, logs: files.clone() })
}

/// What git said of a file that the versions alone do not tell (a rename, a file where a folder is; everything, if
/// `unusual`), its branches named rather than their commits.
fn note_of(notes: Option<&[(String, String)]>, unusual: bool, names: [(&str, &str); 2]) -> Option<String> {
    let told = |kind: &str| matches!(kind, "CONFLICT (contents)" | "CONFLICT (modify/delete)" | "CONFLICT (binary)");
    // Without git's heading (`CONFLICT (rename/delete): `), which the interface says its own way.
    let said: Vec<&str> = notes?
        .iter()
        .filter(|(kind, _)| unusual || !told(kind))
        .map(|(_, message)| {
            message.strip_prefix("CONFLICT (").and_then(|m| m.split_once("): ")).map_or(message.as_str(), |(_, m)| m)
        })
        .collect();
    if said.is_empty() {
        return None;
    }
    let mut text = said.join(" ");
    for (commit, name) in names {
        // A path git made (`thing~<commit>`) keeps its commit, as the path shown does.
        let kept = format!("~{commit}");
        text = text.replace(&kept, "\u{1}").replace(commit, name).replace('\u{1}', &kept);
    }
    Some(text)
}

/// `GET /api/pulls/{id}/conflicts`: what conflicts when the target is merged into an open pull request's branch, each
/// text file in pieces (nothing once it merges cleanly).
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<PullConflicts>> {
    let (pull, channel) = accessible_pull(&state, id, &me).await?;
    if pull.state != PullState::Open {
        return Err(ApiError::BadRequest("Only an open pull request has conflicts to resolve.".into()));
    }
    let (_, _, repo) = hosted(&state, channel.id, &me).await?;
    let target = state.git.branch(&repo, &pull.target).await?;
    let source = state.git.branch(&repo, &pull.source).await?;
    let Some(conflicted) = merge(&state.git, &repo, &target, &source).await? else {
        return Ok(Json(PullConflicts { target, source, files: Vec::new(), notes: Vec::new() }));
    };
    if conflicted.files.len() > MAX_FILES {
        return Err(ApiError::BadRequest(
            words("{count} files conflict, more than Polybius resolves: merge {target} into {source} with git, then push.")
                .with("count", conflicted.files.len())
                .with("target", &pull.target)
                .with("source", &pull.source),
        ));
    }
    let objects: HashSet<&String> = conflicted.files.values().flatten().flatten().map(|s| &s.object).collect();
    let sizes = sizes(&state.git, &repo, &objects).await?;
    let size = |s: &Staged| sizes.get(&s.object).copied().unwrap_or(0);
    let names = [(target.as_str(), pull.target.as_str()), (source.as_str(), pull.source.as_str())];
    let mut files = Vec::with_capacity(conflicted.files.len());
    let mut budget = MAX_TEXTS;
    for (path, [base, ours, theirs]) in &conflicted.files {
        let weight = [base, ours, theirs].iter().filter_map(|v| v.as_ref()).map(size).sum::<i64>();
        let pieces = match (ours, theirs) {
            (Some(t), Some(s)) if [t, s].iter().all(|v| is_file(&v.mode) && size(v) <= MAX_TEXT) && weight <= budget => {
                budget -= weight;
                let (git, repo) = (&state.git, repo.as_path());
                match (text_of(git, repo, &t.object).await?, text_of(git, repo, &s.object).await?) {
                    (Some(target), Some(source)) => {
                        // Where they part, if that is text too; else as if the file began empty.
                        let parted = match base {
                            Some(b) if is_file(&b.mode) && size(b) <= MAX_TEXT => text_of(git, repo, &b.object).await?,
                            _ => None,
                        };
                        merged_pieces(git, repo, &parted.unwrap_or_default(), &target, &source).await?
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        // Where a file is in neither version, or in one without where they part, git's own words say what happened.
        let unusual = (ours.is_none() && theirs.is_none()) || (base.is_none() && (ours.is_none() || theirs.is_none()));
        let version = |s: &Option<Staged>| s.as_ref().map(|s| FileVersion { mode: s.mode.clone(), size: size(s) });
        files.push(ConflictFile {
            path: path.clone(),
            base: version(base),
            target: version(ours),
            source: version(theirs),
            pieces,
            note: note_of(conflicted.notes.get(path).map(Vec::as_slice), unusual, names),
        });
    }
    // Git may stop on what concerns no file in particular (a folder renamed two ways): what it said is shown, and the
    // merge committed as git leaves it.
    let notes = if files.is_empty() {
        let mut said: Vec<String> = conflicted.notes.values().flatten().map(|(_, message)| message.clone()).collect();
        said.sort();
        said.dedup();
        said.into_iter().filter_map(|m| note_of(Some(&[(String::new(), m)]), true, names)).collect()
    } else {
        Vec::new()
    };
    Ok(Json(PullConflicts { target, source, files, notes }))
}

/// `POST /api/pulls/{id}/resolve`: every file that conflicts, resolved as chosen, committed to the pull request's branch
/// as a merge of the target into it, by whoever resolved them; said in the conversation as a push. Refused if either
/// branch moved since the conflicts were read.
pub async fn resolve(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<ResolvePull>,
) -> ApiResult<(StatusCode, Json<Committed>)> {
    to_completion(async move {
        let (_, channel) = accessible_pull(&state, id, &me).await?;
        if !is_object_id(&form.target) || !is_object_id(&form.source) {
            return Err(ApiError::BadRequest("These conflicts were read at commits that do not exist.".into()));
        }
        if form.files.len() > MAX_FILES {
            return Err(ApiError::BadRequest("Too many files conflict to resolve them here: merge with git.".into()));
        }
        let mut seen = HashSet::new();
        // The texts written are stored first (git keeps an object only once something uses it): nothing waits on them.
        let mut written: HashMap<&str, String> = HashMap::new();
        let (_, _, repo) = hosted(&state, channel.id, &me).await?;
        for file in &form.files {
            if !seen.insert(file.path.as_str()) {
                return Err(ApiError::BadRequest(words("{path} is resolved twice.").with("path", &file.path)));
            }
            if let Resolved::Text { text } = &file.resolved {
                if text.len() > MAX_RESOLVED {
                    return Err(ApiError::BadRequest(
                        words("{path} is too long to write from here: resolve it with git.").with("path", &file.path),
                    ));
                }
                // As a change from the web, git's own files are not written (only one of their versions kept).
                if file.path.split('/').any(crate::edits::is_git_name) {
                    return Err(ApiError::BadRequest(
                        words("{path} is not written from here: keep one of its versions.").with("path", &file.path),
                    ));
                }
                written.insert(file.path.as_str(), state.git.write_blob(&repo, text.clone().into_bytes()).await?);
            }
        }

        // No push, merge or other commit moves the branches meanwhile.
        let lock = state.git.push_lock(channel.id);
        let Ok(_push) = tokio::time::timeout(Duration::from_secs(30), lock.lock()).await else {
            return Err(ApiError::Conflict("A push to this repository is under way: try again in a moment.".into()));
        };
        // Read again under the lock: the repository may have been removed, the pull request merged or closed.
        let (_, repository, repo) = hosted(&state, channel.id, &me).await?;
        crate::folders::flush_drafts(&state, channel.id, &repo).await?;
        let pull = pull_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        if pull.state != PullState::Open {
            return Err(ApiError::BadRequest("Only an open pull request has conflicts to resolve.".into()));
        }
        let target = state.git.branch(&repo, &pull.target).await?;
        let source = state.git.branch(&repo, &pull.source).await?;
        let moved = |name: &str| {
            ApiError::Conflict(
                words(
                    "{name} moved since you began: look at the conflicts again (what you chose is kept where the files did \
                 not change).",
                )
                .with("name", name),
            )
        };
        if !source.eq_ignore_ascii_case(&form.source) {
            return Err(moved(&pull.source));
        }
        // The target may have gone on meanwhile (a note saved there): the conflicts read are those with the commit it was
        // at, which is merged as it was, as long as the target only went forward from it.
        let target = if target.eq_ignore_ascii_case(&form.target) {
            target
        } else if state.git.contains(&repo, &form.target, &target).await == Some(true) {
            form.target.to_lowercase()
        } else {
            return Err(moved(&pull.target));
        };
        let Some(conflicted) = merge(&state.git, &repo, &target, &source).await? else {
            return Err(ApiError::Conflict("It merges cleanly now: there is nothing left to resolve.".into()));
        };
        if let Some(missing) = conflicted.files.keys().find(|path| !seen.contains(path.as_str())) {
            return Err(ApiError::BadRequest(
                words("Resolve every file that conflicts: {missing} is not resolved yet.").with("missing", missing),
            ));
        }

        let mut removed: Vec<&String> = Vec::new();
        let mut added: Vec<(String, String, &String)> = Vec::new();
        for file in &form.files {
            let Some((path, [base, ours, theirs])) = conflicted.files.get_key_value(&file.path) else {
                return Err(ApiError::BadRequest(words("{path} does not conflict.").with("path", &file.path)));
            };
            let kept = |version: &Option<Staged>| {
                version
                    .as_ref()
                    .map(|v| (v.mode.clone(), v.object.clone(), path))
                    .ok_or_else(|| ApiError::BadRequest(words("{path} has no such version to keep.").with("path", path)))
            };
            match &file.resolved {
                Resolved::Text { .. } => {
                    let (Some(t), Some(s)) = (ours, theirs) else {
                        return Err(ApiError::BadRequest(
                            words("{path} cannot be written: keep one of its versions.").with("path", path),
                        ));
                    };
                    if !is_file(&t.mode) || !is_file(&s.mode) {
                        return Err(ApiError::BadRequest(
                            words("{path} is not a text file: keep one of its versions.").with("path", path),
                        ));
                    }
                    let object = written.get(path.as_str()).cloned().ok_or(ApiError::Internal)?;
                    added.push((merged_mode(base.as_ref(), t, s), object, path));
                }
                Resolved::Target => added.push(kept(ours)?),
                Resolved::Source => added.push(kept(theirs)?),
                Resolved::Base => added.push(kept(base)?),
                Resolved::Deleted => removed.push(path),
            }
        }
        let tree = crate::edits::tree_with(&state.git, &repo, Some(&conflicted.tree), &removed, &added).await?;

        let identity = Identity::of(&me, &state.public_origin);
        let summary = format!("Merge {} into {}", pull.target, pull.source);
        let message = format!("{summary}\n\nResolves the conflicts of pull request #{}: {}\n", pull.number, pull.title);
        let made = state
            .git
            .run_as(
                &repo,
                &["commit-tree", &tree, "-p", &source, "-p", &target],
                Some(message.into_bytes()),
                1024,
                Some(&identity),
            )
            .await?;
        let commit = made.text().trim().to_owned();
        if !made.ok || !is_object_id(&commit) {
            tracing::error!("git commit-tree failed: {}", made.stderr);
            return Err(ApiError::Internal);
        }
        let before = state.git.refs(&repo).await?;
        // The branch moves only from where the conflicts were read.
        let branch = format!("refs/heads/{}", pull.source);
        let reason = format!("resolve the conflicts of pull request #{}", pull.number);
        let moved = state
            .git
            .run_as(&repo, &["update-ref", "-m", &reason, &branch, &commit, &source], None, 1024, Some(&identity))
            .await?;
        if !moved.ok {
            return Err(ApiError::Conflict(words("{branch} moved meanwhile: try again.").with("branch", &pull.source)));
        }
        crate::announce::said_in_channel(&state, &me, channel.id, &repository.name, &repo, &before).await;
        Ok((
            StatusCode::CREATED,
            Json(Committed {
                branch: pull.source.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_tree_output_is_read() {
        let (tree, a, b, c) = ("1".repeat(40), "a".repeat(40), "b".repeat(40), "c".repeat(40));
        let output = format!(
            "{tree}\0100644 {a} 1\tx.txt\0100644 {b} 2\tx.txt\0100755 {c} 3\tx.txt\0100644 {a} 1\tgone\0100644 {b} 3\tgone\0\0\
             1\0x.txt\0Auto-merging\0Auto-merging x.txt\n\0\
             1\0gone\0CONFLICT (modify/delete)\0CONFLICT (modify/delete): gone deleted in T and modified in S.\n\0"
        );
        let read = parse_merge_tree(&output).unwrap();
        assert_eq!(read.tree, tree);
        assert_eq!(read.files.len(), 2);
        let x = &read.files["x.txt"];
        assert_eq!(x[2].as_ref().unwrap().mode, "100755");
        assert!(read.files["gone"][1].is_none());
        let said = "CONFLICT (modify/delete): gone deleted in T and modified in S.";
        assert_eq!(read.notes["gone"], vec![("CONFLICT (modify/delete)".to_owned(), said.to_owned())]);
        assert!(!read.notes.contains_key("x.txt"));
        assert!(parse_merge_tree("not a tree\0").is_none());
    }

    #[test]
    fn merged_text_is_cut_into_pieces() {
        let (open, parted, divider, close) = (
            format!("{} target", "<".repeat(MARKER)),
            format!("{} base", "|".repeat(MARKER)),
            "=".repeat(MARKER),
            format!("{} source", ">".repeat(MARKER)),
        );
        let merged = format!("one\r\n{open}\r\nTWO dev\r\n{parted}\r\ntwo\r\n{divider}\r\nTWO feat\r\n{close}\r\n=======\nend");
        assert_eq!(
            pieces(&merged, MARKER).unwrap(),
            vec![
                MergePiece::Same { text: "one\r\n".into() },
                MergePiece::Conflict { target: "TWO dev\r\n".into(), source: "TWO feat\r\n".into(), base: "two\r\n".into() },
                MergePiece::Same { text: "=======\nend".into() },
            ]
        );
        assert!(pieces(&format!("a\n{open}\nb\n"), MARKER).is_none());
        assert_eq!(pieces("plain\n", MARKER).unwrap(), vec![MergePiece::Same { text: "plain\n".into() }]);
    }

    #[test]
    fn markers_outrun_the_files_own() {
        assert_eq!(marker_length(&["a\n<<<<<<< b\n"]), MARKER);
        assert_eq!(marker_length(&["x", &format!("{}\n", "=".repeat(60))]), 61);
    }

    #[test]
    fn a_file_without_a_final_line_end_keeps_none() {
        let mut cut = vec![
            MergePiece::Same { text: "one\n".into() },
            MergePiece::Conflict { target: "dev\n".into(), source: "feat\r\n".into(), base: "two\n".into() },
        ];
        keep_final_line_ends(&mut cut, "one\ntwo\n", "one\ndev", "one\r\nfeat");
        assert_eq!(cut[1], MergePiece::Conflict { target: "dev".into(), source: "feat".into(), base: "two\n".into() });
    }

    #[test]
    fn notes_name_the_branches() {
        let (t, s) = ("a".repeat(40), "b".repeat(40));
        let notes = vec![
            ("CONFLICT (contents)".to_owned(), "CONFLICT (add/add): Merge conflict in x".to_owned()),
            (
                "CONFLICT (file/directory)".to_owned(),
                format!("CONFLICT (file/directory): directory in the way of x from {t}; moving it to x~{t} instead."),
            ),
        ];
        let names = [(t.as_str(), "dev"), (s.as_str(), "feature")];
        assert_eq!(
            note_of(Some(&notes), false, names).unwrap(),
            format!("directory in the way of x from dev; moving it to x~{t} instead.")
        );
        assert!(note_of(Some(&notes[..1]), false, names).is_none());
        assert!(note_of(Some(&notes[..1]), true, names).is_some());
    }

    #[test]
    fn logs_are_known_by_their_names() {
        for log in ["Log.md", "notes/Log.md", "a/b/DevLog.md", "LOG.md", "x/LOG.md"] {
            assert!(is_log(log), "{log}");
        }
        for other in ["log.md", "Logs.md", "Log.md.bak", "src/main.rs", "Log.md/README.md", "CHANGELOG.md"] {
            assert!(!is_log(other), "{other}");
        }
    }

    #[test]
    fn a_log_keeps_both_sides_the_targets_first() {
        let cut = vec![
            MergePiece::Same { text: "# Log\n".into() },
            MergePiece::Conflict { target: "\n## dev\n".into(), source: "\n## feat\n".into(), base: String::new() },
            MergePiece::Same { text: "end\n".into() },
            MergePiece::Conflict { target: "last".into(), source: "more\n".into(), base: String::new() },
        ];
        assert_eq!(both_kept(&cut), "# Log\n\n## dev\n\n## feat\nend\nlast\nmore\n");
    }

    #[test]
    fn modes_follow_the_side_that_changed() {
        let v = |mode: &str| Staged { mode: mode.into(), object: String::new() };
        assert_eq!(merged_mode(Some(&v("100644")), &v("100644"), &v("100755")), "100755");
        assert_eq!(merged_mode(Some(&v("100644")), &v("100755"), &v("100644")), "100755");
        assert_eq!(merged_mode(None, &v("100755"), &v("100755")), "100755");
    }
}
