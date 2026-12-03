//! Comments on the lines of a pull request's changes. Each is a reply in the pull request's thread (its discussion),
//! anchored to a line of one file in the version it was written on, and quoting the lines of the patch up to it, so
//! that the thread, and the agents reading it, see what it is about. The changes shown later place it again: a line
//! that later commits only moved keeps its comments; one they changed leaves them on an earlier version.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{OldId, LineAnchor, LineComment, LineKind, Message, NewAnchor, PatchLine, PullState, Side, User};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    chat::message_by_id,
    db::Db,
    error::{ApiError, ApiResult},
    repos::{hosted, is_object_id},
};

/// How many lines of the patch before the one commented on are quoted with it.
const QUOTED_BEFORE: usize = 3;
/// The most characters of a quoted line kept.
const MAX_QUOTED: usize = 300;

/// A hunk of a patch: where it starts and how many lines it spans, before and after.
type Hunk = (i64, i64, i64, i64);

/// Two versions of a file: the repository, the commits, the path.
type Versions = (PathBuf, String, String, String);

/// The hunks already read between two versions of a file: they never change, so placing the comments again (each
/// time someone looks) reads git only for what is new.
static FOLLOWED: LazyLock<Mutex<HashMap<Versions, Vec<Hunk>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// How many are kept, at most (all are forgotten past it).
const MAX_FOLLOWED: usize = 4096;

fn side_text(side: Side) -> &'static str {
    match side {
        Side::Old => "old",
        Side::New => "new",
    }
}

fn side_from(text: &str) -> Side {
    if text == "old" { Side::Old } else { Side::New }
}

/// A patch's lines with their numbers, in order; `None` where a hunk begins (what comes before it is elsewhere in the
/// file).
fn patch_lines(patch: &str) -> Vec<Option<PatchLine>> {
    let (mut old, mut new) = (0i64, 0i64);
    let mut lines = Vec::new();
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("@@") {
            // "@@ -12,5 +12,7 @@ context"
            let mut numbers = rest.split_whitespace();
            old = numbers.next().and_then(|n| n.trim_start_matches('-').split(',').next()?.parse().ok()).unwrap_or(0);
            new = numbers.next().and_then(|n| n.trim_start_matches('+').split(',').next()?.parse().ok()).unwrap_or(0);
            lines.push(None);
            continue;
        }
        let (kind, text) = match line.as_bytes().first() {
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Removed, &line[1..]),
            // "\ No newline at end of file"
            Some(b'\\') => continue,
            Some(b' ') => (LineKind::Kept, &line[1..]),
            _ => (LineKind::Kept, line),
        };
        let (before, after) = match kind {
            LineKind::Added => (None, Some(new)),
            LineKind::Removed => (Some(old), None),
            LineKind::Kept => (Some(old), Some(new)),
        };
        if before.is_some() {
            old += 1;
        }
        if after.is_some() {
            new += 1;
        }
        let text = text.chars().take(MAX_QUOTED).collect();
        lines.push(Some(PatchLine { kind, old: before, new: after, text }));
    }
    lines
}

/// The lines a comment on `line` of `side` quotes from `patch`: a few before it in its hunk, then itself; none if the
/// patch does not show that line. A line added or kept is on the new side; a line removed, on the old.
pub fn excerpt(patch: &str, side: Side, line: i64) -> Option<Vec<PatchLine>> {
    let lines = patch_lines(patch);
    let at = lines.iter().position(|l| {
        l.as_ref().is_some_and(|l| match side {
            Side::New => l.kind != LineKind::Removed && l.new == Some(line),
            Side::Old => l.kind == LineKind::Removed && l.old == Some(line),
        })
    })?;
    let mut start = at;
    while start > 0 && at - start < QUOTED_BEFORE && lines[start - 1].is_some() {
        start -= 1;
    }
    Some(lines[start..=at].iter().flatten().cloned().collect())
}

