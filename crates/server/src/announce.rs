//! What a change to a hosted repository says in its channel: the branches and tags it moved, and the commits it
//! brought, as a message from whoever made it (a commit from the web, a merge, a resolution). The agents read it as text.

use std::path::{Path as FsPath, PathBuf};

use polybius_protocol::{CommitSummary, Id, Push, RefUpdate, User};

use crate::{AppState, repos::Refs};

/// How many branches and tags one message names (the rest are counted).
const MAX_REFS: usize = 50;

/// Says in the channel what a change to the repository moved (its refs as they were `before`), as whoever made it, points
/// the repository's `HEAD` at a branch that exists, and marks merged the pull requests the change merged.
pub async fn said_in_channel(state: &AppState, user: &User, channel_id: Id, name: &str, path: &FsPath, before: &Refs) {
    let Ok(after) = state.git.refs(path).await else { return };
    // A channel's repository is the channel: it goes by the name people see (the one given, if it cannot be read).
    let channel_name =
        crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten().map(|c| c.shown_name().to_owned());
    let name = channel_name.as_deref().filter(|n| !n.is_empty()).unwrap_or(name);
    let mut changed: Vec<&String> =
        before.keys().chain(after.keys()).filter(|r| before.get(*r).map(|v| &v.0) != after.get(*r).map(|v| &v.0)).collect();
    changed.sort_by_key(|r| (r.starts_with("refs/tags/"), (*r).clone()));
    changed.dedup();
    if changed.is_empty() {
        return;
    }
    let more = changed.len().saturating_sub(MAX_REFS);
    changed.truncate(MAX_REFS);
    let mut known: Vec<String> = before.values().map(|(_, commit)| commit.clone()).collect();
    known.sort();
    known.dedup();
    let mut refs = Vec::new();
    for full in changed {
        let tag = full.starts_with("refs/tags/");
        let short = full.strip_prefix("refs/heads/").or_else(|| full.strip_prefix("refs/tags/")).unwrap_or(full);
        let was = before.get(full).map(|(_, commit)| commit.clone());
        let now = after.get(full).map(|(_, commit)| commit.clone());
        let (commits, total) = match &now {
            Some(tip) if !tag => state.git.new_commits(path, tip, &known).await,
            _ => (Vec::new(), 0),
        };
        let forced = match (&was, &now) {
            (Some(was), Some(now)) if !tag => !state.git.is_ancestor(path, was, now).await,
            _ => false,
        };
        refs.push(RefUpdate { name: short.to_owned(), tag, before: was, after: now, forced, commits, total });
    }
    let push = Push { repository: name.to_owned(), refs, more: i64::try_from(more).unwrap_or(i64::MAX), merged: None };
    if let Err(e) = crate::chat::post_push(state, channel_id, user, &describe(&push), &push).await {
        tracing::warn!("A push to {name} could not be said in its channel: {e}");
    }
    state.git.settle_head(path, &after).await;
    crate::pulls::settle_after_push(state, user, channel_id, path, before, &after).await;
}

fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// Who a commit is by, in words: its author, and its committer when another (`Ada, with Claude`: the agent's work,
/// for whoever asked).
fn by(commit: &CommitSummary) -> String {
    match &commit.committer {
        Some(committer) => format!("{}, with {committer}", commit.author),
        None => commit.author.clone(),
    }
}

/// A push in words, as the message's text (what the agents read).
pub fn describe(push: &Push) -> String {
    let mut lines = Vec::new();
    for update in &push.refs {
        let commits = |n: i64| {
            if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") }
        };
        if let Some(pull) = &push.merged {
            lines.push(format!(
                "Merged pull request #{}: {} into {} in {}:",
                pull.number, pull.title, update.name, push.repository
            ));
            for commit in &update.commits {
                lines.push(format!("- {} {} ({})", short(&commit.id), commit.summary, by(commit)));
            }
            continue;
        }
        let line = match (&update.before, &update.after, update.tag) {
            (_, None, true) => format!("Deleted the tag {} in {}.", update.name, push.repository),
            (_, None, false) => {
                format!("Deleted the branch {} in {}.", update.name, push.repository)
            }
            (_, Some(at), true) => format!("Tagged {} at {} in {}.", update.name, short(at), push.repository),
            (None, Some(_), false) if update.total == 0 => {
                format!("Created the branch {} in {}.", update.name, push.repository)
            }
            (None, Some(_), false) => {
                format!("Created the branch {} in {} with {}:", update.name, push.repository, commits(update.total))
            }
            (Some(_), Some(at), false) if update.forced && update.total == 0 => {
                format!("Force-pushed {} in {} back to {}.", update.name, push.repository, short(at))
            }
            (Some(_), Some(at), false) if update.total == 0 => {
                format!("Moved {} in {} to {}.", update.name, push.repository, short(at))
            }
            (Some(_), Some(_), false) => format!(
                "{} {} to {} in {}:",
                if update.forced { "Force-pushed" } else { "Pushed" },
                commits(update.total),
                update.name,
                push.repository
            ),
        };
        lines.push(line);
        for commit in &update.commits {
            lines.push(format!("- {} {} ({})", short(&commit.id), commit.summary, by(commit)));
        }
        if update.total > update.commits.len() as i64 {
            lines.push(format!("- and {} more", update.total - update.commits.len() as i64));
        }
    }
    if push.more > 0 {
        lines.push(format!("And {} more branches and tags.", push.more));
    }
    lines.join("\n")
}

/// Where the hosted repositories live, for `main.rs` to make at start.
pub fn root_in(data: &FsPath) -> PathBuf {
    data.join("repositories")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_made_for_someone_names_both() {
        let commit = |id: &str, summary: &str, committer: Option<&str>| CommitSummary {
            id: id.repeat(40),
            summary: summary.into(),
            author: "Ada".into(),
            time: 0,
            committer: committer.map(str::to_owned),
        };
        let update = RefUpdate {
            name: "dev".into(),
            tag: false,
            before: Some("c".repeat(40)),
            after: Some("a".repeat(40)),
            forced: false,
            commits: vec![commit("a", "feat: the engine", Some("Claude")), commit("b", "docs: the notes", None)],
            total: 2,
        };
        let push = Push { repository: "engine".into(), refs: vec![update], more: 0, merged: None };
        assert_eq!(
            describe(&push),
            "Pushed 2 commits to dev in engine:\n- aaaaaaa feat: the engine (Ada, with Claude)\n- bbbbbbb docs: the notes (Ada)"
        );
    }
}
