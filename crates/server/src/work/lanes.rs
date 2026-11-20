//! An agent's lanes: the local branches it keeps in a copy beside the main one (work it carries on over several
//! sessions, often each in a worktree of its own), which a new copy would lose. A resident session's own copies are
//! cloned with only the main branch and removed when it closes, and a shared copy that cannot be made right is made
//! anew: so before a copy goes, every local branch but the main one is kept, as a bundle, with the records of its
//! worktrees (`.git/worktrees`, as an archive), in the agent's own folder (`lanes/<channel>`, outside every copy and
//! outside its container); and a copy made anew gets them back, those it has not already, its session told which.
//!
//! An agent may have several sessions at once (a conversation, its wake-ups), each with its own copy, which close at
//! different times: what one keeps never drops what another kept. A copy notes, as it is made ready, the lanes it began
//! with (`.git/polybius-lanes`); keeping its lanes then drops only those it began with and deleted, and carries over
//! every other kept before (from the earlier bundle and archive). A copy with no such note drops none.
//!
//! The worktrees themselves live where the agent made them (its home, say), which outlives its sessions; their records
//! name them, and the copy, by the paths its container shows, which every session's container shows alike, so they hold
//! again once put back. Everything here runs in the chores' container, as the copies' other git commands do: Polybius
//! never reads a copy's files itself.

use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};

use super::{Copy, copy_git, in_folder, real_folders, system_program};
use crate::AppState;

/// What each copy made anew got back, by its path, until its session is told (see `told`).
static CAME_BACK: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

/// Where the agent's lanes in `copy`'s channel are kept.
fn folder(state: &AppState, copy: &Copy) -> PathBuf {
    state.layout.agent().join("lanes").join(copy.channel.id.to_string())
}

/// A path as the commands are given it.
fn text(path: &FsPath) -> String {
    path.to_string_lossy().into_owned()
}

/// The local branches of a copy, by their full names.
async fn branches(state: &AppState, copy: &Copy) -> Result<Vec<String>, String> {
    let listed = copy_git(state, &copy.path, None, &["for-each-ref", "--format=%(refname)", "refs/heads"], &[]).await?;
    Ok(listed.lines().map(str::trim).filter(|r| !r.is_empty()).map(str::to_owned).collect())
}

/// Whether a copy has worktrees' records.
async fn has_worktrees(state: &AppState, copy: &Copy) -> bool {
    let sh = system_program("sh");
    let asked = in_folder(state, &copy.path, None, &[&sh, "-c", "test -d .git/worktrees && echo yes || true"], &[]).await;
    asked.is_ok_and(|said| said.trim() == "yes")
}

/// The names of a copy's worktrees' records (`.git/worktrees/<name>`).
async fn worktree_names(state: &AppState, copy: &Copy) -> Vec<String> {
    let sh = system_program("sh");
    let listed = in_folder(state, &copy.path, None, &[&sh, "-c", "ls -1 .git/worktrees 2>/dev/null || true"], &[]).await;
    listed.unwrap_or_default().lines().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect()
}

/// Where a copy notes the lanes it began with (see `began`).
const BEGAN: &str = ".git/polybius-lanes";

/// Notes the lanes `copy` begins with, as it is made ready (those that came back included): those it no longer has once
/// it goes were deleted in it, and are kept no more (see `keep`). Lines `branch <ref>` and `worktree <name>`.
pub(super) async fn began(state: &AppState, copy: &Copy) {
    if !copy.writable {
        return;
    }
    let main = format!("refs/heads/{}", copy.main);
    let lines: Vec<String> = match branches(state, copy).await {
        Ok(branches) => branches.into_iter().filter(|b| *b != main).map(|b| format!("branch {b}")).collect(),
        Err(problem) => {
            tracing::warn!("The agent's lanes in channel {} could not be noted: {problem}", copy.channel.id);
            return;
        }
    };
    let lines = lines.into_iter().chain(worktree_names(state, copy).await.into_iter().map(|n| format!("worktree {n}")));
    let mut args = vec![system_program("sh"), "-c".into(), format!("printf '%s\\n' \"$@\" > {BEGAN}"), "sh".into()];
    args.extend(lines);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(problem) = in_folder(state, &copy.path, None, &args, &[]).await {
        tracing::warn!("The agent's lanes in channel {} could not be noted: {problem}", copy.channel.id);
    }
}

