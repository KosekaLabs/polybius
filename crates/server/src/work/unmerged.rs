//! The agent's work left on branches of their own, not on their channel's main branch: commits that clashed with what
//! the main branch got meanwhile, work stopped or cut short by a restart, work kept from an earlier request, commits
//! held for their authorship (see `authorship`). Each such branch is kept in the database until its commits reach the
//! main branch, or a design branch (`design/…`, see `designs`) for a design's work, or the branch is gone; the agent is
//! told of the ones it may merge as each of its turns begins, so none is forgotten; those held for their authorship it
//! is told to leave, for a head decides them. Each branch is its agent's, by its name (`<username>/…`, see
//! `work::branch_off`): an agent is told only of its own. When someone else's change to a channel's repository (a
//! person's push, a pull request merged, another agent's work) takes one of them onto the main branch or a design
//! branch, or deletes it, its agent is told so where that work was asked (see `after_change`).

use std::collections::{HashMap, hash_map::Entry};

use polybius_protocol::{Id, User};

use crate::{AppState, db::RowIds, jobs::Place};

/// How many branches the agent is told of at once (the others are counted).
const TOLD_AT_MOST: usize = 20;

/// A branch the agent's work went onto, not on its channel's main branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unmerged {
    pub channel: Id,
    pub branch: String,
    /// Why it is there: `clashing`, `stopped`, `kept`, `rewritten` or `removed` (the agent was taken out of the
    /// channel); `authorship` (held for whom its commits are attributed to, until a head decides), `authorship-denied`
    /// (a head denied or withdrew them), `authorship-outdated` (settled with no one left to decide them), `instructions` (held for
    /// the instructions they change: `AGENTS.md`, `CLAUDE.md`, `.claude/…`, until the channel's leads or a head
    /// decide), `instructions-denied`, `instructions-outdated`, or `approved` (held only for commits another card held,
    /// which was approved since).
    pub why: String,
    /// The files that clashed, if it clashed; the commits held, if they were held for a card.
    pub files: Vec<String>,
    /// The place the work was asked in, if known.
    pub place: Option<Place>,
}

/// Keeps a branch the agent's work went onto.
pub(crate) async fn record(state: &AppState, unmerged: &Unmerged) {
    let conn = state.db.conn().await;
    let kept = conn
        .execute(
            "INSERT OR REPLACE INTO agent_branches (channel_id, branch, why, files, place_channel, place_thread, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (
                unmerged.channel,
                unmerged.branch.as_str(),
                unmerged.why.as_str(),
                unmerged.files.join("\n"),
                crate::db::key_of(unmerged.place.map(|p| p.0)),
                crate::db::key_of(unmerged.place.and_then(|p| p.1)),
                crate::db::now(),
            ),
        )
        .await;
    if let Err(e) = kept {
        tracing::error!("Could not keep the agent's branch {} of channel {}: {e}", unmerged.branch, unmerged.channel);
    }
}

/// The branches of a channel that hold the agent's commits for a card (for their authorship, or for the instructions
/// they change: waiting, denied, or settled with no one left to decide them).
pub(crate) async fn held(state: &AppState, channel: Id) -> Vec<Unmerged> {
    use super::authorship::{DENIED, HELD, INSTRUCTIONS_DENIED, INSTRUCTIONS_HELD, INSTRUCTIONS_OUTDATED, OUTDATED};
    let held = [HELD, DENIED, OUTDATED, INSTRUCTIONS_HELD, INSTRUCTIONS_DENIED, INSTRUCTIONS_OUTDATED];
    kept(state, Some(channel)).await.into_iter().filter(|u| held.contains(&u.why.as_str())).collect()
}

/// Says why a kept branch is there from now on.
pub(crate) async fn set_why(state: &AppState, channel: Id, branch: &str, why: &str) {
    let conn = state.db.conn().await;
    let set =
        conn.execute("UPDATE agent_branches SET why = ?1 WHERE channel_id = ?2 AND branch = ?3", (why, channel, branch)).await;
    if let Err(e) = set {
        tracing::error!("Could not change why the agent's branch {branch} of channel {channel} is kept: {e}");
    }
}

