//! The few things an agent asks people for, decided on cards in the conversations. Every agent works unrestricted in its
//! container (no permission modes, nothing asked as it works), so what is put on a card is:
//!
//! - **A new version of the workspace's instructions** (`AGENTS.md`) the agent proposes (see `instructions`): every
//!   head decides it. Its card sits in each head's direct conversation with the agent, every copy one request: the
//!   first head to decide decides for all. Approved after the file changed, the proposal is merged into the file as it
//!   is now, if the two do not clash (else it no longer applies, and the agent is told).
//! - **A new version of a channel's own `AGENTS.md`** (at its repository's root), proposed the same way: the channel's
//!   leads and the workspace's heads decide it, on its card in the channel. Approved, Polybius commits it on the
//!   channel's main branch, by whoever approved it, merged with what changed since as the workspace's is.
//! - **Commits held for their authorship**, which are not the agent's to ask: commits it made that are attributed to
//!   someone else than whom it worked for (or itself), which Polybius holds on a branch of their own as it brings the
//!   work in (see `work::authorship`). Their card is Polybius's (shown with its mark, in its words), names the commits
//!   (short hash, subject, author) and who asked, and is posted where the work was asked, with a copy in each head's
//!   own conversation with the agent when no head is in that conversation. Only a head decides it, and it waits until
//!   one does: approved, the commits come in as they would have; denied, they stay on their branch.
//! - **Commits that change instructions** (an `AGENTS.md`, a `CLAUDE.md` or a `CLAUDE.local.md` in any folder, anything
//!   in a `.claude` folder, or the root's `.mcp.json`: see `work::authorship`), held the same way when nothing else held
//!   them: their card is Polybius's too, sits in the channel, and is decided as a
//!   proposal for its instructions is, by its leads and the workspace's heads. Held for their authorship too, theirs
//!   is the card above, which only a head decides.
//!
//! A card's copies are one request: deciding one decides them all, and each says who decided. No request expires: a
//! card waits until someone who may decide does, across restarts, and every person who may decide it finds it in their
//! "Waiting for you". Each request keeps which agent made it, for whom and where, so the agent looks its requests up
//! again with its `requests` tool (see `agent_tools`).
//!
//! Cards of kinds no longer made (what the agent asked to do as it works under a permission mode, a read of a
//! terminal) are kept as they were decided; those still waiting were retired by a migration, each saying so, and are
//! decided by no one (see `retired`).

use polybius_protocol::words::words;
use std::collections::HashMap;
use std::path::PathBuf;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    Channel, ChannelKind, Decide, Event, Id, Message, PermissionRequest, TerminalRead, User,
    access::{self, Act},
};
use serde_json::Value;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult, to_completion},
};

pub(crate) mod late;

pub(crate) use late::of_agent;
#[cfg(test)]
pub(crate) use late::told_in_tests;

/// Where the container finds this program (for each MCP server and hook it runs as).
pub const RELAY_IN_CONTAINER: &str = "/opt/polybius/polybius";

/// Where the agent answers, and so where it asks: the conversation, the thread if any, who asked, and the agent.
#[derive(Clone)]
pub struct Place {
    pub channel: Channel,
    pub thread_root: Option<Id>,
    pub asker: User,
    pub agent: User,
}

/// This program, for the container to run as an MCP server, if it is still where it started from. (Replaced since, by
/// an update say, it is not there any more until the server restarts.)
pub fn own_program() -> Result<PathBuf, String> {
    std::env::current_exe()
        .ok()
        .filter(|exe| exe.is_file())
        .ok_or_else(|| "Polybius's own program is not where it started from".into())
}

/// Opens a socket of its own for a piece of work (`kind`: what it is for), in the server's private folder outside the
/// agent's, where only the server's own user may connect.
pub fn listen(state: &AppState, kind: &str) -> Result<(tokio::net::UnixListener, PathBuf), String> {
    use std::os::unix::fs::PermissionsExt;
    static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = state.layout.request_sockets();
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_file(&dir);
        std::fs::create_dir(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not make {} private: {e}", dir.display()))?;
    // (Two opened in the same millisecond still have a socket each.)
    let n = OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let socket = dir.join(format!("{kind}-{}-{n}.sock", now()));
    let _ = std::fs::remove_file(&socket);
    let listener = crate::sockets::bind(&socket).map_err(|e| format!("could not open {}: {e}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("could not make {} private: {e}", socket.display()))?;
    Ok((listener, socket))
}

/// Opens the socket `name` in a resident session's own folder of sockets (`folder`, see `Layout::session_sockets`),
/// made anew if one was left there: the session's container sees the folder itself, so a socket opened again there (by
/// the server back from a restart) is the one it reaches.
pub fn listen_in(folder: &std::path::Path, name: &str) -> Result<(tokio::net::UnixListener, PathBuf), String> {
    use std::os::unix::fs::PermissionsExt;
    if !std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_file(folder);
        std::fs::create_dir_all(folder).map_err(|e| format!("could not make {}: {e}", folder.display()))?;
    }
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not make {} private: {e}", folder.display()))?;
    let socket = folder.join(name);
    let _ = std::fs::remove_file(&socket);
    let listener = crate::sockets::bind(&socket).map_err(|e| format!("could not open {}: {e}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("could not make {} private: {e}", socket.display()))?;
    Ok((listener, socket))
}

/// Where a resident session's own folder of sockets shows in its container.
pub const SOCKETS_IN_CONTAINER: &str = "/run/polybius/sockets";

/// Adds a socket to the container's command, at `in_container`: the socket itself, or, in a resident session's own
/// folder of sockets, the folder (at `SOCKETS_IN_CONTAINER`) and a link to the socket in it, so the socket opened again
/// there after a restart is the one the container reaches.
pub fn bind_socket(command: &mut tokio::process::Command, socket: &std::path::Path, in_folder: bool, in_container: &str) {
    match socket.parent().zip(socket.file_name()).filter(|_| in_folder) {
        Some((folder, name)) => {
            command.arg("--bind").arg(folder.as_os_str()).arg(SOCKETS_IN_CONTAINER);
            let target = std::path::Path::new("sockets").join(name);
            command.arg("--symlink").arg(target.as_os_str()).arg(in_container);
        }
        None => {
            command.arg("--bind").arg(socket.as_os_str()).arg(in_container);
        }
    }
}

/// Whether a connection comes from the server's own user (the container runs as it).
pub fn ours(stream: &tokio::net::UnixStream) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    stream.peer_cred().map(|c| c.uid()).ok() == Some(me)
}

/// A text with its first letter in lower case (`Change the workspace's AGENTS.md`: `change the workspace's AGENTS.md`).
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// What a request is: a proposal for the workspace's instructions or for a channel's, or commits held for their
/// authorship; and kinds no longer made, kept as they were decided: what the agent asked to do as it works (under a
/// permission mode), a proposal for the agents' conduct (see `conduct`), and a read of one of the admin's terminals.
const PERMISSION: &str = "permission";
const PROPOSAL: &str = "instructions";
const CHANNEL_PROPOSAL: &str = "channel-instructions";
const CONDUCT: &str = "conduct";
const TERMINAL: &str = "terminal";
const AUTHORSHIP: &str = "authorship";
const CHANNEL_COMMITS: &str = "channel-instructions-commits";

/// The outcome of a proposal a newer one of the same agent's, for the same file, took the place of (see `replacing`).
const REPLACED: &str = "replaced";

/// Who decides a card, as it says: the workspace's heads (the workspace's instructions, commits held for their
/// authorship), or the channel's leads and the heads (a channel's instructions, commits held for changing them). (Cards from before heads say `admin`: their kind tells them apart.)
const THE_HEADS: &str = "heads";
const THE_LEADS: &str = "leads";

/// What one must be allowed to do to decide a card of the kind `kind` (in its channel, for a channel's instructions).
fn power_for(kind: &str) -> Act {
    match kind {
        CHANNEL_PROPOSAL | CHANNEL_COMMITS => Act::DecideChannelInstructions,
        _ => Act::DecideForHeads,
    }
}

/// One decision or write at a time on the proposals and workspace instructions, from the check of the file to the
/// record of what was done.
pub(crate) static PROPOSALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One decision at a time on held commits, from the check of their branch to the record of what was done.
static HELD_COMMITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A request's card as it is posted: its kind, the tool, the action in words, exactly what (the summary), who decides,
/// what the card's text shows of it, for a proposal the file it replaces (none if there is none) and the whole new
/// version, kept as shown, whether it replaces an earlier waiting proposal and whether the two clashed, and whether it
/// is Polybius's own (held commits), not the agent's.
struct Card<'a> {
    kind: &'a str,
    tool: &'a str,
    action: &'a str,
    summary: &'a str,
    deciders: &'a str,
    shown: String,
    proposal: Option<(Option<&'a str>, &'a str)>,
    replaces_waiting: bool,
    replaced_clashed: bool,
    by_polybius: bool,
}

/// How many lines a proposal adds and removes, as its card says it.
fn lines_changed(diff: &crate::instructions::Diff) -> String {
    let lines = |n: usize| if n == 1 { "1 line".to_owned() } else { format!("{n} lines") };
    format!("\n({} added, {} removed: the card shows them.)\n", lines(diff.added), lines(diff.removed))
}

/// Posts a card proposing a new version of the workspace's instructions (`base`: the file as it is, none if there is
/// none; `content`: the whole new version), for every head to decide, whenever one does: in each head's direct
/// conversation with the agent, every copy one request. It takes the place of the agent's own proposal for that file
/// still waiting, if any, carrying its changes (see `replacing`): the card shows and keeps the two together. (`place`:
/// where the work was asked, where the agent is told what became of it.) Answers the request's id (its first card's).
#[cfg(test)]
pub async fn propose(state: &AppState, place: &Place, base: Option<&str>, content: &str) -> ApiResult<Id> {
    let one = PROPOSALS.lock().await;
    propose_locked(state, place, base, content, &one).await
}

/// `propose`, with `PROPOSALS` already held by the caller (so `base` was read under the same lock).
pub(crate) async fn propose_locked(
    state: &AppState,
    place: &Place,
    base: Option<&str>,
    content: &str,
    _one: &tokio::sync::MutexGuard<'_, ()>,
) -> ApiResult<Id> {
    let replaced = replacing(state, PROPOSAL, place, None, base, content).await?;
    let content = replaced.content.as_str();
    let diff = crate::instructions::diff(base.unwrap_or_default(), content);
    let action = format!("Change the workspace's {}", crate::work::INSTRUCTIONS);
    let card = Card {
        kind: PROPOSAL,
        tool: crate::work::INSTRUCTIONS,
        action: &action,
        summary: &diff.text,
        deciders: THE_HEADS,
        shown: format!("{}{}", replaced.said, lines_changed(&diff)),
        proposal: Some((base, content)),
        replaces_waiting: !replaced.replaced.is_empty(),
        replaced_clashed: replaced.clashed,
        by_polybius: false,
    };
    let heads = crate::access::heads(&state.db).await?;
    let from = match place.channel.kind {
        ChannelKind::Channel => format!(" (asked by {} in #{})", place.asker.display_name, place.channel.name),
        ChannelKind::Direct => format!(" (asked by {})", place.asker.display_name),
    };
    let body = format!(
        "May I {}?{from}{}\nEvery head is asked, each here: whoever decides first decides for all.",
        lowercase_first(&action),
        card.shown
    );
    let mut first = None;
    let mut posted: Vec<(Id, Id)> = Vec::new();
    for head in &heads {
        let direct = {
            let _gate = state.writes.lock().await;
            crate::chat::direct_between(state, head.id, place.agent.id).await
        };
        match direct {
            Ok((direct, _)) => match record(state, &direct, None, place, &body, first, &card).await {
                Ok(id) => {
                    first = first.or(Some(id));
                    posted.push((direct.id, id));
                }
                Err(e) => tracing::error!("Could not ask head {} about the agent's proposal: {e}", head.id),
            },
            Err(e) => tracing::error!("Could not open head {}'s conversation with the agent: {e}", head.id),
        }
    }
    let id = first.ok_or(ApiError::Internal)?;
    replaced.settle(state, &posted).await;
    Ok(id)
}

/// Posts a card proposing a new version of the channel `channel`'s own instructions (its repository's `AGENTS.md`;
/// `base`: the file as it is on its main branch, none if there is none; `content`: the whole new version), in that
/// channel, for its leads and the workspace's heads to decide, whenever one does. It takes the place of the agent's own
/// proposal for that file still waiting, if any, carrying its changes (see `replacing`). (`place`: where the work was
/// asked, where the agent is told what became of it.) Answers the request's id.
#[cfg(test)]
pub async fn propose_for_channel(
    state: &AppState,
    place: &Place,
    channel: &Channel,
    base: Option<&str>,
    content: &str,
) -> ApiResult<Id> {
    let one = PROPOSALS.lock().await;
    propose_for_channel_locked(state, place, channel, base, content, &one).await
}

/// `propose_for_channel`, with `PROPOSALS` already held by the caller (so `base` was read under the same lock).
pub(crate) async fn propose_for_channel_locked(
    state: &AppState,
    place: &Place,
    channel: &Channel,
    base: Option<&str>,
    content: &str,
    _one: &tokio::sync::MutexGuard<'_, ()>,
) -> ApiResult<Id> {
    let replaced = replacing(state, CHANNEL_PROPOSAL, place, Some(channel.id), base, content).await?;
    let content = replaced.content.as_str();
    let diff = crate::instructions::diff(base.unwrap_or_default(), content);
    let action = format!("Change this channel's {}", crate::work::INSTRUCTIONS);
    let card = Card {
        kind: CHANNEL_PROPOSAL,
        tool: crate::work::INSTRUCTIONS,
        action: &action,
        summary: &diff.text,
        deciders: THE_LEADS,
        shown: format!("{}{}", replaced.said, lines_changed(&diff)),
        proposal: Some((base, content)),
        replaces_waiting: !replaced.replaced.is_empty(),
        replaced_clashed: replaced.clashed,
        by_polybius: false,
    };
    let leads: Vec<String> = crate::auth::all_users(&state.db)
        .await?
        .iter()
        .filter(|u| access::leads(channel, u.id))
        .map(|u| format!("@{}", u.username))
        .collect();
    let who = if leads.is_empty() { "The channel's leads".to_owned() } else { leads.join(", ") };
    let body = format!(
        "{who}: may I {}?{}\nOnly the channel's leads and the workspace's heads can approve or deny it, in Polybius.",
        lowercase_first(&action),
        card.shown
    );
    let id = record(state, channel, None, place, &body, None, &card).await?;
    replaced.settle(state, &[(channel.id, id)]).await;
    Ok(id)
}

/// What a new proposal makes of the agent's own proposals for the same file still waiting (`kind`: which file, with
/// `channel` for a channel's): the text the new card proposes, those it replaces, whether any clashed, and what its
/// card says of them.
struct Replacing {
    content: String,
    replaced: Vec<Id>,
    clashed: bool,
    said: String,
}

impl Replacing {
    /// Once the new card is posted (`posted`: each copy `(channel_id, message_id)`): each card it replaces says so and
    /// links to the newer copy in that same conversation (never into another person's DM), everyone who sees it is
    /// told, and it waits no more. (So no two proposals of one agent for one file ever wait at once, which approved one
    /// after the other would clash.)
    async fn settle(&self, state: &AppState, posted: &[(Id, Id)]) {
        for &old in &self.replaced {
            match settle_replaced(&state.db, old, posted, self.clashed).await {
                Ok(true) => retell(state, old).await,
                Ok(false) => {}
                Err(e) => tracing::error!("The proposal {old} could not be marked as replaced: {e}"),
            }
        }
    }
}

/// The agent's own proposals for the file a card of `kind` changes (`channel`: whose, for a channel's) still waiting,
/// newest first, carried into its new one (`content`, made on `base`, the file as it is now): each brought onto the
/// file as it is now, as an approval would write it (where it clashes with what changed since, the file as it is
/// stands), then merged with what is carried so far, as git merges, both changes together (where they clash, the newer
/// stands: new > newest waiting > older waiting), and the card says so. Each change of theirs that clashes with nothing
/// is kept. (An agent proposing again means its latest wish, and never has to repeat what is still waiting.)
async fn replacing(
    state: &AppState,
    kind: &str,
    place: &Place,
    channel: Option<Id>,
    base: Option<&str>,
    content: &str,
) -> ApiResult<Replacing> {
    let waiting: Vec<(Id, Option<String>, String)> = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT r.request_id, p.base, p.content FROM agent_requests r
                 JOIN instructions_proposals p ON p.request_id = r.request_id JOIN messages m ON m.id = r.message_id
                 WHERE r.message_id = r.request_id AND r.kind = ?1 AND r.agent_id = ?2 AND r.state = 'pending'
                   AND (?3 IS NULL OR m.channel_id = ?3)
                 ORDER BY r.created_at, r.message_id",
                (kind, place.agent.id, channel),
            )
            .await?;
        let mut waiting = Vec::new();
        while let Some(row) = rows.next().await? {
            waiting.push((row.id(0)?, row.get(1)?, row.get(2)?));
        }
        waiting
    };
    let mut carried = content.to_owned();
    let mut clashed = false;
    let now = base.unwrap_or_default();
    // Newest waiting proposal first so `carried` (starting with the newest proposal) always takes precedence over
    // newer waiting proposals, which in turn take precedence over older waiting proposals.
    for (_, old_base, old_content) in waiting.iter().rev() {
        // (Onto the file as it is now: where the two clash, the file stands.)
        let (old_now, apart) = crate::instructions::merge_preferring_theirs(old_base.as_deref().unwrap_or_default(), old_content, now);
        let (merged, apart_too) = crate::instructions::merge_preferring_theirs(now, &old_now, &carried);
        carried = merged;
        clashed |= apart || apart_too;
    }
    let said = match (waiting.len(), clashed) {
        (0, _) => String::new(),
        (_, false) => "\nIt replaces my proposal still waiting for this file, and carries its changes too.\n".to_owned(),
        (_, true) => "\nIt replaces my proposal still waiting for this file. Where the two clashed, this one stands.\n".to_owned(),
    };
    Ok(Replacing { content: carried, replaced: waiting.into_iter().map(|(id, _, _)| id).collect(), clashed, said })
}

