//! Requests decided after their call stopped waiting. A request's card waits until someone decides it, but the call
//! that asked waits only a few minutes (`QUICK`, above): past that, or once its work ended, the agent was told the
//! request stays open. Decided later, the decision takes effect at once all the same, and the agent is told, where it
//! asked, for it alone (as `told` tells it things, kept for its `notices` tool too):
//!
//! - what it asked to do as it works, approved: a one-time grant of exactly that request (the agent, the place, the
//!   tool, and a hash of the input as it was asked, see `input_hash`), used up the next time it asks the same there,
//!   which then goes through at once, with no new card (`use_grant`). Grants never expire either.
//! - a terminal's read, approved: its snapshot is taken then (the same terminal, the same lines), with its
//!   secret-looking values hidden, kept with the request, and given to the agent in the notice (or, too long, through
//!   its `requests` tool).
//! - either, denied: the agent is told so.
//! - a proposal for the workspace's instructions that no longer applies (the file changed since, and the two clash):
//!   the agent is told so.
//!
//! Each request keeps which agent made it, for whom and where (see `record`), and what a terminal's read gave
//! (`keep_result`), so the agent looks its requests up again with its `requests` tool (`of_agent`).

use std::{sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use polybius_protocol::{Id, User};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{PERMISSION, TERMINAL, last_lines, lowercase_first};
use crate::{
    AppState,
    db::{Db, now},
    error::ApiResult,
};

/// How long the notice of a late decision waits for other work in its place to end, before it gives up (the
/// decision stands, and the agent's `requests` tool still shows it).
#[cfg_attr(test, allow(dead_code))]
const WAIT_AT_MOST: Duration = Duration::from_secs(30 * 60);

/// The most of a terminal's snapshot a notice holds, in characters: a longer one is given by the `requests` tool.
const IN_A_NOTICE: usize = 6_000;

/// A hash of what is asked: the tool, and its input as the relay got it (its keys in order, so the same input always
/// hashes the same).
pub(super) fn input_hash(tool: &str, input: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tool.as_bytes());
    hasher.update(b"\n");
    hasher.update(canonical(input).as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

/// A JSON value as text, every object's keys in order.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort();
            let inside: Vec<String> =
                keys.iter().map(|k| format!("{}:{}", Value::String((*k).clone()), canonical(&fields[k.as_str()]))).collect();
            format!("{{{}}}", inside.join(","))
        }
        Value::Array(items) => format!("[{}]", items.iter().map(canonical).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

/// Uses up the agent's grant of exactly this request in this place (`spot`: the conversation and the thread), if it
/// has one: the request it was granted by.
pub(super) async fn use_grant(
    db: &Db,
    agent: Id,
    (channel, thread): (Id, Option<Id>),
    tool: &str,
    hash: &str,
) -> ApiResult<Option<Id>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT request_id FROM agent_grants WHERE agent_id = ?1 AND channel_id = ?2 AND COALESCE(thread_root, 0) = ?3
             AND tool = ?4 AND input_hash = ?5 AND used_at IS NULL ORDER BY request_id LIMIT 1",
            (agent, channel, thread.unwrap_or(0), tool, hash),
        )
        .await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    let request: Id = row.get(0)?;
    drop(rows);
    let used = conn
        .execute("UPDATE agent_grants SET used_at = ?1 WHERE request_id = ?2 AND used_at IS NULL", (now(), request))
        .await?;
    Ok((used > 0).then_some(request))
}

/// A request as it is kept: its id (its first card's), kind, tool, action and summary, state, who decided it (by name)
/// and when, when it was made, by which agent, for whom, where (the conversation and thread it worked in), the hash
/// of what it asked, and what it gave (a terminal's snapshot, approved).
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    pub id: Id,
    pub kind: String,
    pub tool: String,
    pub action: String,
    pub summary: String,
    pub state: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<i64>,
    pub made_at: i64,
    pub agent: Option<Id>,
    pub asked_by: Option<Id>,
    pub asked_in: Id,
    pub asked_thread: Option<Id>,
    pub hash: Option<String>,
    pub result: Option<String>,
    /// Approved after its call stopped waiting, what it asks to do as it works: whether its grant is still unused.
    pub grant_unused: Option<bool>,
}

