//! What the agent is told of its requests decided, and its requests kept for its `requests` tool. A request's card
//! waits until someone decides it; the agent waits on none of them, and is told, where it asked, for it alone (as `told`
//! tells it things, kept for its `notices` tool too), what became of a proposal for the workspace's instructions.
//!
//! Each request keeps which agent made it, for whom and where (see `record`), and what a terminal's read gave, from
//! when agents asked for those, so the agent looks its requests up again with its `requests` tool (`of_agent`).

use std::time::Duration;

use polybius_protocol::{Id, Kind, Named, User};
use serde_json::Value;

use super::{PERMISSION, TERMINAL, lowercase_first};
use crate::{
    AppState,
    db::{Db, RowIds},
    error::ApiResult,
};

/// How long the notice of a late decision waits for other work in its place to end, before it gives up (the
/// decision stands, and the agent's `requests` tool still shows it).
#[cfg_attr(test, allow(dead_code))]
const WAIT_AT_MOST: Duration = Duration::from_secs(30 * 60);

/// A request as it is kept: its id (its first card's), kind, action and summary, state, who decided it (by name)
/// and when, when it was made, by which agent, for whom, where (the conversation and thread it worked in), and what it
/// gave (a terminal's snapshot, approved, from when agents asked for those).
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    pub id: Id,
    pub kind: String,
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
    pub result: Option<String>,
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
        let id = serde_json::from_value::<Named>(kept["id"].clone()).ok()?.id(Kind::Terminal);
        Some((id, name, kept["ended"].as_bool().unwrap_or(false), lines))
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

/// How a terminal's read is said: `last 200 lines`, `last 2,000 lines`.
fn last_lines(lines: usize) -> String {
    if lines == 1 {
        return "last line".to_owned();
    }
    let digits = lines.to_string();
    let mut grouped = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("last {grouped} lines")
}

/// The columns `Kept` reads, from `agent_requests r` (its first card), its card's message `m` and its decider `u`.
const KEPT: &str = "SELECT r.request_id, r.kind, r.action, r.summary, r.state, u.display_name, r.decided_at,
        r.created_at, r.agent_id, r.asked_by, COALESCE(NULLIF(r.asked_in, ''), m.channel_id), r.asked_thread, r.result
    FROM agent_requests r JOIN messages m ON m.id = r.message_id LEFT JOIN users u ON u.id = r.decided_by";

fn kept_from(row: &turso::Row) -> turso::Result<Kept> {
    Ok(Kept {
        id: row.id(0)?,
        kind: row.get(1)?,
        action: row.get(2)?,
        summary: row.get(3)?,
        state: row.get(4)?,
        decided_by: row.get(5)?,
        decided_at: row.get(6)?,
        made_at: row.get(7)?,
        agent: row.id_if_any(8)?,
        asked_by: row.id_if_any(9)?,
        asked_in: row.id(10)?,
        asked_thread: row.id_if_any(11)?,
        result: row.get(12)?,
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
                "{KEPT} WHERE r.message_id = r.request_id AND r.agent_id = ?1 AND (?2 = '' OR r.request_id = ?2)
                 ORDER BY m.created_at DESC LIMIT ?3"
            ),
            (agent, crate::db::key_of(one), limit),
        )
        .await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        found.push(kept_from(&row)?);
    }
    Ok(found)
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
            crate::told::deliver_as_work(state, &config, &agent, &person, &channel, place.1, &say, WAIT_AT_MOST, &what)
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
    #[test]
    fn the_late_words_say_it_is_for_the_agent_alone() {
        assert!(super::words("Ada approved.", true).starts_with("Polybius tells you, for you alone"));
        assert!(super::words("Ada approved.", false).starts_with("Ada approved. Polybius tells you so here"));
    }
}
