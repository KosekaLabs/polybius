//! What the agent is told of its requests decided, and its requests kept for its `requests` tool. A request's card
//! waits until someone decides it; the agent waits on none of them, and is told, where it asked, for it alone (kept for
//! its `notices` tool too), what became of it: a proposal for an `AGENTS.md`, commits held, decided in time or too late,
//! woken for it if idle (see `note`).
//!
//! Each request keeps which agent made it, for whom and where (see `record`), and what a terminal's read gave, from
//! when agents asked for those, so the agent looks its requests up again with its `requests` tool (`of_agent`).

use polybius_protocol::{Id, User};
use serde_json::Value;

use super::{ONE_CARD, PERMISSION, QUESTIONS, TERMINAL, lowercase_first};
use crate::{
    AppState,
    db::{Db, RowIds},
    error::ApiResult,
};

/// A request as it is kept: its id (its first card's), kind, action and summary, state, who decided it (by name)
/// and when, when it was made, by which agent, for whom, where (the conversation and thread it worked in), what it
/// gave (a terminal's snapshot, approved, from when agents asked for those), and why it no longer applies if outdated.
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
    /// Why it no longer applies, when its state is `outdated`.
    pub outdated_reason: polybius_protocol::OutdatedReason,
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
        let id = polybius_protocol::id::terminal_as_kept(kept["id"].clone()).ok()?;
        Some((id, name, kept["ended"].as_bool().unwrap_or(false), lines))
    }

    /// What it asks, in words, short: `run this command \`cargo test\``, `questions: Which colour?`.
    pub fn what(&self) -> String {
        if let Some((_, name, ended, lines)) = self.terminal() {
            let ended = if ended { " (ended)" } else { "" };
            return format!("read {name}{ended}, its {}", last_lines(lines));
        }
        if self.kind == QUESTIONS {
            return format!("questions: {}", self.action);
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

/// The columns `Kept` reads, from `agent_requests r` (its first card), its card's message `m` and its decider `u`. A
/// request whose cards were all deleted is still read, from the row its last card left (see `chat::take_off_message`):
/// where it was asked is then its own record of it. Callers add their conditions after `AND`.
const KEPT: &str = "SELECT r.request_id, r.kind, r.action, r.summary, r.state, u.display_name, r.decided_at,
        r.created_at, r.agent_id, r.asked_by, COALESCE(NULLIF(r.asked_in, ''), m.channel_id), r.asked_thread, r.result,
        r.outdated_reason
    FROM agent_requests r LEFT JOIN messages m ON m.id = r.message_id LEFT JOIN users u ON u.id = r.decided_by
    WHERE (m.id IS NOT NULL OR NULLIF(r.asked_in, '') IS NOT NULL)";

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
        outdated_reason: polybius_protocol::OutdatedReason::named(&row.get::<String>(13)?),
    })
}

/// A request, by its id.
pub(super) async fn kept(db: &Db, id: Id) -> ApiResult<Option<Kept>> {
    let conn = db.conn().await;
    let mut rows = conn.query(format!("{KEPT} AND r.request_id = ?1 AND {ONE_CARD}"), [id]).await?;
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
                "{KEPT} AND {ONE_CARD} AND r.agent_id = ?1 AND (?2 = '' OR r.request_id = ?2)
                 ORDER BY r.created_at DESC, m.created_at DESC LIMIT ?3"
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

/// What the agent is told of its requests still waiting on `person` (each with a card in its direct conversation with
/// them), as it writes to them or takes their request: which, what each asks and since when, and that they see each
/// docked at the bottom of that conversation. None when none waits on them. (Never another agent's requests.)
pub(crate) async fn waiting_on(db: &Db, agent: Id, person: &User) -> ApiResult<Option<String>> {
    let waiting: Vec<Kept> = {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                format!(
                    "{KEPT} AND r.agent_id = ?1 AND r.state = 'pending' AND m.channel_id IN (
                         SELECT c.id FROM channels c JOIN members a ON a.channel_id = c.id AND a.user_id = ?1
                         JOIN members p ON p.channel_id = c.id AND p.user_id = ?2 WHERE c.kind = 'direct')
                     ORDER BY r.created_at, r.message_id"
                ),
                (agent, person.id),
            )
            .await?;
        let mut waiting = Vec::new();
        while let Some(row) = rows.next().await? {
            waiting.push(kept_from(&row)?);
        }
        waiting
    };
    if waiting.is_empty() {
        return Ok(None);
    }
    let listed: Vec<String> = waiting
        .iter()
        .map(|r| format!("request {} ({}), waiting since {}", r.id, r.what(), crate::agent_tools::time(r.made_at, false)))
        .collect();
    let name = &person.display_name;
    let (requests, them) = if waiting.len() == 1 { ("request", "it") } else { ("requests", "them") };
    Ok(Some(format!(
        "Your {requests} still waiting on {name}: {}. {name} sees {them} docked at the bottom of their conversation with \
         you, to decide or answer there: `requests` shows how each stands.",
        listed.join("; ")
    )))
}