/// Forgets a kept branch (its commits have another home now).
pub(crate) async fn forget(state: &AppState, channel: Id, branch: &str) {
    let conn = state.db.conn().await;
    let forgot = conn.execute("DELETE FROM agent_branches WHERE channel_id = ?1 AND branch = ?2", (channel, branch)).await;
    if let Err(e) = forgot {
        tracing::error!("Could not forget the agent's branch {branch} of channel {channel}: {e}");
    }
}

/// The branches kept (of one channel, or of all), oldest first.
async fn kept(state: &AppState, channel: Option<Id>) -> Vec<Unmerged> {
    let conn = state.db.conn().await;
    let rows = conn
        .query(
            "SELECT channel_id, branch, why, files, place_channel, place_thread FROM agent_branches
             WHERE ?1 = '' OR channel_id = ?1 ORDER BY created_at, branch",
            [crate::db::key_of(channel)],
        )
        .await;
    let mut rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("Could not read the agent's branches: {e}");
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> Result<Unmerged, turso::Error> {
            let files: String = row.get(3)?;
            let (place_channel, place_thread) = (row.id_if_any(4)?, row.id_if_any(5)?);
            Ok(Unmerged {
                channel: row.id(0)?,
                branch: row.get(1)?,
                why: row.get(2)?,
                files: files.lines().filter(|f| !f.is_empty()).map(str::to_owned).collect(),
                place: place_channel.map(|channel| (channel, place_thread)),
            })
        };
        match read() {
            Ok(unmerged) => found.push(unmerged),
            Err(e) => tracing::error!("Could not read one of the agent's branches: {e}"),
        }
    }
    found
}

/// Whether `branch` is the agent `username`'s (`<username>/…`).
pub(crate) fn is_of(branch: &str, username: &str) -> bool {
    branch.strip_prefix(username).is_some_and(|rest| rest.starts_with('/'))
}

/// What became of a kept branch that is no longer kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gone {
    /// Its commits are on its channel's main branch, or on one of its design branches (named).
    Merged(String),
    /// The branch is gone, or its repository.
    Deleted,
}

/// Forgets the branches (of one channel, or of all) whose commits have reached their channel's main branch (or one of its
/// design branches, `design/…`), or which are gone. Answers those left, each with the name of its channel's main branch.
pub(crate) async fn sweep(state: &AppState, channel: Option<Id>) -> Vec<(Unmerged, String)> {
    swept(state, channel).await.0
}

/// After `by` changed the repository of the channel `channel` (a push, a pull request merged, an agent's work brought
/// in): the agents' branches there that the change took onto the main branch, or deleted, are forgotten, and each
/// agent whose branch it was, unless it made the change itself, is told so, where that work was asked (into its
/// session there, its turn under way or else its next input, never a turn of its own; kept for its `notices` tool).
pub(crate) async fn after_change(state: &AppState, channel: Id, by: &User) {
    let gone = swept(state, Some(channel)).await.1;
    if gone.is_empty() {
        return;
    }
    let agents = crate::agents::all(state).await;
    let name = match crate::chat::channel_by_id(&state.db, channel).await {
        Ok(Some(channel)) => format!("#{}", channel.shown_name()),
        _ => "its channel".to_owned(),
    };
    for (branch, how) in gone {
        let Some(agent) = agents.iter().find(|a| is_of(&branch.branch, &a.username)) else { continue };
        if agent.id == by.id {
            continue;
        }
        let said = told_gone(&by.display_name, &branch.branch, &name, &how);
        let at = branch.place.unwrap_or((channel, None));
        // (Its work was for whom asked it there; the notice is the agent's own to act on.)
        crate::work::note_for(state, at, agent.id, by.id, &said).await;
        tracing::info!("{} was told that {} took its branch {} off its list", agent.username, by.username, branch.branch);
    }
}

/// What an agent is told when `by` took its branch `branch` (in the channel `channel`) off its list (`how`).
fn told_gone(by: &str, branch: &str, channel: &str, how: &Gone) -> String {
    match how {
        Gone::Merged(main) => format!(
            "{by} brought your branch {branch} into {main} in {channel}: its commits are on {main} now, and it is no \
             longer among your `unmerged`."
        ),
        Gone::Deleted => format!(
            "{by} deleted your branch {branch} in {channel}, which held work not on its main branch: it is no longer \
             among your `unmerged`. If that work is still wanted, ask {by} or whoever asked for it."
        ),
    }
}