impl Kept {
    /// A terminal's read: which terminal (its id and name), whether it had ended, and how many of its last lines.
    pub fn terminal(&self) -> Option<(Id, String, bool, usize)> {
        if self.kind != TERMINAL {
            return None;
        }
        let kept: Value = serde_json::from_str(&self.summary).ok()?;
        let lines = kept["lines"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
        let name = kept["session"].as_str().unwrap_or_default().to_owned();
        Some((kept["id"].as_i64()?, name, kept["ended"].as_bool().unwrap_or(false), lines))
    }

    /// What it asks, in words, short: `run this command \`cargo test\``.
    pub fn what(&self) -> String {
        if let Some((_, name, ended, lines)) = self.terminal() {
            let ended = if ended { " (ended)" } else { "" };
            return format!("read {name}{ended}, its {}", last_lines(lines));
        }
        let what = lowercase_first(&self.action);
        let summary = self.summary.trim();
        if self.kind != PERMISSION || summary.is_empty() || summary.contains(['\n', '`']) || summary.chars().count() > 200 {
            return what;
        }
        format!("{what} `{summary}`")
    }
}

/// The columns `Kept` reads, from `agent_requests r` (its first card), its card's message `m`, its decider `u` and its
/// grant `g`.
const KEPT: &str = "SELECT r.request_id, r.kind, r.tool, r.action, r.summary, r.state, u.display_name, r.decided_at,
        r.created_at, r.agent_id, r.asked_by, COALESCE(r.asked_in, m.channel_id), r.asked_thread, r.input_hash, r.result,
        g.request_id, g.used_at
    FROM agent_requests r JOIN messages m ON m.id = r.message_id LEFT JOIN users u ON u.id = r.decided_by
    LEFT JOIN agent_grants g ON g.request_id = r.request_id";

fn kept_from(row: &turso::Row) -> turso::Result<Kept> {
    Ok(Kept {
        id: row.get(0)?,
        kind: row.get(1)?,
        tool: row.get(2)?,
        action: row.get(3)?,
        summary: row.get(4)?,
        state: row.get(5)?,
        decided_by: row.get(6)?,
        decided_at: row.get(7)?,
        made_at: row.get(8)?,
        agent: row.get(9)?,
        asked_by: row.get(10)?,
        asked_in: row.get(11)?,
        asked_thread: row.get(12)?,
        hash: row.get(13)?,
        result: row.get(14)?,
        grant_unused: row.get::<Option<Id>>(15)?.map(|_| row.get::<Option<i64>>(16)).transpose()?.map(|used| used.is_none()),
    })
}

/// A request, by its id.
pub(super) async fn kept(db: &Db, id: Id) -> ApiResult<Option<Kept>> {
    let conn = db.conn().await;
    let mut rows = conn.query(format!("{KEPT} WHERE r.message_id = ?1 AND r.request_id = ?1"), [id]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(kept_from(&row)?),
        None => None,
    })
}

/// `agent`'s requests (`one`: only that one), newest first, `limit` at most.
pub(crate) async fn of_agent(db: &Db, agent: Id, one: Option<Id>, limit: i64) -> ApiResult<Vec<Kept>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "{KEPT} WHERE r.message_id = r.request_id AND r.agent_id = ?1 AND (?2 = 0 OR r.request_id = ?2)
                 ORDER BY r.request_id DESC LIMIT ?3"
            ),
            (agent, one.unwrap_or(0), limit),
        )
        .await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        found.push(kept_from(&row)?);
    }
    Ok(found)
}

/// Keeps what a request gave the agent (a terminal's snapshot, its secret-looking values hidden), for its `requests`
/// tool.
pub(crate) async fn keep_result(db: &Db, id: Id, result: &str) {
    let conn = db.conn().await;
    if let Err(e) = conn.execute("UPDATE agent_requests SET result = ?1 WHERE request_id = ?2", (result, id)).await {
        tracing::warn!("What the agent's request {id} gave could not be kept: {e}");
    }
}

/// `me` decided the request `id` (`allow`: approved) after its call had stopped waiting: it takes effect (a grant of
/// what it asks, or a terminal's snapshot taken now from `terminals`), and the agent is told where it asked.
pub(super) async fn decided(state: &AppState, id: Id, me: &User, allow: bool, terminals: &Arc<crate::terminal::Terminals>) {
    let request = match kept(&state.db, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(e) => {
            tracing::error!("The agent's request {id}, decided, could not be read: {e}");
            return;
        }
    };
    let name = &me.display_name;
    let lookup = format!("Your `requests` tool looks it up again: {{\"request\": {id}}}.");
    let said = match (request.kind.as_str(), allow) {
        (PERMISSION, true) => {
            if let Err(e) = grant(&state.db, &request).await {
                tracing::error!("The grant of the agent's request {id} could not be kept: {e}");
                return;
            }
            format!(
                "{name} approved your request {id} to {what}, after your call had stopped waiting. It is allowed once: \
                 do it again now, here, exactly as you asked it, and it goes through at once, with no new card. {lookup}",
                what = request.what()
            )
        }
        (TERMINAL, true) => snapshot(state, &request, name, terminals).await,
        (PERMISSION | TERMINAL, false) => format!(
            "{name} denied your request {id} to {what}. Do not try to do it another way: go on without it, or stop, and \
             say so to the person you work for. {lookup}",
            what = request.what()
        ),
        _ => return,
    };
    tell(state, &request, me, said);
}