/// A patch's hunks as `git diff -U0` heads them: where each starts and how many lines it spans, before and after.
fn hunks(text: &str) -> Vec<Hunk> {
    let range = |text: &str| -> Option<(i64, i64)> {
        let mut parts = text.splitn(2, ',');
        let start = parts.next()?.parse().ok()?;
        let count = match parts.next() {
            Some(count) => count.parse().ok()?,
            None => 1,
        };
        Some((start, count))
    };
    text.lines()
        .filter_map(|line| {
            let mut parts = line.strip_prefix("@@ -")?.split_whitespace();
            let (old_start, old_count) = range(parts.next()?)?;
            let (new_start, new_count) = range(parts.next()?.strip_prefix('+')?)?;
            Some((old_start, old_count, new_start, new_count))
        })
        .collect()
}

/// Where `line` of a file went in a later version, given the hunks between them: moved by what changed above it, or
/// none if it changed itself.
fn follow(hunks: &[Hunk], line: i64) -> Option<i64> {
    let mut offset = 0;
    for &(old_start, old_count, _, new_count) in hunks {
        if old_count == 0 {
            // Lines added after `old_start`: those up to it stay where they were.
            if line <= old_start {
                return Some(line + offset);
            }
        } else if line < old_start {
            return Some(line + offset);
        } else if line < old_start + old_count {
            return None;
        }
        offset += new_count - old_count;
    }
    Some(line + offset)
}

/// The hunks between a file's version in `from` and in `to` (none if git cannot tell, or the file is binary).
async fn hunks_between(state: &AppState, repo: &std::path::Path, from: &str, to: &str, path: &str) -> Option<Vec<Hunk>> {
    let key = (repo.to_path_buf(), from.to_owned(), to.to_owned(), path.to_owned());
    if let Some(hunks) = FOLLOWED.lock().ok().and_then(|known| known.get(&key).cloned()) {
        return Some(hunks);
    }
    // A path is only a path, never a pattern or magic (`:(glob)`).
    let env = [("GIT_LITERAL_PATHSPECS".to_owned(), "1".to_owned())];
    let args =
        ["diff-tree", "-r", "-p", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", from, to, "--", path];
    let ran = state.git.run_with(repo, &args, None, 8 << 20, &env).await.ok()?;
    let text = ran.text();
    if !ran.ok || ran.truncated || text.lines().any(|l| l.starts_with("Binary files ")) {
        return None;
    }
    let found = hunks(&text);
    if let Ok(mut known) = FOLLOWED.lock() {
        if known.len() >= MAX_FOLLOWED {
            known.clear();
        }
        known.insert(key, found.clone());
    }
    Some(found)
}

/// The anchor of a reply about to be posted in the thread of `thread_root`, in the conversation `channel_id`: the
/// thread must be a pull request's, the changes named the ones it shows now (from where its branches part to its tip;
/// as they stood, once merged or closed), and the line one of theirs.
pub async fn resolve(
    state: &AppState,
    channel_id: OldId,
    me: &User,
    thread_root: Option<OldId>,
    new: &NewAnchor,
) -> ApiResult<LineAnchor> {
    // Only a member learns anything of the conversation's messages.
    crate::chat::accessible_channel(&state.db, channel_id, me).await?;
    let elsewhere = || ApiError::BadRequest("A line is commented on in its pull request's thread.".into());
    let root = message_by_id(&state.db, thread_root.ok_or_else(elsewhere)?)
        .await?
        .filter(|m| m.channel_id == channel_id)
        .ok_or_else(elsewhere)?;
    let root = match root.thread_root {
        Some(id) => message_by_id(&state.db, id).await?.ok_or_else(elsewhere)?,
        None => root,
    };
    let pull = root.pull.ok_or_else(elsewhere)?;
    let gone = || ApiError::BadRequest("This line is not among these changes.".into());
    if !is_object_id(&new.base) || !is_object_id(&new.head) || new.line < 1 {
        return Err(gone());
    }
    let (_, _, repo) = hosted(state, channel_id, me).await?;
    let (base, head) = match pull.state {
        PullState::Open => {
            let target = state.git.branch(&repo, &pull.target).await?;
            let source = state.git.branch(&repo, &pull.source).await?;
            (state.git.merge_base(&repo, &target, &source).await?, Some(source))
        }
        PullState::Merged | PullState::Closed => crate::pulls::recorded(&state.db, pull.id).await?,
    };
    if base.as_deref() != Some(new.base.as_str()) || head.as_deref() != Some(new.head.as_str()) {
        return Err(ApiError::Conflict("These changes moved on since you opened them: look at them again.".into()));
    }
    let (files, _) = state.git.changes(&repo, Some(&new.base), &new.head).await?;
    let file = files
        .iter()
        .find(|f| match new.side {
            Side::New => f.path == new.path,
            Side::Old => f.old_path.as_deref().unwrap_or(&f.path) == new.path,
        })
        .ok_or_else(gone)?;
    let excerpt = excerpt(file.patch.as_deref().ok_or_else(gone)?, new.side, new.line).ok_or_else(gone)?;
    let commit = match new.side {
        Side::Old => new.base.clone(),
        Side::New => new.head.clone(),
    };
    Ok(LineAnchor { pull_id: pull.id, path: new.path.clone(), side: new.side, line: new.line, commit, excerpt })
}

/// Records the anchor of the message `message_id`, just written.
pub async fn record(db: &Db, message_id: OldId, anchor: &LineAnchor) -> ApiResult<()> {
    let excerpt = serde_json::to_string(&anchor.excerpt).map_err(|_| ApiError::Internal)?;
    db.conn()
        .await
        .execute(
            "INSERT INTO line_comments (message_id, pull_id, path, side, line, commit_id, excerpt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (
                message_id,
                anchor.pull_id,
                anchor.path.as_str(),
                side_text(anchor.side),
                anchor.line,
                anchor.commit.as_str(),
                excerpt.as_str(),
            ),
        )
        .await?;
    Ok(())
}