/// Posts the card of commits held for their authorship (see `work::authorship`; `action`: its title, `summary`: what
/// is kept of them, `text`: what it says of them), as Polybius's, for a head to decide: where the work was asked
/// (`place`), mentioning the heads in that conversation, and if none is, a copy in each head's own conversation with the
/// agent too. It waits until a head decides. Answers its id.
pub async fn hold_commits(state: &AppState, place: &Place, action: &str, summary: &str, text: &str) -> ApiResult<Id> {
    let channel = crate::chat::channel_by_id(&state.db, place.channel.id).await?.unwrap_or_else(|| place.channel.clone());
    let heads = crate::access::heads(&state.db).await?;
    let heads_here: Vec<&User> = heads.iter().filter(|a| channel.members.contains(&a.id)).collect();
    let card = Card {
        kind: AUTHORSHIP,
        tool: "git",
        action,
        summary,
        deciders: THE_HEADS,
        shown: String::new(),
        proposal: None,
        replaces_waiting: false,
        replaced_clashed: false,
        by_polybius: true,
    };
    let body = if heads_here.is_empty() {
        format!("{text}\nOnly a head can approve or deny it, in Polybius.")
    } else {
        let who = heads_here.iter().map(|a| format!("@{}", a.username)).collect::<Vec<_>>().join(", ");
        format!("{who}: {text}\nOnly a head can approve or deny it, in Polybius.")
    };
    let id = record(state, &channel, place.thread_root, place, &body, None, &card).await?;
    if heads_here.is_empty() {
        let body = format!("{text}\nApprove or deny it here.");
        for head in &heads {
            let direct = {
                let _gate = state.writes.lock().await;
                crate::chat::direct_between(state, head.id, place.agent.id).await
            };
            match direct {
                Ok((direct, _)) => {
                    if let Err(e) = record(state, &direct, None, place, &body, Some(id), &card).await {
                        tracing::error!("Could not ask head {} about the agent's held commits: {e}", head.id);
                    }
                }
                Err(e) => tracing::error!("Could not open head {}'s conversation with the agent: {e}", head.id),
            }
        }
    }
    Ok(id)
}

/// Posts the card of commits held only for the instructions they change (see `work::authorship`; `action`: its
/// title, `summary`: what is kept of them, `text`: what it says of them), as Polybius's, in `channel`, mentioning its
/// leads, for them and the workspace's heads to decide, as a proposal for its instructions is (`place`: where the work
/// was asked, where the agent is told what became of it). It waits until one decides. Answers its id.
pub async fn hold_instructions_commits(
    state: &AppState,
    place: &Place,
    channel: &Channel,
    action: &str,
    summary: &str,
    text: &str,
) -> ApiResult<Id> {
    let card = Card {
        kind: CHANNEL_COMMITS,
        tool: "git",
        action,
        summary,
        deciders: THE_LEADS,
        shown: String::new(),
        proposal: None,
        replaces_waiting: false,
        replaced_clashed: false,
        by_polybius: true,
    };
    let leads: Vec<String> = crate::auth::all_users(&state.db)
        .await?
        .iter()
        .filter(|u| access::leads(channel, u.id))
        .map(|u| format!("@{}", u.username))
        .collect();
    let said = format!("{text}\nOnly the channel's leads and the workspace's heads can approve or deny it, in Polybius.");
    let body = if leads.is_empty() { said } else { format!("{}: {said}", leads.join(", ")) };
    record(state, channel, None, place, &body, None, &card).await
}

/// The cards of held commits (their first card each), with their state and what is kept of them, oldest first.
pub(crate) async fn held_commits_cards(db: &Db) -> ApiResult<Vec<(Id, String, String)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.request_id, r.state, r.summary FROM agent_requests r JOIN messages m ON m.id = r.message_id
             WHERE r.kind IN (?1, ?2) AND r.message_id = r.request_id ORDER BY m.created_at",
            [AUTHORSHIP, CHANNEL_COMMITS],
        )
        .await?;
    let mut cards = Vec::new();
    while let Some(row) = rows.next().await? {
        cards.push((row.id(0)?, row.get(1)?, row.get(2)?));
    }
    Ok(cards)
}