/// A proposal for the workspace's instructions that `me` approved no longer applies: the agent is told, where it
/// proposed it.
pub(super) async fn proposal_outdated(state: &AppState, id: Id, me: &User) {
    let file = crate::work::INSTRUCTIONS;
    let said = format!(
        "{} approved your proposal for the workspace's {file} (request {id}), but {file} changed since you proposed it, \
         and the two clash, so nothing was written. Read it again, and propose a new version if your change still \
         matters.",
        me.display_name
    );
    note(state, id, &said, Wake::Yes).await;
}

/// Whether the agent is woken for what it is told of its request (see `note`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wake {
    /// Woken for it if idle, so that it acts on the decision then.
    Yes,
    /// Only told, into its turn under way or with its next input: nothing follows from it.
    No,
}

/// Tells the agent that made the request `id` what became of it (`said`), where it asked, for whom it asked while they
/// are still there (else on its own account, see `told::told_for`), for it alone. With `Wake::Yes`, as Polybius tells
/// it of its jobs' ends (see `agent_tools::wake_for`): into its turn under way, else waking or starting its session,
/// and when no session can take it, kept and given again (`told::keep_undelivered`), through restarts; with `Wake::No`,
/// into its turn under way or with its next input (`work::note_for`). Either way it is kept for its `notices` tool. In
/// a conversation it no longer works in, it is not told (its `requests` tool still shows the decision). Answers whether
/// it is done with: told (handed on), or no one is there to tell; not when what it needed could not be read.
pub(super) async fn note(state: &AppState, id: Id, said: &str, wake: Wake) -> bool {
    let request = match kept(&state.db, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return true,
        Err(e) => {
            tracing::error!("The agent's request {id} could not be read, so it is not told what became of it: {e}");
            return false;
        }
    };
    let Some(agent) = request.agent else { return true };
    let agent = match crate::auth::user_by_id(&state.db, agent).await {
        Ok(Some(agent)) => agent,
        Ok(None) => {
            tracing::info!("The agent of request {id} is gone: no one is told what became of it");
            return true;
        }
        Err(e) => {
            tracing::error!("The agent of request {id} could not be read, so it is not told: {e}");
            return false;
        }
    };
    let place = (request.asked_in, request.asked_thread);
    if crate::work::membership(state, agent.id, place.0).await == crate::work::Membership::Out {
        let who = &agent.username;
        tracing::info!("{who} is not told what became of request {id}: it no longer works where it asked");
        return true;
    }
    let (person, _, why) = crate::told::told_for(state, &agent, request.asked_by.unwrap_or(agent.id), None, place.0).await;
    let text = words(said, why.as_deref());
    #[cfg(test)]
    told_in_tests().push(Told { agent: agent.id, place, person: person.id, said: text, wake });
    #[cfg(not(test))]
    {
        let state = state.clone();
        tokio::spawn(async move { give(&state, &agent, &person, place, text, wake).await });
    }
    true
}