/// What a copy noted it began with (see `began`): none if it noted nothing.
async fn began_with(state: &AppState, copy: &Copy) -> Option<Vec<String>> {
    let sh = system_program("sh");
    let script = format!("test -f {BEGAN} && echo noted && cat {BEGAN} || true");
    let said = in_folder(state, &copy.path, None, &[&sh, "-c", &script], &[]).await.ok()?;
    let mut lines = said.lines();
    (lines.next() == Some("noted")).then(|| lines.map(str::to_owned).collect())
}

/// Keeps the lanes of `copy`, which is about to go (its session closes, or it is made anew): its local branches but the
/// main one, and its worktrees' records, in place of those kept before. With none, nothing is kept.
pub(super) async fn keep(state: &AppState, copy: &Copy) {
    if !copy.writable {
        return;
    }
    if let Err(problem) = try_keep(state, copy).await {
        tracing::warn!("The agent's lanes in channel {} could not be kept: {problem}", copy.channel.id);
    }
}

async fn try_keep(state: &AppState, copy: &Copy) -> Result<(), String> {
    let main = format!("refs/heads/{}", copy.main);
    let folder = folder(state, copy);
    let (bundle, records) = (folder.join("lanes.bundle"), folder.join("worktrees.tar"));
    // What was kept before, from the agent's other sessions too, is carried over: all but what this copy began with and
    // no longer has (deleted in it), and what it has (its own wins).
    let began = began_with(state, copy).await.unwrap_or_default();
    let mut lanes: Vec<String> = branches(state, copy).await?.into_iter().filter(|b| *b != main).collect();
    if bundle.is_file() {
        let bundle_text = text(&bundle);
        let heads = copy_git(state, &copy.path, None, &["bundle", "list-heads", &bundle_text], &[]).await?;
        for head in heads.lines().filter_map(|l| l.split_whitespace().nth(1)) {
            let deleted = began.iter().any(|b| b.strip_prefix("branch ") == Some(head));
            if head == main || !head.starts_with("refs/heads/") || deleted || lanes.iter().any(|b| b == head) {
                continue;
            }
            let spec = format!("{head}:{head}");
            copy_git(state, &copy.path, None, &["fetch", "--quiet", "--no-tags", &bundle_text, &spec], &[]).await?;
            lanes.push(head.to_owned());
        }
    }
    if records.is_file() {
        let tar = system_program("tar");
        let listed = in_folder(state, &copy.path, None, &[&tar, "-tf", &text(&records)], &[]).await?;
        let here = worktree_names(state, copy).await;
        let mut carried: Vec<String> = Vec::new();
        for name in listed.lines().filter_map(|l| l.strip_prefix("worktrees/")).filter_map(|l| l.split('/').next()) {
            let deleted = began.iter().any(|b| b.strip_prefix("worktree ") == Some(name));
            if name.is_empty() || deleted || here.iter().any(|n| n == name) || carried.iter().any(|n| n == name) {
                continue;
            }
            carried.push(name.to_owned());
        }
        if !carried.is_empty() {
            let records_text = text(&records);
            let mut args = vec![tar.as_str(), "-C", ".git", "-xf", records_text.as_str()];
            let entries: Vec<String> = carried.iter().map(|n| format!("worktrees/{n}")).collect();
            args.extend(entries.iter().map(String::as_str));
            in_folder(state, &copy.path, None, &args, &[]).await?;
        }
    }
    let worktrees = has_worktrees(state, copy).await;
    if lanes.is_empty() && !worktrees {
        if folder.exists() {
            std::fs::remove_dir_all(&folder).map_err(|e| format!("could not empty {}: {e}", folder.display()))?;
        }
        return Ok(());
    }
    real_folders(state.layout.root(), &folder)?;
    let rm = system_program("rm");
    in_folder(state, &copy.path, None, &[&rm, "-f", "--", &text(&bundle), &text(&records)], &[]).await?;
    if !lanes.is_empty() {
        let bundle_text = text(&bundle);
        let mut args = vec!["bundle", "create", "--quiet", bundle_text.as_str()];
        args.extend(lanes.iter().map(String::as_str));
        copy_git(state, &copy.path, None, &args, &[]).await?;
    }
    if worktrees {
        let tar = system_program("tar");
        in_folder(state, &copy.path, None, &[&tar, "-C", ".git", "-cf", &text(&records), "worktrees"], &[]).await?;
    }
    tracing::info!("The agent's {} lane(s) in channel {} are kept", lanes.len(), copy.channel.id);
    Ok(())
}