/// Writes one card of a request (`of`: the request it is a copy of) in `channel`, in the thread `thread_root` if it is
/// still there, made where the agent works (`asked`: the agent, for whom, where), and tells the conversation's members
/// (with notifications). A proposal's versions are kept with its first card. Answers the card's id.
async fn record(
    state: &AppState,
    channel: &Channel,
    thread_root: Option<Id>,
    asked: &Place,
    body: &str,
    of: Option<Id>,
    card: &Card<'_>,
) -> ApiResult<Id> {
    let agent = &asked.agent;
    let body: String = body.chars().take(crate::chat::MAX_BODY).collect();
    let (message_id, thread_root) = {
        // From the check to the insert, the thread cannot be deleted.
        let _gate = state.writes.lock().await;
        let thread_root = match thread_root {
            Some(root) => {
                crate::chat::message_by_id(&state.db, root).await?.filter(|m| m.channel_id == channel.id).map(|_| root)
            }
            None => None,
        };
        let conn = state.db.conn().await;
        let created = now();
        let polybius = card.by_polybius.then_some(crate::chat::BY_POLYBIUS);
        let row = crate::chat::NewRow { thread_root, push: polybius, ..crate::chat::NewRow::new(channel.id, agent.id, &body) };
        let message_id = crate::chat::insert_message(&conn, row).await?;
        let request_id = of.unwrap_or(message_id);
        conn.execute(
            "INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                         agent_id, asked_by, asked_in, asked_thread, replaces_waiting, replaced_clashed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            (
                message_id,
                request_id,
                card.kind,
                card.tool,
                card.action,
                card.summary,
                card.deciders,
                created,
                agent.id,
                asked.asker.id,
                asked.channel.id,
                asked.thread_root,
                i64::from(card.replaces_waiting),
                i64::from(card.replaced_clashed),
            ),
        )
        .await?;
        if let (None, Some((base, content))) = (of, card.proposal) {
            conn.execute(
                "INSERT INTO instructions_proposals (request_id, base, content) VALUES (?1, ?2, ?3)",
                (message_id, base, content),
            )
            .await?;
        }
        (message_id, thread_root)
    };
    let message = crate::chat::message_by_id(&state.db, message_id).await?.ok_or(ApiError::Internal)?;
    let root = match thread_root {
        Some(root) => crate::chat::message_by_id(&state.db, root).await?,
        None => None,
    };
    state.live.send(crate::chat::audience(channel), Event::MessagePosted { message: message.clone(), root });
    state.live.send_all(Event::WaitingChanged);
    if card.by_polybius {
        let polybius = User { display_name: "Polybius".to_owned(), ..agent.clone() };
        crate::push::notify(state, channel, &message, &polybius);
    } else {
        crate::push::notify(state, channel, &message, agent);
    }
    Ok(message_id)
}

/// Marks each pending copy of `old_request` as `replaced` and links it (`replaced_by`, and a message link in its text)
/// to the copy of the newer proposal in that same conversation (`posted`: `(channel_id, message_id)`). When that
/// conversation got no copy of the newer proposal (e.g. a demoted head's DM), no cross-conversation link is written.
/// Answers whether any pending row changed.
async fn settle_replaced(db: &Db, old_request: Id, posted: &[(Id, Id)], clashed: bool) -> ApiResult<bool> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.message_id, m.channel_id FROM agent_requests r JOIN messages m ON m.id = r.message_id
             WHERE r.request_id = ?1 AND r.state = 'pending'",
            [old_request],
        )
        .await?;
    let mut cards: Vec<(Id, Id)> = Vec::new();
    while let Some(row) = rows.next().await? {
        cards.push((row.id(0)?, row.id(1)?));
    }
    if cards.is_empty() {
        return Ok(false);
    }
    let decided = now();
    let mut settled = false;
    for (old_message, channel_id) in cards {
        let target: Option<Id> = posted.iter().find(|&&(c, _)| c == channel_id).map(|&(_, m)| m);
        let changed = conn
            .execute(
                "UPDATE agent_requests SET state = ?1, decided_by = NULL, decided_at = ?2, replaced_by = ?3, replaced_by_clashed = ?4
                 WHERE message_id = ?5 AND state = 'pending'",
                (REPLACED, decided, target, i64::from(clashed), old_message),
            )
            .await?;
        if changed > 0 {
            settled = true;
            let said = match (target, clashed) {
                (Some(t), true) => {
                    format!("\n\nReplaced by [a newer proposal](/?m={t}); where the two clashed, the newer one stands.")
                }
                (Some(t), false) => format!("\n\nReplaced by [a newer proposal](/?m={t}), which carries its changes."),
                (None, true) => "\n\nReplaced by a newer proposal; where the two clashed, the newer one stands.".to_owned(),
                (None, false) => "\n\nReplaced by a newer proposal, which carries its changes.".to_owned(),
            };
            conn.execute("UPDATE messages SET body = body || ?1 WHERE id = ?2", (said.as_str(), old_message)).await?;
        }
    }
    Ok(settled)
}

/// Records a request's outcome (`allowed`, `denied`, `outdated` for a proposal or held commits, or `replaced` for a
/// proposal a newer one took the place of), by `by` if someone decided, unless it has one already, and says it at the
/// end of each of its cards' texts (what transcripts and notifications read): `said`, else the usual words. Answers
/// whether this was it: the first decision wins.
async fn settle_saying(db: &Db, id: Id, outcome: &str, by: Option<&User>, said: Option<String>) -> ApiResult<bool> {
    let conn = db.conn().await;
    let changed = conn
        .execute(
            "UPDATE agent_requests SET state = ?1, decided_by = ?2, decided_at = ?3 WHERE request_id = ?4 AND state = 'pending'",
            (outcome, by.map(|u| u.id), now(), id),
        )
        .await?;
    if changed == 0 {
        return Ok(false);
    }
    let name = by.map_or("Someone", |u| u.display_name.as_str());
    let said = match (said, outcome) {
        (Some(said), _) => format!("\n\n{said}"),
        (None, "allowed") => format!("\n\nApproved by {name}."),
        (None, "denied") => format!("\n\nDenied by {name}."),
        (None, _) => format!("\n\nOutdated: {} changed since, so nothing was written.", crate::work::INSTRUCTIONS),
    };
    conn.execute(
        "UPDATE messages SET body = body || ?1 WHERE id IN (SELECT message_id FROM agent_requests WHERE request_id = ?2)",
        (said.as_str(), id),
    )
    .await?;
    Ok(true)
}

/// A request's state and who decided it, by name, if it exists.
async fn recorded(db: &Db, id: Id) -> ApiResult<Option<(String, Option<String>)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.state, u.display_name FROM agent_requests r LEFT JOIN users u ON u.id = r.decided_by
             WHERE r.message_id = ?1",
            [id],
        )
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some((row.get(0)?, row.get(1)?)),
        None => None,
    })
}

/// Tells everyone who sees one of a request's cards that it changed, and every person that the cards waiting changed.
async fn retell(state: &AppState, id: Id) {
    let cards: Vec<Id> = {
        let conn = state.db.conn().await;
        let Ok(mut rows) = conn.query("SELECT message_id FROM agent_requests WHERE request_id = ?1", [id]).await else {
            return;
        };
        let mut cards = Vec::new();
        while let Ok(Some(row)) = rows.next().await {
            if let Ok(card) = row.id(0) {
                cards.push(card);
            }
        }
        cards
    };
    for card in cards {
        if let Err(e) = crate::chat::retell(state, card).await {
            tracing::warn!("Could not tell about the agent's request {id}: {e}");
        }
    }
    // Every "Waiting for you" follows, a head's too, whose cards may be in conversations they are not in.
    state.live.send_all(Event::WaitingChanged);
}

/// Gives the messages that are requests' cards their request.
pub async fn attach(db: &Db, messages: &mut [Message]) -> ApiResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let ids: Vec<turso::Value> = messages.iter().map(|m| m.id.into()).collect();
    let placeholders = vec!["?"; ids.len()].join(", ");
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT r.message_id, r.request_id, r.tool, r.action, r.summary, r.deciders, r.state, u.display_name,
                        r.decided_at, r.kind, r.replaced_by, r.replaced_by_clashed, r.replaces_waiting, r.replaced_clashed
                 FROM agent_requests r LEFT JOIN users u ON u.id = r.decided_by WHERE r.message_id IN ({placeholders})"
            ),
            turso::params_from_iter(ids),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let message_id = row.id(0)?;
        let summary: String = row.get(4)?;
        let kind: String = row.get(9)?;
        // (A terminal's read keeps which terminal, how much and why, together: the card shows each. Held commits keep
        // what the card shows of them, and what Polybius needs to bring them in.)
        let (summary, terminal, authorship) = if kind == TERMINAL {
            let kept: Value = serde_json::from_str(&summary).unwrap_or_default();
            let read = TerminalRead {
                session: kept["session"].as_str().unwrap_or_default().to_owned(),
                lines: kept["lines"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
                ended: kept["ended"].as_bool().unwrap_or(false),
            };
            (kept["reason"].as_str().unwrap_or_default().to_owned(), Some(read), None)
        } else if kind == AUTHORSHIP || kind == CHANNEL_COMMITS {
            let held = serde_json::from_str::<crate::work::authorship::Held>(&summary).ok();
            (String::new(), None, held.map(|held| held.shown()))
        } else {
            (summary, None, None)
        };
        let request = PermissionRequest {
            id: row.id(1)?,
            tool: row.get(2)?,
            action: row.get(3)?,
            summary,
            deciders: row.get(5)?,
            state: row.get(6)?,
            decided_by: row.get(7)?,
            decided_at: row.get(8)?,
            terminal,
            authorship,
            replaced_by: row.id_if_any(10)?,
            replaced_by_clashed: row.get::<i64>(11)? != 0,
            replaces_waiting: row.get::<i64>(12)? != 0,
            replaced_clashed: row.get::<i64>(13)? != 0,
        };
        if let Some(message) = messages.iter_mut().find(|m| m.id == message_id) {
            message.permission = Some(request);
        }
    }
    Ok(())
}

/// `POST /api/agent/requests/{id}`: someone who may decide it approves or denies what the agent proposed, or commits
/// held for their authorship, whenever: no request expires. Deciding one of a request's cards decides them all. A card
/// of a kind no longer made (see `retired`) is decided by no one.
pub async fn decide(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<Decide>,
) -> ApiResult<Json<PermissionRequest>> {
    to_completion(async move { decide_with(&state, &me, id, form.allow).await }).await
}

/// `decide`, by `me`.
pub(crate) async fn decide_with(state: &AppState, me: &User, id: Id, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    let not_found = || ApiError::NotFound("This request does not exist.".into());
    let (channel_id, kind) = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT m.channel_id, r.kind FROM agent_requests r JOIN messages m ON m.id = r.message_id
                 WHERE r.message_id = ?1 AND r.request_id = ?1",
                [id],
            )
            .await?;
        let Some(row) = rows.next().await? else { return Err(not_found()) };
        (row.id(0)?, row.get::<String>(1)?)
    };
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await?;
    let member = channel.as_ref().is_some_and(|c| c.members.contains(&me.id));
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent never decides what an agent may do.".into()));
    }
    let standing = crate::access::standing(&state.db, me).await?;
    if !reaches(&standing, member) {
        return Err(not_found());
    }
    if retired(&kind) {
        return Err(ApiError::Conflict("Agents no longer ask for this: the card was retired, and nothing was done.".into()));
    }
    if !access::may(&standing, power_for(&kind), channel.as_ref()) {
        return Err(ApiError::Forbidden(access::refusal(power_for(&kind))));
    }
    // The log says who decided which card (whatever comes of it after).
    if let Some(channel) = &channel {
        let decided = if allow { "approved" } else { "denied" };
        let text = format!("{} {decided} card {id} ({kind}).", me.display_name);
        crate::logbook::write_in(state, channel, None, crate::logbook::Entry::new(crate::logbook::kind::CARD, &me.display_name, text))
            .await;
    }
    match kind.as_str() {
        PROPOSAL => decide_proposal(state, id, me, allow).await,
        CHANNEL_PROPOSAL => decide_channel_proposal(state, id, me, allow).await,
        CONDUCT => decide_conduct(state, id, me).await,
        AUTHORSHIP | CHANNEL_COMMITS => decide_held_commits(state, id, me, allow).await,
        _ => Err(not_found()),
    }
}