/// A proposal for the workspace's instructions that `me` approved no longer applies: the agent is told, where it
/// proposed it.
pub(super) async fn proposal_outdated(state: &AppState, id: Id, me: &User) {
    let request = match kept(&state.db, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(e) => {
            tracing::error!("The agent's proposal {id} could not be read: {e}");
            return;
        }
    };
    let file = crate::work::INSTRUCTIONS;
    let said = format!(
        "{} approved your proposal for the workspace's {file} (request {id}), but {file} changed since you proposed it, \
         and the two clash, so nothing was written. Read it again, and propose a new version if your change still \
         matters.",
        me.display_name
    );
    tell(state, &request, me, said);
}

/// Tells the agent that made the request `id` what became of it (`said`) where it asked, for whom it asked (else for
/// `decider`), when it waits on nothing (a proposal for the workspace's instructions): into its session there, its turn
/// under way or else its next input, never a turn of its own; kept for its `notices` tool.
pub(super) async fn note(state: &AppState, id: Id, decider: &User, said: &str) {
    let request = match kept(&state.db, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(e) => {
            tracing::error!("The agent's request {id} could not be read: {e}");
            return;
        }
    };
    let Some(agent) = request.agent else { return };
    let at = (request.asked_in, request.asked_thread);
    crate::work::note_for(state, at, agent, request.asked_by.unwrap_or(decider.id), said).await;
}

/// Grants `request` (approved after its call stopped waiting) once: the agent, where it asked, the tool and the hash.
async fn grant(db: &Db, request: &Kept) -> ApiResult<()> {
    let (Some(agent), Some(hash)) = (request.agent, request.hash.as_deref()) else {
        // (A request from before requests kept what they asked: nothing to grant.)
        return Ok(());
    };
    let conn = db.conn().await;
    conn.execute(
        "INSERT OR IGNORE INTO agent_grants (request_id, agent_id, channel_id, thread_root, tool, input_hash, granted_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        (request.id, agent, request.asked_in, request.asked_thread, request.tool.as_str(), hash, now()),
    )
    .await?;
    Ok(())
}

/// A terminal's read approved by `name` after its call stopped waiting: its snapshot taken now from `terminals`, its
/// secret-looking values hidden, kept with the request; what the agent is told of it.
async fn snapshot(state: &AppState, request: &Kept, name: &str, terminals: &Arc<crate::terminal::Terminals>) -> String {
    let id = request.id;
    let Some((terminal, session, _, lines)) = request.terminal() else {
        return format!("{name} approved your request {id} to read a terminal, but it no longer says which.");
    };
    let Some(snapshot) = terminals.snapshot(terminal, lines) else {
        tracing::info!("The agent's request {id} to read {session} was approved by {name} late, but it was closed");
        return format!(
            "{name} approved your request {id} to read {session}, after your call had stopped waiting, but it was closed \
             or deleted meanwhile, so there is nothing to read."
        );
    };
    let text = crate::server_read::redact(&snapshot.text);
    let taken = format!("{} UTC", &crate::db::utc(snapshot.at)[..19]);
    let ended = snapshot
        .ended_at
        .map(|at| format!(" It had ended at {} UTC: this is what it showed last.", &crate::db::utc(at)[..16]))
        .unwrap_or_default();
    let kept = format!("{} ({}, taken {taken}){ended}\n{text}", snapshot.name, last_lines(snapshot.lines));
    keep_result(&state.db, id, &kept).await;
    // (What it showed is never logged: it may hold a secret.)
    tracing::info!(
        "The agent was given {} lines of {session} (terminal {terminal}, request {id}), approved by {name} late",
        snapshot.lines
    );
    if let (Some(agent), Some(asker)) = (request.agent, request.asked_by) {
        let shown = format!("{session}, {}", last_lines(lines));
        let outcome = format!("approved by {name} later");
        crate::server_read::record_terminal_of(state, agent, asker, &shown, &outcome, text.len() as u64).await;
    }
    let given = if text.trim().is_empty() {
        "It shows nothing.".to_owned()
    } else if text.chars().count() <= IN_A_NOTICE {
        let fence = super::fence(&text);
        format!("Here it is:\n{fence}\n{}\n{fence}", text.trim_end_matches('\n'))
    } else {
        format!("It is too long to give here: your `requests` tool gives it whole: {{\"request\": {id}}}.")
    };
    format!(
        "{name} approved your request {id} to read {session}, after your call had stopped waiting: its snapshot ({}, \
         taken {taken}, its secret-looking values hidden) is for that request alone.{ended} {given} Never pass on a \
         secret it shows. Your `requests` tool gives it again: {{\"request\": {id}}}.",
        last_lines(snapshot.lines)
    )
}