/// Fills in the anchors of the replies among `messages` that comment on a line.
pub async fn attach(db: &Db, messages: &mut [Message]) -> ApiResult<()> {
    let ids: Vec<turso::Value> = messages.iter().filter(|m| m.thread_root.is_some()).map(|m| m.id.into()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; ids.len()].join(", ");
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT message_id, pull_id, path, side, line, commit_id, excerpt FROM line_comments
                 WHERE message_id IN ({placeholders})"
            ),
            turso::params_from_iter(ids),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let id: OldId = row.get(0)?;
        let anchor = LineAnchor {
            pull_id: row.get(1)?,
            path: row.get(2)?,
            side: side_from(&row.get::<String>(3)?),
            line: row.get(4)?,
            commit: row.get(5)?,
            excerpt: serde_json::from_str(&row.get::<String>(6)?).unwrap_or_default(),
        };
        if let Some(message) = messages.iter_mut().find(|m| m.id == id) {
            message.anchor = Some(anchor);
        }
    }
    Ok(())
}

/// Forgets the anchors of messages being deleted.
pub async fn forget(db: &Db, message_ids: &[OldId]) -> ApiResult<()> {
    if message_ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; message_ids.len()].join(", ");
    db.conn()
        .await
        .execute(
            &format!("DELETE FROM line_comments WHERE message_id IN ({placeholders})"),
            turso::params_from_iter(message_ids.iter().copied()),
        )
        .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct Changes {
    base: String,
    head: String,
}