/// Whether a card is of a kind no longer made: what the agent asked to do as it works, a read of a terminal.
fn retired(kind: &str) -> bool {
    kind == PERMISSION || kind == TERMINAL
}

/// Whether someone of `standing` reaches a card (`member`: they are in its conversation).
fn reaches(standing: &access::Standing, member: bool) -> bool {
    member || access::may(standing, Act::ReachEveryChannel, None)
}

/// The cards waiting for the signed-in person: every request still open that they may decide, oldest first, each as
/// its card (the one in a conversation they are in, if one of its cards is, else its first), so none is lost however far
/// back it was posted.
pub async fn waiting_cards(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<Message>>> {
    Ok(Json(waiting_for(&state, &me).await?))
}

/// `waiting`, for `me`.
pub(crate) async fn waiting_for(state: &AppState, me: &User) -> ApiResult<Vec<Message>> {
    if me.is_agent {
        return Ok(Vec::new());
    }
    let standing = crate::access::standing(&state.db, me).await?;
    // Each open request's cards: (request, card, its conversation, kind), oldest request first (by its first card),
    // each request's in the order they were posted.
    let cards: Vec<(Id, Id, Id, String)> = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT r.request_id, r.message_id, m.channel_id, r.kind FROM agent_requests r
                 JOIN messages m ON m.id = r.message_id JOIN messages first ON first.id = r.request_id
                 WHERE r.state = 'pending' ORDER BY first.created_at, m.created_at",
                (),
            )
            .await?;
        let mut cards = Vec::new();
        while let Some(row) = rows.next().await? {
            cards.push((row.id(0)?, row.id(1)?, row.id(2)?, row.get(3)?));
        }
        cards
    };
    // (request, card shown, whether they are in its conversation)
    let mut chosen: Vec<(Id, Id, bool)> = Vec::new();
    let mut channels: HashMap<Id, Option<Channel>> = HashMap::new();
    for (request, card, channel, kind) in cards {
        if retired(&kind) {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = channels.entry(channel) {
            entry.insert(crate::chat::channel_by_id(&state.db, channel).await?);
        }
        let channel = channels.get(&channel).and_then(Option::as_ref);
        let member = channel.is_some_and(|c| c.members.contains(&me.id));
        if !access::may(&standing, power_for(&kind), channel) || !reaches(&standing, member) {
            continue;
        }
        match chosen.last_mut() {
            // (Its first card is already there: one in a conversation they are in takes its place.)
            Some((last, shown, in_it)) if *last == request => {
                if member && !*in_it {
                    (*shown, *in_it) = (card, true);
                }
            }
            _ => chosen.push((request, card, member)),
        }
    }
    let mut messages = Vec::new();
    for (_, card, _) in chosen {
        if let Some(message) = crate::chat::message_by_id(&state.db, card).await?
            && message.permission.as_ref().is_some_and(|p| p.state == "pending")
        {
            messages.push(message);
        }
    }
    Ok(messages)
}

/// Why a request cannot be decided any more: someone did, it no longer applies, or (a card from before requests
/// waited) it expired.
async fn decided_already(db: &Db, id: Id) -> ApiError {
    let said = match recorded(db, id).await {
        Ok(Some((state, Some(by)))) if state == "allowed" => format!("{by} approved it already."),
        Ok(Some((state, Some(by)))) if state == "denied" => format!("{by} denied it already."),
        Ok(Some((state, _))) if state == REPLACED => "A newer proposal for the same file replaced it.".to_owned(),
        Ok(Some((state, _))) if state == "outdated" => format!(
            "{} changed since it was proposed, and the proposal clashes with the change: it no longer applies.",
            crate::work::INSTRUCTIONS
        ),
        Err(e) => return e,
        _ => "It expired: nothing waits for an answer any more.".to_owned(),
    };
    ApiError::Conflict(said.into())
}