/// What `note` tells, given: woken for it (`wake_for`, which keeps it when no session can take it), else into its next
/// input.
async fn give(state: &AppState, agent: &User, person: &User, place: (Id, Option<Id>), text: String, wake: Wake) {
    if wake == Wake::Yes {
        match crate::chat::channel_by_id(&state.db, place.0).await {
            Ok(Some(channel)) => {
                let woken = crate::agent_tools::wake_for(state, agent, person, None, &channel, place.1, text.clone(), KIND);
                match woken.await {
                    Ok(_) => return,
                    Err(not) if not.kept => return tracing::info!("{} is told its {KIND} later: {not}", agent.username),
                    Err(not) => tracing::info!("{} could not be woken for its {KIND}: {not}", agent.username),
                }
                // (Taken out of it meanwhile: not told there.)
                if crate::work::membership(state, agent.id, place.0).await == crate::work::Membership::Out {
                    return;
                }
            }
            Ok(None) => return tracing::info!("{} is not told its {KIND}: the place it asked in is gone", agent.username),
            Err(e) => tracing::error!("The place {} could not be read to wake {} for its {KIND}: {e}", place.0, agent.username),
        }
    }
    crate::work::note_for(state, place, agent.id, person.id, &text).await;
}

/// What the agent's notices name what it is told of its requests.
const KIND: &str = "card decided";

/// A notice of a decision, as the tests see it: the agent, the place, for whom, the words, and whether it wakes it.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct Told {
    pub agent: Id,
    pub place: (Id, Option<Id>),
    pub person: Id,
    pub said: String,
    pub wake: Wake,
}

/// The notices of decisions given in the tests, rather than to an agent at work.
#[cfg(test)]
pub(crate) fn told_in_tests() -> std::sync::MutexGuard<'static, Vec<Told>> {
    static TOLD: std::sync::Mutex<Vec<Told>> = std::sync::Mutex::new(Vec::new());
    TOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the agent is told of a decision (`said`), with why it is told on its own account (`why`, see
/// `told::told_for`), and what it is to do of it.
fn words(said: &str, why: Option<&str>) -> String {
    let why = why.map(|why| format!(" {why}")).unwrap_or_default();
    format!(
        "{said}{why} Polybius tells you so here, where you asked, for you alone: no one sees it. Do what follows from it \
         with your tools, and tell the person you work for where things stand: nothing you write outside a tool call \
         reaches anyone. When there is nothing to do, send nothing, and answer only quiet."
    )
}

#[cfg(test)]
mod tests {
    use super::{Wake, give};
    use crate::ids::{c, m};

    /// What `note` tells is given (the tests keep it rather than give it: see `told_in_tests`): only told, into the
    /// agent's next input; woken for it, and when no session of the agent can start, into its next input all the same;
    /// either way kept for its `notices`. Never in a place gone, nor in one it does not work in.
    #[tokio::test]
    async fn what_the_agent_is_told_is_given_where_it_asked_and_nowhere_else() {
        let (state, data, users) = crate::agent_tools::tests::workspace("card-decided-given").await;
        let (ada, agent) = (&users[0], &users[3]);
        // (No other test's session of the agent takes it meanwhile.)
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let notices = async || {
            let logged = crate::told::logged(&state, agent.id, None, None, 10).await;
            logged.into_iter().map(|n| (n.place, n.kind, n.words)).collect::<Vec<_>>()
        };
        let told = |place, words: &str| (place, "told".to_owned(), words.to_owned());
        give(&state, agent, ada, (c(1), None), "Ada approved.".into(), Wake::No).await;
        assert_eq!(notices().await, [told((c(1), None), "Ada approved.")]);
        // Woken for it in a place gone, or in #design, which it does not work in: not told.
        give(&state, agent, ada, (c(9), None), "Gone.".into(), Wake::Yes).await;
        give(&state, agent, ada, (c(2), None), "Not there.".into(), Wake::Yes).await;
        assert_eq!(notices().await.len(), 1);
        // Woken for it where it works, in a thread, with no session that can start (no agent is set up for this
        // server): into its next input there.
        if crate::agents::configured().is_none() {
            give(&state, agent, ada, (c(3), Some(m(1))), "Ada denied.".into(), Wake::Yes).await;
            let given = notices().await;
            assert_eq!((given.len(), &given[1]), (2, &told((c(3), Some(m(1))), "Ada denied.")));
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_words_say_it_is_for_the_agent_alone_and_why_on_its_own_account() {
        assert!(super::words("Ada approved.", None).starts_with("Ada approved. Polybius tells you so here"));
        let own = super::words("Ada approved.", Some("It was set for someone no longer in the workspace."));
        assert!(own.starts_with("Ada approved. It was set for someone no longer in the workspace. Polybius tells you"));
    }
}