/// `GET /api/pulls/{id}/comments?base=&head=`: the comments on the lines of a pull request's changes, oldest first,
/// each placed in the changes from `base` (where the branches part) to `head` (the proposed branch's tip): on the line
/// it was written on, followed through the commits since, or on none if that line changed.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Query(changes): Query<Changes>,
) -> ApiResult<Json<Vec<LineComment>>> {
    let (pull, _) = crate::pulls::accessible_pull(&state, id, &me).await?;
    let ids: Vec<OldId> = {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT message_id FROM line_comments WHERE pull_id = ?1", [pull.id]).await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(row.get(0)?);
        }
        ids
    };
    let anchored: Vec<Message> = crate::chat::messages_by_ids(&state.db, &ids)
        .await?
        .into_iter()
        .filter(|m| m.thread_root == Some(pull.message_id) && m.anchor.as_ref().is_some_and(|a| a.pull_id == pull.id))
        .collect();
    if anchored.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let comparable = is_object_id(&changes.base) && is_object_id(&changes.head);
    let repo = match hosted(&state, pull.channel_id, &me).await {
        Ok((_, _, repo)) if comparable => Some(repo),
        _ => None,
    };
    // Within one answer, what git could not tell is not asked again.
    let mut followed: HashMap<(String, String, String), Option<Vec<Hunk>>> = HashMap::new();
    let mut placed = Vec::with_capacity(anchored.len());
    for message in anchored {
        let Some(anchor) = message.anchor.clone() else { continue };
        let target = match anchor.side {
            Side::Old => &changes.base,
            Side::New => &changes.head,
        };
        let line = if anchor.commit == *target {
            Some(anchor.line)
        } else if let Some(repo) = &repo {
            let key = (anchor.commit.clone(), target.clone(), anchor.path.clone());
            if !followed.contains_key(&key) {
                let hunks = hunks_between(&state, repo, &anchor.commit, target, &anchor.path).await;
                followed.insert(key.clone(), hunks);
            }
            followed[&key].as_deref().and_then(|hunks| follow(hunks, anchor.line))
        } else {
            None
        };
        placed.push(LineComment { message, line });
    }
    Ok(Json(placed))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "@@ -1,4 +1,5 @@\n fn main() {\n-    old();\n+    new();\n+    more();\n     done();\n@@ -20,2 +21,2 @@ fn tail() {\n-a\n+b\n c\n\\ No newline at end of file\n";

    #[test]
    fn excerpts_quote_up_to_the_line() {
        let quoted = excerpt(PATCH, Side::New, 3).unwrap();
        let texts: Vec<&str> = quoted.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["fn main() {", "    old();", "    new();", "    more();"]);
        assert_eq!(quoted.last().unwrap().kind, LineKind::Added);
        // A line removed is on the old side; a kept one on the new.
        assert_eq!(excerpt(PATCH, Side::Old, 2).unwrap().len(), 2);
        assert!(excerpt(PATCH, Side::Old, 1).is_none());
        let kept = excerpt(PATCH, Side::New, 4).unwrap();
        assert_eq!(kept.last().unwrap().old, Some(3));
        // A hunk starts the quote again.
        let second = excerpt(PATCH, Side::New, 22).unwrap();
        assert_eq!(second.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert!(excerpt(PATCH, Side::New, 9).is_none());
    }

    #[test]
    fn lines_follow_the_changes_above_them() {
        // Two lines added after line 3, line 10 changed, lines 20 and 21 removed.
        let text = "@@ -3,0 +4,2 @@\n+x\n+y\n@@ -10 +12 @@\n-a\n+b\n@@ -20,2 +21,0 @@\n-c\n-d\n";
        let found = hunks(text);
        assert_eq!(found, [(3, 0, 4, 2), (10, 1, 12, 1), (20, 2, 21, 0)]);
        assert_eq!(follow(&found, 1), Some(1));
        assert_eq!(follow(&found, 3), Some(3));
        assert_eq!(follow(&found, 4), Some(6));
        assert_eq!(follow(&found, 10), None);
        assert_eq!(follow(&found, 11), Some(13));
        assert_eq!(follow(&found, 20), None);
        assert_eq!(follow(&found, 21), None);
        assert_eq!(follow(&found, 22), Some(22));
        // A file deleted takes every line with it.
        assert_eq!(follow(&hunks("@@ -1,5 +0,0 @@\n"), 3), None);
        assert_eq!(follow(&[], 7), Some(7));
    }
}