/// A head (`me`, checked already) decides a proposal for the workspace's instructions, whenever. Approved, the version
/// kept with its card is written; if the file changed since it was proposed, the proposal is merged into the file as
/// it is now (see `instructions::merge`), and if the two clash it no longer applies (outdated), and the agent is told.
/// The conversation the work was asked in hears what was written. Denied, nothing changes.
async fn decide_proposal(state: &AppState, id: Id, me: &User, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    use crate::instructions::{Applied, Unwritten};
    let _one = PROPOSALS.lock().await;
    let (base, content, state_now, channel_id, thread_root, agent_id) = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT p.base, p.content, r.state, COALESCE(NULLIF(r.asked_in, ''), m.channel_id), r.asked_thread, m.author_id
                 FROM agent_requests r JOIN instructions_proposals p ON p.request_id = r.request_id
                 JOIN messages m ON m.id = r.message_id WHERE r.message_id = ?1",
                [id],
            )
            .await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        let base: Option<String> = row.get(0)?;
        let content: String = row.get(1)?;
        (base, content, row.get::<String>(2)?, row.id(3)?, row.id_if_any(4)?, row.id(5)?)
    };
    if state_now != "pending" {
        return Err(decided_already(&state.db, id).await);
    }
    let (outcome, applied) = if allow {
        let layout = state.layout.clone();
        let written =
            tokio::task::spawn_blocking(move || crate::instructions::apply(&layout, base.as_deref(), &content, None, now())).await;
        match written {
            Ok(Ok(applied)) => ("allowed", Some(applied)),
            Ok(Err(Unwritten::Changed)) => ("outdated", None),
            Ok(Err(Unwritten::Failed(problem))) => {
                tracing::error!("The workspace's {} could not be written: {problem}", crate::work::INSTRUCTIONS);
                return Err(ApiError::Internal);
            }
            Err(_) => return Err(ApiError::Internal),
        }
    } else {
        ("denied", None)
    };
    let by = (outcome != "outdated").then_some(me);
    let said = match (outcome, applied) {
        (_, Some(Applied::Merged)) => Some(format!(
            "Approved by {}. {file} had changed since it was proposed: the proposal was merged into it.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        )),
        ("outdated", _) => Some(format!(
            "Outdated: {} changed since, and the proposal clashes with the change, so nothing was written.",
            crate::work::INSTRUCTIONS
        )),
        _ => None,
    };
    if !settle_saying(&state.db, id, outcome, by, said).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} {outcome} the agent's proposal {id} for {}", me.username, crate::work::INSTRUCTIONS);
    retell(state, id).await;
    if outcome == "outdated" {
        late::proposal_outdated(state, id, me).await;
        return Err(decided_already(&state.db, id).await);
    }
    // The agent is told, where it proposed it, woken for it if idle (see `late::note`).
    let told = match (outcome, applied) {
        ("denied", _) => format!(
            "{} denied your proposal for the workspace's {file} (request {id}): nothing was written.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        ),
        (_, Some(Applied::Merged)) => format!(
            "{} approved your proposal for the workspace's {file} (request {id}): it was merged with the changes made \
             since, and is in your container now.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        ),
        _ => format!(
            "{} approved your proposal for the workspace's {file} (request {id}): it is written, and in your container \
             now.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        ),
    };
    late::note(state, id, &told, late::Wake::Yes).await;
    if outcome == "allowed"
        && let (Some(channel), Some(agent)) =
            (crate::chat::channel_by_id(&state.db, channel_id).await?, crate::auth::user_by_id(&state.db, agent_id).await?)
    {
        // (Polybius's word, as a notice of its own, not the agent's.)
        let body = match applied {
            Some(Applied::Merged) => words("{file} updated, approved by {name} and merged with the changes made since.")
                .with("file", crate::work::INSTRUCTIONS)
                .with("name", &me.display_name),
            _ => words("{file} updated, approved by {name}.")
                .with("file", crate::work::INSTRUCTIONS)
                .with("name", &me.display_name),
        };
        crate::ended::notice(state, &channel, &agent, thread_root, &body.into()).await;
    }
    if outcome == "allowed" {
        // Each session of this workspace's agents under way is told: its container shows the new text already (written
        // in place). (Whether there was no file before: no session under way shows one then.)
        let new = applied == Some(Applied::Made);
        let changed = crate::instructions::changed(&me.display_name, new);
        let reached = crate::work::tell_workspace_sessions(state.workspace.id, &changed).await;
        tracing::info!("{reached} session(s) of the agent told that {} changed", crate::work::INSTRUCTIONS);
    }
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// Someone who may (`me`: one of the channel's leads or a head, checked already) decides a proposal for a channel's own
/// instructions, its card in that channel, whenever. Approved, the version kept with its card is committed on the
/// channel's main branch by `me`; if the file changed since it was proposed, the proposal is merged into it as it is
/// now (see `instructions::resolve`), and if the two clash it no longer applies (outdated), and the agent is told. The
/// channel hears what was written. Denied, nothing changes.
async fn decide_channel_proposal(state: &AppState, id: Id, me: &User, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    use crate::instructions::{Applied, Unwritten};
    let _one = PROPOSALS.lock().await;
    let (base, content, state_now, channel_id, agent_id) = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT p.base, p.content, r.state, m.channel_id, m.author_id
                 FROM agent_requests r JOIN instructions_proposals p ON p.request_id = r.request_id
                 JOIN messages m ON m.id = r.message_id WHERE r.message_id = ?1",
                [id],
            )
            .await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        let base: Option<String> = row.get(0)?;
        let content: String = row.get(1)?;
        (base, content, row.get::<String>(2)?, row.id(3)?, row.id(4)?)
    };
    if state_now != "pending" {
        return Err(decided_already(&state.db, id).await);
    }
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await?.ok_or(ApiError::Internal)?;
    let agent = crate::auth::user_by_id(&state.db, agent_id).await?.ok_or(ApiError::Internal)?;
    let file = crate::work::INSTRUCTIONS;
    let (outcome, applied) = if allow {
        let message = format!("Update {file}\n\nProposed by {}, approved by {}.", agent.display_name, me.display_name);
        let identity = crate::repos::Identity::of(me, &state.public_origin);
        let written = crate::folders::rewrite_text(state, channel_id, file, &message, &identity, |now| {
            crate::instructions::resolve(now, base.as_deref(), &content)
        })
        .await?;
        match written {
            Ok((applied, _)) => ("allowed", Some(applied)),
            Err(Unwritten::Changed) => ("outdated", None),
            Err(Unwritten::Failed(problem)) => {
                tracing::error!("#{}'s {file} could not be written: {problem}", channel.name);
                return Err(ApiError::Internal);
            }
        }
    } else {
        ("denied", None)
    };
    let by = (outcome != "outdated").then_some(me);
    let said = match (outcome, applied) {
        (_, Some(Applied::Merged)) => Some(format!(
            "Approved by {}. {file} had changed since it was proposed: the proposal was merged into it.",
            me.display_name
        )),
        ("outdated", _) => {
            Some(format!("Outdated: {file} changed since, and the proposal clashes with the change, so nothing was written."))
        }
        _ => None,
    };
    if !settle_saying(&state.db, id, outcome, by, said).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} {outcome} the agent's proposal {id} for #{}'s {file}", me.username, channel.name);
    retell(state, id).await;
    let told = match (outcome, applied) {
        ("outdated", _) => format!(
            "{} approved your proposal for #{}'s {file} (request {id}), but {file} changed on its main branch since you \
             proposed it, and the two clash, so nothing was written. Read it again, and propose a new version if your \
             change still matters.",
            me.display_name, channel.name
        ),
        ("denied", _) => {
            format!("{} denied your proposal for #{}'s {file} (request {id}): nothing was written.", me.display_name, channel.name)
        }
        (_, Some(Applied::Merged)) => format!(
            "{} approved your proposal for #{}'s {file} (request {id}): it was merged with the changes made since, and \
             committed on its main branch, which your copy follows from your next piece of work there.",
            me.display_name, channel.name
        ),
        _ => format!(
            "{} approved your proposal for #{}'s {file} (request {id}): it is committed on its main branch, which your \
             copy follows from your next piece of work there.",
            me.display_name, channel.name
        ),
    };
    late::note(state, id, &told, late::Wake::Yes).await;
    if outcome == "outdated" {
        return Err(decided_already(&state.db, id).await);
    }
    if outcome == "allowed" {
        // (Polybius's word, as a notice of its own, not the agent's.)
        let body = match applied {
            Some(Applied::Merged) => words("{file} updated, approved by {name} and merged with the changes made since.")
                .with("file", file)
                .with("name", &me.display_name),
            _ => words("{file} updated, approved by {name}.").with("file", file).with("name", &me.display_name),
        };
        crate::ended::notice(state, &channel, &agent, None, &body.into()).await;
    }
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// A head (`me`, checked already) decides a proposal for the agents' conduct, from before the conduct went into each
/// workspace's `AGENTS.md` (see `conduct`): there is no conduct to change any more, so it no longer applies, whatever
/// the decision, and the card says so.
async fn decide_conduct(state: &AppState, id: Id, me: &User) -> ApiResult<Json<PermissionRequest>> {
    let _one = PROPOSALS.lock().await;
    let said = "Outdated: the agents' conduct is now part of the workspace's AGENTS.md, so nothing changed. Propose a new \
                version of AGENTS.md instead."
        .to_owned();
    if !settle_saying(&state.db, id, "outdated", None, Some(said.clone())).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} decided the old proposal {id} for the agents' conduct: outdated", me.username);
    retell(state, id).await;
    // (Only told, never woken: nothing follows from it.)
    let told = format!("Your old proposal for the agents' conduct (request {id}) was decided. {said}");
    late::note(state, id, &told, late::Wake::No).await;
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// The admin (`me`, checked already) decides commits held for their authorship (see `work::authorship`). Approved,
/// they come in as they would have (onto the main branch, or a branch of their own if they clash), unless their branch
/// changed since (then nothing comes in); denied, they stay on their branch, flagged. The card says which, and where
/// they went.
async fn decide_held_commits(state: &AppState, id: Id, me: &User, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    use crate::work::authorship::{self, Approved};
    let _one = HELD_COMMITS.lock().await;
    let (summary, state_now) = {
        let conn = state.db.conn().await;
        let mut rows =
            conn.query("SELECT summary, state FROM agent_requests WHERE message_id = ?1 AND request_id = ?1", [id]).await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        (row.get::<String>(0)?, row.get::<String>(1)?)
    };
    let mut held: authorship::Held = serde_json::from_str(&summary).map_err(|_| ApiError::Internal)?;
    let branch = held.branch.clone();
    let outdated =
        || ApiError::Conflict(words("The branch {branch} changed since it was held: nothing came in.").with("branch", &branch));
    match state_now.as_str() {
        "pending" => {}
        "outdated" => return Err(outdated()),
        _ => return Err(decided_already(&state.db, id).await),
    }
    let (outcome, said) = if allow {
        match authorship::approve(state, &held).await {
            Ok(Approved::Landed(went)) => {
                let said = format!("Approved by {}. {went}", me.display_name);
                held.outcome = Some(went.english());
                ("allowed", said)
            }
            Ok(Approved::Outdated) => ("outdated", format!("Outdated: the branch {branch} changed since, so nothing came in.")),
            Err(problem) => {
                tracing::error!("The agent's held commits on {branch} could not come in: {problem}");
                return Err(ApiError::Conflict(
                    words("They could not come in: {problem}. Try again.").with("problem", problem),
                ));
            }
        }
    } else {
        authorship::deny(state, &held).await;
        let stay = if held.commits.len() + held.others == 1 { "it stays" } else { "they stay" };
        ("denied", format!("Denied by {}: {stay} on the branch {branch}, not brought in.", me.display_name))
    };
    if outcome == "allowed"
        && let Ok(kept) = serde_json::to_string(&held)
    {
        let conn = state.db.conn().await;
        conn.execute("UPDATE agent_requests SET summary = ?1 WHERE request_id = ?2", (kept.as_str(), id)).await?;
    }
    let by = (outcome != "outdated").then_some(me);
    if !settle_saying(&state.db, id, outcome, by, Some(said.clone())).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} {outcome} the agent's held commits {id} (branch {branch})", me.username);
    retell(state, id).await;
    // The agent is told, where the work was asked, woken for it if idle (see `late::note`): approved, denied, or
    // approved too late, its branch changed since.
    let leave = match outcome {
        "denied" => {
            " Leave that branch (never merge it yourself): if its changes are still wanted, ask whoever asked for them."
        }
        "outdated" => {
            " If that work is still wanted, and you still work in that channel, merge what the branch holds now into \
             your copy (`unmerged` names it), and commit: what it holds is checked again as it comes in, and waits for \
             a new card if it must."
        }
        _ => "",
    };
    let told = if held.for_instructions_only() {
        format!(
            "Your commits held on {branch} in #{} for the instructions they change were decided (request {id}). \
             {said}{leave}",
            held.channel_name
        )
    } else {
        format!(
            "A head decided your commits held for their authorship on {branch} in #{} (request {id}). {said}{leave}",
            held.channel_name
        )
    };
    late::note(state, id, &told, late::Wake::Yes).await;
    if outcome == "outdated" {
        return Err(outdated());
    }
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, m, u};

    /// The newest message in the conversation `channel`.
    async fn newest_in(state: &AppState, channel: Id) -> Message {
        crate::chat::messages_in(&state.db, channel, None, Some(1)).await.unwrap().remove(0)
    }

    /// A workspace in `data` (made anew, or opened again: `fresh`) with Ada (a head and an admin), Bo (a member) and
    /// the agent Claude, all three in #general.
    async fn people(data: &std::path::Path, fresh: bool) -> (AppState, User, User, User, Channel) {
        if fresh {
            let _ = std::fs::remove_dir_all(data);
            std::fs::create_dir_all(data).unwrap();
        }
        let state = crate::open_workspace(crate::layout::Layout::within(data)).await.unwrap();
        if fresh {
            state
                .db
                .conn()
                .await
                .execute_batch(
                    &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                     VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                            ('{u3}', 'claude', 'Claude', 'agent', 1, 3);
                     INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                     INSERT INTO channels (id, kind, name, created_by, created_at)
                     VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                     INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0),
                                                                                 ('{c1}', '{u3}', 0);",
                        c1 = c(1),
                        u1 = crate::ids::u(1),
                        u2 = crate::ids::u(2),
                        u3 = crate::ids::u(3),
                    ),
                )
                .await
                .unwrap();
        }
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        (state, users[0].clone(), users[1].clone(), users[2].clone(), channel)
    }

    #[tokio::test]
    async fn the_cards_waiting_for_someone_are_those_they_may_decide() {
        let data = std::env::temp_dir().join(format!("polybius-waiting-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u2}', 0), ('{c1}', '{u3}', 0);",
                    c1 = c(1),
                    u1 = crate::ids::u(1),
                    u2 = crate::ids::u(2),
                    u3 = crate::ids::u(3),
                ),
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let channel = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let waiting_ids = |who: &User| {
            let (state, who) = (state.clone(), who.clone());
            async move { waiting_for(&state, &who).await.unwrap().iter().map(|m| m.id).collect::<Vec<Id>>() }
        };
        assert!(waiting_ids(&ada).await.is_empty());

        // Held commits, which only a head decides, in a channel the head is not in: waiting for the head alone, and
        // every person told the cards waiting changed (a head is not told of a channel they are not in otherwise).
        let mut heard = state.live.listen();
        let held = hold_commits(&state, &place, "claude/authorship-1", "2 commits attributed to Ada", "commits").await.unwrap();
        let shown = waiting_ids(&ada).await;
        assert_eq!(shown.len(), 1, "{shown:?}");
        let card = crate::chat::message_by_id(&state.db, shown[0]).await.unwrap().unwrap();
        assert_eq!(card.permission.as_ref().map(|p| p.id), Some(held));
        assert_ne!(card.channel_id, c(1), "the copy in the head's own conversation, which the head is in");
        assert!(waiting_ids(&bo).await.is_empty());
        assert!(waiting_ids(&claude).await.is_empty());
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && *e == Event::WaitingChanged));

        // Decided, it waits no more, and every person is told so.
        assert!(settle_saying(&state.db, held, "denied", Some(&ada), None).await.unwrap());
        retell(&state, held).await;
        assert!(waiting_ids(&ada).await.is_empty());
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && *e == Event::WaitingChanged));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_a_head_decides_a_proposal() {
        let data = std::env::temp_dir().join(format!("polybius-proposal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = crate::layout::Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let file = layout.instructions();
        std::fs::write(&file, "Be kind.\n").unwrap();
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0),
                                                                             ('{c1}', '{u3}', 0);",
                    c1 = c(1),
                    u1 = crate::ids::u(1),
                    u2 = crate::ids::u(2),
                    u3 = crate::ids::u(3),
                ),
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let channel = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let proposed = |base: &'static str, content: &'static str| {
            let (state, place) = (state.clone(), place.clone());
            async move {
                propose(&state, &place, Some(base), content).await.unwrap()
            }
        };
        let decide_as = |who: &User, id: Id, allow: bool| {
            decide(State(state.clone()), CurrentUser(who.clone()), Path(id), Json(Decide { allow }))
        };
        let state_of = |id: Id| {
            let db = state.db.clone();
            async move { recorded(&db, id).await.unwrap().unwrap().0 }
        };
        let read = || std::fs::read_to_string(&file).unwrap();

        // Neither a member (even the one who asked: its card is in the heads' conversations, which he does not see)
        // nor the agent decides it.
        let id = proposed("Be kind.\n", "Be kind.\nBe brief.\n").await;
        assert!(matches!(decide_as(&bo, id, true).await, Err(ApiError::NotFound(_))));
        assert!(matches!(decide_as(&claude, id, true).await, Err(ApiError::Forbidden(_))));
        assert_eq!((state_of(id).await.as_str(), read().as_str()), ("pending", "Be kind.\n"));
        // A head's approval writes exactly what the card was made with, and keeps the version before.
        let card = decide_as(&ada, id, true).await.unwrap().0;
        assert_eq!(
            (card.state.as_str(), card.decided_by.as_deref(), card.deciders.as_str()),
            ("allowed", Some("Ada"), "heads")
        );
        assert_eq!(card.summary, "@@ -1 +1,2 @@\n Be kind.\n+Be brief.\n");
        assert_eq!(read(), "Be kind.\nBe brief.\n");
        let kept: Vec<_> = std::fs::read_dir(state.layout.instructions_history()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "Be kind.\n");
        assert!(matches!(decide_as(&ada, id, false).await, Err(ApiError::Conflict(_))));
        // The conversation heard the approval, and the agent is told where it proposed it, for whom it worked.
        let said = newest_in(&state, c(1)).await;
        assert_eq!(said.body, "AGENTS.md updated, approved by Ada.");
        // (Woken for it, as for every decision: see `late::note`.)
        let told_of = |id: Id| {
            let request = format!("(request {id})");
            late::told_in_tests().iter().find(|t| t.said.contains(&request)).cloned().expect("the agent is told")
        };
        let told = told_of(id);
        assert_eq!((told.agent, told.place, told.person, told.wake), (claude.id, (c(1), None), bo.id, late::Wake::Yes));
        assert!(
            told.said.starts_with(&format!(
                "Ada approved your proposal for the workspace's AGENTS.md (request {id}): it is written, and in your container now."
            )),
            "{}",
            told.said
        );
        // A proposal made on the version before, clashing with the change since, no longer applies: nothing is
        // written, and the agent is told where it proposed it.
        let stale = proposed("Be kind.\n", "Be loud.\n").await;
        assert!(matches!(decide_as(&ada, stale, true).await, Err(ApiError::Conflict(_))));
        assert_eq!((state_of(stale).await.as_str(), read().as_str()), ("outdated", "Be kind.\nBe brief.\n"));
        let told = told_of(stale);
        assert_eq!((told.agent, told.place, told.person, told.wake), (claude.id, (c(1), None), bo.id, late::Wake::Yes));
        assert!(told.said.starts_with("Ada approved your proposal for the workspace's AGENTS.md"), "{}", told.said);
        // One made on the version before, apart from the change since, is merged into the file as it is now.
        let apart = proposed("Be kind.\n", "Hello.\nBe kind.\n").await;
        let card = decide_as(&ada, apart, true).await.unwrap().0;
        assert_eq!((card.state.as_str(), read().as_str()), ("allowed", "Hello.\nBe kind.\nBe brief.\n"));
        let body = crate::chat::message_by_id(&state.db, apart).await.unwrap().unwrap().body;
        assert!(
            body.ends_with("Approved by Ada. AGENTS.md had changed since it was proposed: the proposal was merged into it.")
        );
        // Denied, nothing changes.
        let denied = proposed("Hello.\nBe kind.\nBe brief.\n", "Be.\n").await;
        assert_eq!(decide_as(&ada, denied, false).await.unwrap().0.state, "denied");
        assert_eq!(read(), "Hello.\nBe kind.\nBe brief.\n");
        assert!(told_of(denied).said.starts_with("Ada denied your proposal"));
        assert!(told_of(apart).said.contains("it was merged with the changes made since"));
        // A proposal waits as long as it takes: decided more than a week later, it takes effect at once.
        let waiting = proposed("Hello.\nBe kind.\nBe brief.\n", "Be.\n").await;
        let aged = "UPDATE agent_requests SET created_at = created_at - ?1 WHERE request_id = ?2";
        state.db.conn().await.execute(aged, (8 * 24 * 3_600_000_i64, waiting)).await.unwrap();
        assert_eq!(state_of(waiting).await, "pending");
        assert_eq!(decide_as(&ada, waiting, true).await.unwrap().0.state, "allowed");
        assert_eq!(read(), "Be.\n");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }


    #[tokio::test]
    async fn a_new_proposal_replaces_the_agents_own_still_waiting_and_carries_its_changes() {
        let data = std::env::temp_dir().join(format!("polybius-proposal-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = crate::layout::Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        std::fs::write(layout.instructions(), "Be kind.\n").unwrap();
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'claude', 'Claude', 'agent', 1, 2),
                        ('{u3}', 'dee', 'Dee', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0),
                                                                             ('{c1}', '{u3}', 0);",
                    c1 = c(1),
                    u1 = u(1),
                    u2 = u(2),
                    u3 = u(3),
                ),
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, claude, dee) = (users[0].clone(), users[1].clone(), users[2].clone());
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = |agent: &User| Place { channel: general.clone(), thread_root: None, asker: ada.clone(), agent: agent.clone() };
        let read = || std::fs::read_to_string(state.layout.instructions()).unwrap();
        let state_of = |id: Id| {
            let db = state.db.clone();
            async move { recorded(&db, id).await.unwrap().unwrap().0 }
        };
        let waiting = || {
            let (state, ada) = (state.clone(), ada.clone());
            async move { waiting_for(&state, &ada).await.unwrap().iter().map(|m| m.id).collect::<Vec<Id>>() }
        };

        // Claude proposes, then proposes again, each on the file as it is (as an agent writes its whole new version
        // from its copy): one card waits, carrying both changes.
        let first = propose(&state, &place(&claude), Some("Be kind.\n"), "Be kind.\nBe brief.\n").await.unwrap();
        let second = propose(&state, &place(&claude), Some("Be kind.\n"), "Hello.\nBe kind.\n").await.unwrap();
        assert_eq!(state_of(first).await, REPLACED);
        assert_eq!(waiting().await, [second]);
        let old = crate::chat::message_by_id(&state.db, first).await.unwrap().unwrap();
        assert!(
            old.body.ends_with(&format!("Replaced by [a newer proposal](/?m={second}), which carries its changes.")),
            "{}",
            old.body
        );
        let old_card = old.permission.unwrap();
        assert_eq!((old_card.state.as_str(), old_card.replaced_by), (REPLACED, Some(second)));
        assert!(!old_card.replaces_waiting && !old_card.replaced_clashed && !old_card.replaced_by_clashed);
        assert!(matches!(decide_with(&state, &ada, first, true).await, Err(ApiError::Conflict(_))));
        let new = crate::chat::message_by_id(&state.db, second).await.unwrap().unwrap();
        assert!(new.body.contains("It replaces my proposal still waiting for this file, and carries its changes too."), "{}", new.body);
        let new_card = new.permission.unwrap();
        assert_eq!(new_card.summary, "@@ -1 +1,3 @@\n+Hello.\n Be kind.\n+Be brief.\n");
        assert!(new_card.replaces_waiting && !new_card.replaced_clashed && !new_card.replaced_by_clashed && new_card.replaced_by.is_none());
        // Approved, it writes both.
        assert_eq!(decide_with(&state, &ada, second, true).await.unwrap().0.state, "allowed");
        assert_eq!(read(), "Hello.\nBe kind.\nBe brief.\n");

        // Where the newer clashes with the one waiting, the newer stands, and its card says so; what of the older clashes
        // with nothing is kept.
        let base = "Hello.\nBe kind.\nBe brief.\n";
        let loud = propose(&state, &place(&claude), Some(base), "Hello.\nBe loud.\nBe brief.\nSee you.\n").await.unwrap();
        let calm = propose(&state, &place(&claude), Some(base), "Hello.\nBe calm.\nBe brief.\n").await.unwrap();
        assert_eq!((state_of(loud).await.as_str(), waiting().await), (REPLACED, vec![calm]));
        let loud_msg = crate::chat::message_by_id(&state.db, loud).await.unwrap().unwrap();
        assert!(loud_msg.body.contains("where the two clashed, the newer one stands."), "{}", loud_msg.body);
        let loud_card = loud_msg.permission.unwrap();
        assert!(!loud_card.replaced_clashed && loud_card.replaced_by_clashed);
        let new = crate::chat::message_by_id(&state.db, calm).await.unwrap().unwrap();
        assert!(new.body.contains("Where the two clashed, this one stands."), "{}", new.body);
        let new_card = new.permission.unwrap();
        assert_eq!(new_card.summary, "@@ -1,3 +1,4 @@\n Hello.\n-Be kind.\n+Be calm.\n Be brief.\n+See you.\n");
        assert!(new_card.replaces_waiting && new_card.replaced_clashed && !new_card.replaced_by_clashed);
        // Another agent's proposal for the same file is its own card: neither replaces the other.
        let dees = propose(&state, &place(&dee), Some(base), "Hi.\nHello.\nBe kind.\nBe brief.\n").await.unwrap();
        assert_eq!(state_of(calm).await, "pending");
        assert_eq!(waiting().await, [calm, dees]);
        // Approved one after the other, the second is merged into what the first wrote: no clash.
        assert_eq!(decide_with(&state, &ada, calm, true).await.unwrap().0.state, "allowed");
        assert_eq!(decide_with(&state, &ada, dees, true).await.unwrap().0.state, "allowed");
        assert_eq!(read(), "Hi.\nHello.\nBe calm.\nBe brief.\nSee you.\n");
        // The agent's own requests list reports replaced cards as "replaced" (never pending), and already-decided cards
        // stay as decided when a newer proposal arrives.
        let kept = of_agent(&state.db, claude.id, None, 20).await.unwrap();
        assert_eq!(kept.iter().find(|r| r.id == first).map(|r| r.state.as_str()), Some(REPLACED));
        assert_eq!(kept.iter().find(|r| r.id == loud).map(|r| r.state.as_str()), Some(REPLACED));
        assert_eq!(kept.iter().find(|r| r.id == second).map(|r| r.state.as_str()), Some("allowed"));
        assert_eq!(kept.iter().find(|r| r.id == calm).map(|r| r.state.as_str()), Some("allowed"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn replacing_links_each_heads_card_rebases_onto_current_file_and_keeps_newest_precedence() {
        let data = std::env::temp_dir().join(format!("polybius-proposal-replace-multi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = crate::layout::Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let initial = "Line 1.\nLine 2.\nLine 3.\nLine 4.\n";
        std::fs::write(layout.instructions(), initial).unwrap();
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'cy', 'Cy', 'head', 0, 2),
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0),
                                                                             ('{c1}', '{u3}', 0);",
                c1 = c(1),
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
            ))
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, cy, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel: general, thread_root: None, asker: ada.clone(), agent: claude.clone() };

        // Proposal 1 on `initial` edits Line 1 and Line 4.
        let p1 = propose(&state, &place, Some(initial), "Line 1 (p1).\nLine 2.\nLine 3.\nLine 4 (p1).\n").await.unwrap();
        let p1_copies = copies(&state, p1).await;
        assert_eq!(p1_copies.len(), 2);

        // Meanwhile the file itself changed on Line 1 (`old_base != now`), clashing with p1's Line 1 edit, while Line 4
        // did not change. Proposal 2 on the updated file edits Line 2 (Line 3 unchanged between Line 2 and Line 4): p1
        // is rebased onto `now` (file's Line 1 stands, p1's Line 4 is kept) and merged with p2's Line 2; each head's
        // old card links to that head's own new card copy.
        let edited_now = "Line 1 (head).\nLine 2.\nLine 3.\nLine 4.\n";
        std::fs::write(state.layout.instructions(), edited_now).unwrap();
        let p2 = propose(&state, &place, Some(edited_now), "Line 1 (head).\nLine 2 (p2).\nLine 3.\nLine 4.\n").await.unwrap();
        let p2_copies = copies(&state, p2).await;
        assert_eq!(p2_copies.len(), 2);
        for (old_msg, chan, _) in &p1_copies {
            let expected_new = p2_copies.iter().find(|(_, c, _)| c == chan).map(|(m, _, _)| *m).unwrap();
            let old = crate::chat::message_by_id(&state.db, *old_msg).await.unwrap().unwrap();
            assert!(
                old.body.ends_with(&format!(
                    "Replaced by [a newer proposal](/?m={expected_new}); where the two clashed, the newer one stands."
                )),
                "{}",
                old.body
            );
            let old_card = old.permission.unwrap();
            assert_eq!(old_card.replaced_by, Some(expected_new));
            assert!(!old_card.replaced_clashed && old_card.replaced_by_clashed);
        }
        let p2_msg = crate::chat::message_by_id(&state.db, p2).await.unwrap().unwrap();
        let p2_card = p2_msg.permission.unwrap();
        assert!(p2_card.replaces_waiting && p2_card.replaced_clashed && !p2_card.replaced_by_clashed);
        // Approving p2 writes Line 1 (head) + Line 2 (p2) + Line 3 + Line 4 (p1).
        assert_eq!(decide_with(&state, &cy, p2, true).await.unwrap().0.state, "allowed");
        assert_eq!(
            std::fs::read_to_string(state.layout.instructions()).unwrap(),
            "Line 1 (head).\nLine 2 (p2).\nLine 3.\nLine 4 (p1).\n"
        );

        // 3-proposal chain (chain1 -> chain2 clean merge, then chain2 -> chain3 clash): chain2 must preserve its own
        // `replaces_waiting = true, replaced_clashed = false` alongside `replaced_by_clashed = true` after chain3
        // replaces it.
        let chain_base = "Line 1 (head).\nLine 2 (p2).\nLine 3.\nLine 4 (p1).\n";
        let chain1 = propose(&state, &place, Some(chain_base), "Line 1 (c1).\nLine 2 (p2).\nLine 3.\nLine 4 (p1).\n").await.unwrap();
        let chain2 = propose(&state, &place, Some(chain_base), "Line 1 (head).\nLine 2 (p2).\nLine 3.\nLine 4 (c2).\n").await.unwrap();
        let chain3 = propose(&state, &place, Some(chain_base), "Line 1 (head).\nLine 2 (p2).\nLine 3.\nLine 4 (c3).\n").await.unwrap();
        let c1_card = crate::chat::message_by_id(&state.db, chain1).await.unwrap().unwrap().permission.unwrap();
        let c2_card = crate::chat::message_by_id(&state.db, chain2).await.unwrap().unwrap().permission.unwrap();
        let c3_card = crate::chat::message_by_id(&state.db, chain3).await.unwrap().unwrap().permission.unwrap();
        assert!(!c1_card.replaces_waiting && !c1_card.replaced_clashed && !c1_card.replaced_by_clashed);
        assert!(c2_card.replaces_waiting && !c2_card.replaced_clashed && c2_card.replaced_by_clashed);
        assert!(c3_card.replaces_waiting && c3_card.replaced_clashed && !c3_card.replaced_by_clashed);
        assert_eq!(decide_with(&state, &ada, chain3, true).await.unwrap().0.state, "allowed");
        std::fs::write(state.layout.instructions(), chain_base).unwrap();

        // If a head (`cy`) is demoted between proposals, the newer proposal goes only to remaining heads (`ada`):
        // `cy`'s old card is still marked replaced, but never leaks a link into `ada`'s DM (`replaced_by` is None).
        let after_p2 = "Line 1 (head).\nLine 2 (p2).\nLine 3.\nLine 4 (p1).\n";
        let both_heads = propose(&state, &place, Some(after_p2), "Line 1 (head).\nLine 2 (p2).\nLine 3 (a).\nLine 4 (p1).\n").await.unwrap();
        let both_copies = copies(&state, both_heads).await;
        let (cy_dm, _) = crate::chat::direct_between(&state, cy.id, claude.id).await.unwrap();
        let cy_old = both_copies.iter().find(|(_, ch, _)| *ch == cy_dm.id).map(|(m, _, _)| *m).unwrap();
        state.db.conn().await.execute("UPDATE users SET role = 'member' WHERE id = ?1", [cy.id]).await.unwrap();
        let ada_only = propose(&state, &place, Some(after_p2), "Line 1 (head).\nLine 2 (p2).\nLine 3 (b).\nLine 4 (p1).\n").await.unwrap();
        let cy_msg = crate::chat::message_by_id(&state.db, cy_old).await.unwrap().unwrap();
        assert_eq!(cy_msg.permission.as_ref().unwrap().state, REPLACED);
        assert_eq!(cy_msg.permission.as_ref().unwrap().replaced_by, None);
        assert!(cy_msg.permission.as_ref().unwrap().replaced_by_clashed);
        assert!(!cy_msg.body.contains("/?m="), "never link across DMs: {}", cy_msg.body);
        assert!(cy_msg.body.contains("where the two clashed, the newer one stands."), "{}", cy_msg.body);
        assert_eq!(decide_with(&state, &ada, ada_only, true).await.unwrap().0.state, "allowed");
        state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [cy.id]).await.unwrap();

        // Multi-waiting precedence (two older waiting proposals from before replacement existed): old1 and old2 both
        // change Line 1 differently, while new touches only Line 3. Newest-first merge means old2 beats old1.
        let base = "Alpha.\nBeta.\nGamma.\n";
        std::fs::write(state.layout.instructions(), base).unwrap();
        let old1 = propose(&state, &place, Some(base), "Alpha (old1).\nBeta.\nGamma.\n").await.unwrap();
        // Insert a second pending proposal row directly (simulating two cards already waiting before replacement).
        let (ada_dm, _) = crate::chat::direct_between(&state, ada.id, claude.id).await.unwrap();
        let old2 = {
            let conn = state.db.conn().await;
            let row = crate::chat::NewRow::new(ada_dm.id, claude.id, "May I change AGENTS.md?");
            let msg_id = crate::chat::insert_message(&conn, row).await.unwrap();
            conn.execute(
                "INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in)
                 VALUES (?1, ?1, ?2, 'AGENTS.md', 'Change', '', 'heads', 'pending', ?3, ?4, ?5, ?6)",
                (msg_id, PROPOSAL, now() + 1000, claude.id, ada.id, place.channel.id),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO instructions_proposals (request_id, base, content) VALUES (?1, ?2, ?3)",
                (msg_id, base, "Alpha (old2).\nBeta.\nGamma.\n"),
            )
            .await
            .unwrap();
            msg_id
        };
        let p3 = propose(&state, &place, Some(base), "Alpha.\nBeta.\nGamma (new).\n").await.unwrap();
        assert_eq!(recorded(&state.db, old1).await.unwrap().unwrap().0, REPLACED);
        assert_eq!(recorded(&state.db, old2).await.unwrap().unwrap().0, REPLACED);
        // p2 (already decided above) stays allowed, untouched.
        assert_eq!(recorded(&state.db, p2).await.unwrap().unwrap().0, "allowed");
        assert_eq!(decide_with(&state, &ada, p3, true).await.unwrap().0.state, "allowed");
        assert_eq!(std::fs::read_to_string(state.layout.instructions()).unwrap(), "Alpha (old2).\nBeta.\nGamma (new).\n");

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The cards of the request `id`: each card's id, its conversation and its text, in order.
    async fn copies(state: &AppState, id: Id) -> Vec<(Id, Id, String)> {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT m.id, m.channel_id, m.body FROM agent_requests r JOIN messages m ON m.id = r.message_id
                 WHERE r.request_id = ?1 ORDER BY m.created_at",
                [id],
            )
            .await
            .unwrap();
        let mut found = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            found.push((row.id(0).unwrap(), row.id(1).unwrap(), row.get(2).unwrap()));
        }
        found
    }

    #[tokio::test]
    async fn a_proposal_for_the_workspaces_instructions_goes_to_every_head_and_one_decides_for_all() {
        let data = std::env::temp_dir().join(format!("polybius-proposal-heads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = crate::layout::Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        std::fs::write(layout.instructions(), "Be kind.\n").unwrap();
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3),
                        ('{u4}', 'cy', 'Cy', 'head', 0, 4);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0),
                                                                             ('{c1}', '{u3}', 0);",
                    c1 = c(1),
                    u1 = crate::ids::u(1),
                    u2 = crate::ids::u(2),
                    u3 = crate::ids::u(3),
                    u4 = crate::ids::u(4),
                ),
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude, cy) = (users[0].clone(), users[1].clone(), users[2].clone(), users[3].clone());
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = Place { channel: general, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let id = propose(&state, &place, Some("Be kind.\n"), "Be kind.\nBe brief.\n").await.unwrap();

        // One card in each head's own conversation with the agent, none where the work was asked, all one request.
        let cards = copies(&state, id).await;
        let direct = |head: &User| {
            let (state, head, claude) = (state.clone(), head.clone(), claude.clone());
            async move { crate::chat::direct_of(&state.db, claude.id, head.id).await.unwrap().unwrap().id }
        };
        let (adas, cys) = (direct(&ada).await, direct(&cy).await);
        assert_eq!(cards.iter().map(|(_, channel, _)| *channel).collect::<Vec<_>>(), [adas, cys]);
        assert_eq!(cards[0].0, id);
        assert!(cards.iter().all(|(_, _, body)| body.starts_with("May I change the workspace's AGENTS.md? (asked by Bo in #general)")));
        assert!(cards[0].2.contains("Every head is asked, each here: whoever decides first decides for all."), "{}", cards[0].2);
        // Each head finds it waiting for them, as its copy in their own conversation; no one else does.
        let waiting = |who: &User| {
            let (state, who) = (state.clone(), who.clone());
            async move { waiting_for(&state, &who).await.unwrap().iter().map(|m| (m.id, m.channel_id)).collect::<Vec<_>>() }
        };
        assert_eq!(waiting(&ada).await, [(cards[0].0, adas)]);
        assert_eq!(waiting(&cy).await, [(cards[1].0, cys)]);
        assert!(waiting(&bo).await.is_empty() && waiting(&claude).await.is_empty());
        // Cy decides, from the copy in their conversation: it is decided for all, every copy saying who did.
        let card = decide_with(&state, &cy, id, true).await.unwrap().0;
        assert_eq!((card.state.as_str(), card.decided_by.as_deref()), ("allowed", Some("Cy")));
        assert!(copies(&state, id).await.iter().all(|(_, _, body)| body.ends_with("Approved by Cy.")));
        assert!(waiting(&ada).await.is_empty() && waiting(&cy).await.is_empty());
        assert_eq!(std::fs::read_to_string(state.layout.instructions()).unwrap(), "Be kind.\nBe brief.\n");
        assert!(matches!(decide_with(&state, &ada, id, false).await, Err(ApiError::Conflict(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_proposal_for_a_channels_instructions_goes_to_its_leads_and_the_heads() {
        let data = std::env::temp_dir().join(format!("polybius-proposal-channel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        // Ada, a head, is not in #engine; Bo leads it; Cy is a member of it.
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3),
                        ('{u4}', 'cy', 'Cy', 'member', 0, 4);
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{u1}', 0), ('{c2}', 'channel', 'engine', '{u2}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{u1}', 0, 'lead'), ('{c1}', '{u4}', 0, 'member'), ('{c1}', '{u3}', 0, 'member'),
                        ('{c2}', '{u2}', 0, 'lead'), ('{c2}', '{u4}', 0, 'member'), ('{c2}', '{u3}', 0, 'member');",
                    c1 = c(1),
                    c2 = c(2),
                    u1 = crate::ids::u(1),
                    u2 = crate::ids::u(2),
                    u3 = crate::ids::u(3),
                    u4 = crate::ids::u(4),
                ),
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude, cy) = (users[0].clone(), users[1].clone(), users[2].clone(), users[3].clone());
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let engine = crate::chat::channel_by_id(&state.db, c(2)).await.unwrap().unwrap();
        crate::repos::establish(&state, engine.id).await.unwrap();
        assert_eq!(crate::folders::committed_text(&state, engine.id, "AGENTS.md").await.unwrap(), None);
        // Asked by Cy in #general, for #engine's AGENTS.md.
        let place = Place { channel: general, thread_root: None, asker: cy.clone(), agent: claude.clone() };
        let proposed = |base: Option<&'static str>, content: &'static str| {
            let (state, place, engine) = (state.clone(), place.clone(), engine.clone());
            async move {
                propose_for_channel(&state, &place, &engine, base, content).await.unwrap()
            }
        };
        let id = proposed(None, "Test with cargo.\n").await;

        // Its card is in the channel, mentioning its leads.
        let cards = copies(&state, id).await;
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].1, engine.id);
        assert!(cards[0].2.starts_with("@bo: may I change this channel's AGENTS.md?"), "{}", cards[0].2);
        let card = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap().permission.unwrap();
        assert_eq!((card.deciders.as_str(), card.state.as_str()), ("leads", "pending"));
        // Waiting for its lead and the head, not for a member of it, nor the agent.
        let waiting = |who: &User| {
            let (state, who) = (state.clone(), who.clone());
            async move { waiting_for(&state, &who).await.unwrap().iter().map(|m| m.id).collect::<Vec<Id>>() }
        };
        assert_eq!(waiting(&bo).await, [id]);
        assert_eq!(waiting(&ada).await, [id]);
        assert!(waiting(&cy).await.is_empty() && waiting(&claude).await.is_empty());
        // Neither a member (even the one who asked) nor the agent decides it.
        assert!(matches!(decide_with(&state, &cy, id, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(decide_with(&state, &claude, id, true).await, Err(ApiError::Forbidden(_))));
        // Its lead approves: it is committed on the channel's main branch, by the lead, and the channel hears it.
        let decided = decide_with(&state, &bo, id, true).await.unwrap().0;
        assert_eq!((decided.state.as_str(), decided.decided_by.as_deref()), ("allowed", Some("Bo")));
        assert_eq!(
            crate::folders::committed_text(&state, engine.id, "AGENTS.md").await.unwrap().as_deref(),
            Some("Test with cargo.\n")
        );
        let repo = state.git.path_of(engine.id);
        let log = state.git.run(&repo, &["log", "-1", "--format=%an%n%B", "HEAD"], None, 4096).await.unwrap().text();
        assert!(log.starts_with("Bo\nUpdate AGENTS.md\n\nProposed by Claude, approved by Bo."), "{log}");
        let said = newest_in(&state, engine.id).await;
        assert_eq!((said.channel_id, said.body.as_str()), (engine.id, "AGENTS.md updated, approved by Bo."));
        // The agent is told where it was asked, for whom.
        let request = format!("(request {id})");
        let told = late::told_in_tests().iter().find(|t| t.said.contains(&request)).cloned().expect("told");
        assert_eq!((told.agent, told.place, told.person, told.wake), (claude.id, (c(1), None), cy.id, late::Wake::Yes));
        assert!(told.said.starts_with("Bo approved your proposal for #engine's AGENTS.md"), "{}", told.said);

        // The head, who is not in the channel, decides one too; then one made on the file as it was, merged with what
        // changed since.
        let edited = proposed(Some("Test with cargo.\n"), "Test with cargo.\nLint with clippy.\n").await;
        assert_eq!(decide_with(&state, &ada, edited, true).await.unwrap().0.state, "allowed");
        let apart = proposed(Some("Test with cargo.\n"), "Hello.\nTest with cargo.\n").await;
        let merged = decide_with(&state, &ada, apart, true).await.unwrap().0;
        assert_eq!(merged.state, "allowed");
        assert_eq!(
            crate::folders::committed_text(&state, engine.id, "AGENTS.md").await.unwrap().as_deref(),
            Some("Hello.\nTest with cargo.\nLint with clippy.\n")
        );
        // One that clashes with what changed since no longer applies; one denied changes nothing.
        let clash = proposed(Some("Test with cargo.\n"), "Test with make.\n").await;
        assert!(matches!(decide_with(&state, &bo, clash, true).await, Err(ApiError::Conflict(_))));
        assert_eq!(recorded(&state.db, clash).await.unwrap().unwrap().0, "outdated");
        // A second proposal for the channel's file replaces the agent's own still waiting there, carrying it; one denied
        // changes nothing.
        let now = "Hello.\nTest with cargo.\nLint with clippy.\n";
        let first = proposed(Some(now), "Hello.\nTest with cargo.\nLint with clippy.\nFormat with rustfmt.\n").await;
        let denied = proposed(Some(now), "Hi.\nTest with cargo.\nLint with clippy.\n").await;
        assert_eq!(recorded(&state.db, first).await.unwrap().unwrap().0, REPLACED);
        let card = crate::chat::message_by_id(&state.db, denied).await.unwrap().unwrap();
        assert_eq!(card.permission.unwrap().summary, "@@ -1,3 +1,4 @@\n-Hello.\n+Hi.\n Test with cargo.\n Lint with clippy.\n+Format with rustfmt.\n");
        assert_eq!(decide_with(&state, &bo, denied, false).await.unwrap().0.state, "denied");
        assert_eq!(
            crate::folders::committed_text(&state, engine.id, "AGENTS.md").await.unwrap().as_deref(),
            Some("Hello.\nTest with cargo.\nLint with clippy.\n")
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn cards_of_what_agents_no_longer_ask_are_retired() {
        let data = std::env::temp_dir().join(format!("polybius-retired-cards-{}", std::process::id()));
        let (state, ada, bo, claude, _) = people(&data, true).await;
        // A command asked about under a permission mode, and a read of a terminal, both still waiting, and one decided;
        // the settings of before (who approved them, what the agent read, its permission mode), which stay.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES
                     ('{ten}', '{c1}', '{k}', 'may I run this command?', 1),
                     ('{eleven}', '{c1}', '{k}', 'may I read a terminal?', 2),
                     ('{twelve}', '{c1}', '{k}', 'may I edit this file?', 3);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at)
                 VALUES ('{ten}', '{ten}', 'permission', 'Bash', 'Run this command', 'ls', 'members', 'pending', 0),
                        ('{eleven}', '{eleven}', 'terminal', 'terminal', 'Read a terminal on the server', '{{}}', 'admin', 'pending', 0),
                        ('{twelve}', '{twelve}', 'permission', 'Edit', 'Edit this file', 'a.rs', 'members', 'allowed', 0);
                 INSERT OR REPLACE INTO settings (key, value) VALUES ('agent_approvals', 'heads'),
                     ('agent_reads_own_channels', '0'), ('agent_harness_4', '{{\"effort\":\"high\",\"permissions\":\"plan\"}}'),
                     ('agent_harness_5', '{{\"model\":\"m\"}}');",
                ten = m(10),
                eleven = m(11),
                twelve = m(12),
                c1 = c(1),
                k = claude.id,
            ))
            .await
            .unwrap();
        // The migration that retired them, run on what was there before it.
        let retiring = crate::db::MIGRATIONS
            .iter()
            .map(crate::db::Step::sql)
            .find(|m| m.contains("Retired: agents no longer ask"))
            .unwrap();
        state.db.conn().await.execute_batch(retiring).await.unwrap();
        for (key, value) in [
            // (The settings stay this round, for the live version a rollback without a backup puts back.)
            ("agent_approvals", Some("heads")),
            ("agent_reads_own_channels", Some("0")),
            ("agent_harness_4", Some(r#"{"effort":"high","permissions":"plan"}"#)),
            ("agent_harness_5", Some(r#"{"model":"m"}"#)),
        ] {
            assert_eq!(crate::db::setting(&state.db, key).await.unwrap().as_deref(), value, "{key}");
        }
        for id in [m(10), m(11)] {
            assert_eq!(recorded(&state.db, id).await.unwrap().unwrap().0, "outdated");
            let card = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
            assert!(card.body.ends_with("Retired: agents no longer ask for this, so nothing was done."), "{}", card.body);
            assert!(matches!(decide_with(&state, &ada, id, true).await, Err(ApiError::Conflict(_))));
        }
        // What was decided stays as it was decided.
        assert_eq!(recorded(&state.db, m(12)).await.unwrap().unwrap().0, "allowed");
        assert!(crate::chat::message_by_id(&state.db, m(12)).await.unwrap().unwrap().body.ends_with("edit this file?"));
        // Nobody waits for them, and nobody decides them, a member or the agent least of all.
        assert!(waiting_for(&state, &ada).await.unwrap().is_empty());
        assert!(matches!(decide_with(&state, &bo, m(10), true).await, Err(ApiError::Conflict(_))));
        assert!(matches!(decide_with(&state, &claude, m(10), true).await, Err(ApiError::Forbidden(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
    #[tokio::test]
    async fn an_old_conduct_proposal_decided_is_only_told_and_never_where_the_agent_left() {
        let data = std::env::temp_dir().join(format!("polybius-conduct-told-{}", std::process::id()));
        let (state, ada, bo, claude, _) = people(&data, true).await;
        // Two old proposals for the agents' conduct, made in #general for Bo.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES
                     ('{one}', '{c1}', '{k}', 'may I change the conduct?', 1), ('{two}', '{c1}', '{k}', 'and again?', 2);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in)
                 VALUES ('{one}', '{one}', '{CONDUCT}', '', 'Change the conduct', 'Be kind.', 'heads', 'pending', 0, '{k}', '{b}', '{c1}'),
                        ('{two}', '{two}', '{CONDUCT}', '', 'Change the conduct', 'Be brief.', 'heads', 'pending', 0, '{k}', '{b}', '{c1}');",
                one = m(930),
                two = m(931),
                c1 = c(1),
                k = claude.id,
                b = bo.id,
            ))
            .await
            .unwrap();
        let told_of = |id: Id| {
            let request = format!("(request {id})");
            late::told_in_tests().iter().find(|t| t.said.contains(&request)).cloned()
        };
        // Decided, it no longer applies: the agent is told where it asked, for Bo, without being woken for it.
        assert!(decide_with(&state, &ada, m(930), true).await.is_ok());
        assert_eq!(recorded(&state.db, m(930)).await.unwrap().unwrap().0, "outdated");
        let told = told_of(m(930)).expect("the agent is told");
        assert_eq!((told.agent, told.place, told.person, told.wake), (claude.id, (c(1), None), bo.id, late::Wake::No));
        assert!(told.said.starts_with("Your old proposal for the agents' conduct"), "{}", told.said);
        // Taken out of #general, it is not told there what became of the other.
        let out = format!("DELETE FROM members WHERE channel_id = '{}' AND user_id = '{}'", c(1), claude.id);
        state.db.conn().await.execute_batch(&out).await.unwrap();
        assert!(decide_with(&state, &ada, m(931), false).await.is_ok());
        assert_eq!(recorded(&state.db, m(931)).await.unwrap().unwrap().0, "outdated");
        assert!(told_of(m(931)).is_none());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