/// `sweep`, answering also the branches it forgot, each with what became of it.
async fn swept(state: &AppState, channel: Option<Id>) -> (Vec<(Unmerged, String)>, Vec<(Unmerged, Gone)>) {
    // Each repository's branches and main branch, read once.
    let mut repositories: HashMap<Id, Option<(crate::repos::Refs, String)>> = HashMap::new();
    let mut left = Vec::new();
    let mut gone = Vec::new();
    for unmerged in kept(state, channel).await {
        let repo = state.git.path_of(unmerged.channel);
        let read = match repositories.entry(unmerged.channel) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => new.insert(match state.git.refs(&repo).await {
                Ok(refs) if repo.is_dir() => crate::repos::self_head(&state.git, &repo).await.ok().map(|head| (refs, head)),
                _ => None,
            }),
        };
        // (A repository that cannot be read now keeps its branches listed.)
        let Some((refs, head)) = read else {
            if repo.is_dir() {
                left.push((unmerged, "the main branch".to_owned()));
            } else {
                gone.push((unmerged, Gone::Deleted));
            }
            continue;
        };
        let main = head.strip_prefix("refs/heads/").unwrap_or(head).to_owned();
        let tip = refs.get(&format!("refs/heads/{}", unmerged.branch)).map(|(_, commit)| commit.clone());
        let on_main = refs.get(head).map(|(_, commit)| commit.clone());
        let mut merged = match (&tip, &on_main) {
            (None, _) => Some(Gone::Deleted),
            (Some(tip), Some(on_main)) if tip == on_main || state.git.contains(&repo, tip, on_main).await == Some(true) => {
                Some(Gone::Merged(main.clone()))
            }
            (Some(_), _) => None,
        };
        // A design's work belongs on its design branch (`design/…`), never on the main branch: once it is there, it
        // has its home.
        if let (None, Some(tip)) = (&merged, &tip) {
            let designs = refs.range("refs/heads/design/".to_owned()..).take_while(|(n, _)| n.starts_with("refs/heads/design/"));
            for (name, (_, design)) in designs {
                if tip == design || state.git.contains(&repo, tip, design).await == Some(true) {
                    merged = Some(Gone::Merged(name.trim_start_matches("refs/heads/").to_owned()));
                    break;
                }
            }
        }
        match merged {
            Some(how) => gone.push((unmerged, how)),
            None => left.push((unmerged, main)),
        }
    }
    if !gone.is_empty() {
        let conn = state.db.conn().await;
        for (unmerged, _) in &gone {
            let forgot = conn
                .execute(
                    "DELETE FROM agent_branches WHERE channel_id = ?1 AND branch = ?2",
                    (unmerged.channel, unmerged.branch.as_str()),
                )
                .await;
            if let Err(e) = forgot {
                tracing::error!("Could not forget the agent's branch {}: {e}", unmerged.branch);
            }
        }
    }
    (left, gone)
}

/// One of the agent's branches not on its main branch yet, as it is told of it (and as its `unmerged` tool lists it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    /// The channel, as `#name`.
    pub channel: String,
    pub branch: String,
    /// Its channel's repository, as the agent's container shows it.
    pub repository: String,
    /// Why it is there, in words.
    pub why: String,
    /// Its work was asked in the place the agent works in.
    pub here: bool,
    /// Its commits wait for a card (held for their authorship or the instructions they change, or denied): the
    /// agent leaves it.
    pub held: bool,
}