/// Gives a copy made anew the lanes kept for its channel: each branch it has not (never the main one), and the
/// worktrees' records if it has none. What came back is kept for its session to be told (see `told`).
pub(super) async fn restore(state: &AppState, copy: &Copy) {
    if !copy.writable {
        return;
    }
    match try_restore(state, copy).await {
        Ok(Some(said)) => {
            CAME_BACK.lock().unwrap_or_else(PoisonError::into_inner).insert(copy.path.clone(), said);
        }
        Ok(None) => {}
        Err(problem) => tracing::warn!("The agent's lanes in channel {} could not come back: {problem}", copy.channel.id),
    }
}

async fn try_restore(state: &AppState, copy: &Copy) -> Result<Option<String>, String> {
    let folder = folder(state, copy);
    let (bundle, records) = (folder.join("lanes.bundle"), folder.join("worktrees.tar"));
    let (has_bundle, has_records) = (bundle.is_file(), records.is_file());
    if !has_bundle && !has_records {
        return Ok(None);
    }
    let main = format!("refs/heads/{}", copy.main);
    let mut came = Vec::new();
    if has_bundle {
        let bundle_text = text(&bundle);
        let here = branches(state, copy).await?;
        let heads = copy_git(state, &copy.path, None, &["bundle", "list-heads", &bundle_text], &[]).await?;
        for head in heads.lines().filter_map(|l| l.split_whitespace().nth(1)) {
            if head == main || !head.starts_with("refs/heads/") || here.iter().any(|b| b == head) {
                continue;
            }
            let spec = format!("{head}:{head}");
            copy_git(state, &copy.path, None, &["fetch", "--quiet", "--no-tags", &bundle_text, &spec], &[]).await?;
            came.push(head.trim_start_matches("refs/heads/").to_owned());
        }
    }
    let mut worktrees = Vec::new();
    if has_records && !has_worktrees(state, copy).await {
        let tar = system_program("tar");
        in_folder(state, &copy.path, None, &[&tar, "-C", ".git", "-xf", &text(&records)], &[]).await?;
        let listed = copy_git(state, &copy.path, None, &["worktree", "list", "--porcelain"], &[]).await.unwrap_or_default();
        // (The first is the copy itself.)
        worktrees = listed.lines().filter_map(|l| l.strip_prefix("worktree ")).skip(1).map(str::to_owned).collect();
    }
    if came.is_empty() && worktrees.is_empty() {
        return Ok(None);
    }
    let mut said = format!("Your lanes in #{} came back from your earlier sessions:", copy.channel.name);
    if !came.is_empty() {
        said.push_str(&format!(" the branches {}", came.join(", ")));
    }
    if !worktrees.is_empty() {
        if !came.is_empty() {
            said.push(';');
        }
        said.push_str(&format!(" the records of the worktrees {}", worktrees.join(", ")));
    }
    said.push_str(". (Polybius keeps every local branch of your copies, and their worktrees' records, for your next session.)");
    tracing::info!("{} lane(s) of the agent's came back in channel {}", came.len(), copy.channel.id);
    Ok(Some(said))
}

/// What the session working in `copies` is told of the lanes that came back into them, if any (taken: told once).
pub(super) fn told(copies: &[Copy]) -> Option<String> {
    let mut came = CAME_BACK.lock().unwrap_or_else(PoisonError::into_inner);
    let said: Vec<String> = copies.iter().filter_map(|c| came.remove(&c.path)).collect();
    (!said.is_empty()).then(|| said.join("\n"))
}