/// A notice of a late decision, as the tests see it: the agent, the place and the words.
#[cfg(test)]
pub(crate) type ToldInTests = (Id, (Id, Option<Id>), String);

/// The notices of late decisions given in the tests, rather than to an agent at work.
#[cfg(test)]
pub(crate) fn told_in_tests() -> std::sync::MutexGuard<'static, Vec<ToldInTests>> {
    static TOLD: std::sync::Mutex<Vec<ToldInTests>> = std::sync::Mutex::new(Vec::new());
    TOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Tells the agent that made `request` what became of it (`said`), where it asked, for whom it asked (else for
/// `decider`), for it alone: in the background, as `told` tells it things (into its session at work there, else as a
/// piece of work of its own once no other work is under way there).
fn tell(state: &AppState, request: &Kept, decider: &User, said: String) {
    let Some(agent) = request.agent else { return };
    let place = (request.asked_in, request.asked_thread);
    #[cfg(test)]
    {
        let _ = (state, decider);
        told_in_tests().push((agent, place, said));
    }
    #[cfg(not(test))]
    {
        let (state, decider, asker, id) = (state.clone(), decider.clone(), request.asked_by, request.id);
        tokio::spawn(async move {
            let what = format!("what became of its request {id}");
            let Ok(Some(agent)) = crate::auth::user_by_id(&state.db, agent).await else { return };
            let Some((own, config)) = crate::told::as_agent(&state, &agent, &what).await else { return };
            let state = &own;
            let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, place.0).await else { return };
            let person = match asker {
                Some(asker) => crate::auth::user_by_id(&state.db, asker).await.ok().flatten().unwrap_or(decider),
                None => decider,
            };
            let say = |joined: bool| words(&said, joined);
            let at = now();
            crate::told::deliver_as_work(state, &config, &agent, &person, &channel, place.1, at, &say, WAIT_AT_MOST, &what)
                .await;
        });
    }
}

/// What the agent is told of a late decision (`said`), into a turn under way (`joined`) or as a piece of work of its
/// own.
fn words(said: &str, joined: bool) -> String {
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} Act on it once what you are doing allows; if \
             this is all you have to answer, answer only the word quiet, and nothing is posted."
        );
    }
    format!(
        "{said} Polybius tells you so here, where you asked, for you alone: no one sees it. Do what follows from it with \
         your tools, and tell the person you work for where things stand: nothing you write outside a tool call reaches \
         anyone. When there is nothing to do, send nothing, and answer only quiet."
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_same_input_hashes_the_same_whatever_its_keys_order() {
        let a = super::input_hash("Bash", &json!({ "command": "ls", "description": "List" }));
        let b = super::input_hash("Bash", &serde_json::from_str(r#"{"description":"List","command":"ls"}"#).unwrap());
        assert_eq!(a, b);
        assert_ne!(a, super::input_hash("Bash", &json!({ "command": "ls -a", "description": "List" })));
        assert_ne!(a, super::input_hash("Read", &json!({ "command": "ls", "description": "List" })));
        assert_eq!(
            super::canonical(&json!({ "b": [1, { "d": 2, "c": "x" }], "a": null })),
            r#"{"a":null,"b":[1,{"c":"x","d":2}]}"#
        );
    }

    #[test]
    fn the_late_words_say_it_is_for_the_agent_alone() {
        assert!(super::words("Ada approved.", true).starts_with("Polybius tells you, for you alone"));
        assert!(super::words("Ada approved.", false).starts_with("Ada approved. Polybius tells you so here"));
    }
}