/// The agent `me`'s branches not on their main branch yet that `asker` may have it merge (in the channels it may change
/// for them, every channel for a head), those whose work was asked in `place` marked, oldest first.
pub(crate) async fn listed(state: &AppState, me: &User, asker: &User, place: Option<Place>) -> Vec<Listed> {
    let left = sweep(state, None).await;
    if left.is_empty() {
        return Vec::new();
    }
    let Ok(channels) = crate::chat::all_channels(&state.db).await else { return Vec::new() };
    let mut found = Vec::new();
    for (unmerged, main) in left.iter().filter(|(u, _)| is_of(&u.branch, &me.username)) {
        let Some(channel) = channels.iter().find(|c| c.id == unmerged.channel) else { continue };
        if !crate::access::reaches_every_channel(asker) && !channel.members.contains(&asker.id) {
            continue;
        }
        let (why, held) = match unmerged.why.as_str() {
            "clashing" if unmerged.files.is_empty() => (format!("it clashed with {main}"), false),
            "clashing" => (format!("it clashed with {main} in {}", unmerged.files.join(", ")), false),
            "stopped" => ("unfinished: stopped, failed or cut short by a restart".to_owned(), false),
            "kept" => ("unfinished, from an earlier request".to_owned(), false),
            "rewritten" => (format!("it does not build on {main}"), false),
            super::REMOVED => ("you were taken out of the channel while you worked".to_owned(), false),
            "approved" => ("held for the authorship of commits a head approved since".to_owned(), false),
            super::authorship::HELD => ("waiting for a head's decision".to_owned(), true),
            super::authorship::DENIED => ("a head denied or withdrew them".to_owned(), true),
            super::authorship::OUTDATED => ("no one was left to decide them".to_owned(), true),
            super::authorship::INSTRUCTIONS_HELD => {
                ("they change instructions: waiting for the channel's leads or a head".to_owned(), true)
            }
            super::authorship::INSTRUCTIONS_DENIED => ("they change instructions, and were denied or withdrawn".to_owned(), true),
            super::authorship::INSTRUCTIONS_OUTDATED => {
                ("they change instructions, and no one was left to decide them".to_owned(), true)
            }
            other => (other.to_owned(), false),
        };
        found.push(Listed {
            channel: format!("#{}", channel.name),
            branch: unmerged.branch.clone(),
            // (Its repository as the agent's container shows it.)
            repository: super::view::repository(&super::view::name(channel)).display().to_string(),
            why,
            here: place.is_some() && unmerged.place == place,
            held,
        });
    }
    found
}

/// What the agent `me` is told of its branches not on their main branch yet, as a turn begins in `place` for `asker`:
/// those in the channels it may change for them (every channel, for a head), the ones from this place marked. None if
/// there are none.
pub(crate) async fn told(state: &AppState, me: &User, asker: &User, place: Place) -> Option<String> {
    let (mut lines, mut held) = (Vec::new(), Vec::new());
    for found in listed(state, me, asker, Some(place)).await {
        let here = if found.here { "; from this conversation" } else { "" };
        let line = format!("- {}: {} in {} ({}{here})", found.channel, found.branch, found.repository, found.why);
        if found.held { held.push(line) } else { lines.push(line) }
    }
    let listed = |mut lines: Vec<String>| {
        let more = lines.len().saturating_sub(TOLD_AT_MOST);
        lines.truncate(TOLD_AT_MOST);
        if more > 0 {
            lines.push(format!("- and {more} more"));
        }
        lines.join("\n")
    };
    let mut told = Vec::new();
    if !lines.is_empty() {
        told.push(format!(
            "Some of your earlier work is not on the main branch yet, but on branches of its own in the channels' \
             repositories:\n{}\nMerge each into the main branch in its copy, in this turn: `git fetch <repository> \
             <branch>`, then `git merge FETCH_HEAD`, resolving what clashes, and commit. Finish an unfinished one first, \
             or ask whoever asked for it. If one should not go in, say so, and record it with `git merge -s ours \
             FETCH_HEAD`. A branch is no longer listed once its commits are on the main branch.",
            listed(lines)
        ));
    }
    if !held.is_empty() {
        told.push(format!(
            "These branches hold commits of yours that wait for a card (attributed to someone else than whom you worked \
             for, or you, which a head alone decides; or changing instructions: an AGENTS.md, a CLAUDE.md, a \
             CLAUDE.local.md, anything in a .claude folder or the root's .mcp.json, which the channel's leads or a head \
             decide):\n{}\nLeave them: never merge them yourself; if their changes are still wanted, ask whoever \
             asked for them.",
            listed(held)
        ));
    }
    (!told.is_empty()).then(|| told.join("\n\n"))
}
