//! What the agents' requests to their models take, counted for the heads: every request of every agent's harness, its
//! own or a subagent's (see `harness::Spent`), in tokens, by day (UTC) and by place (a conversation, or a thread in
//! it). Each turn reads the agent's whole context again (most of it from the model's cache), so what a long session
//! takes grows with it: the counts show which agent, where, and how much its subagents take, for the heads to set each
//! agent's context window (see `context`), its wake-ups and its subagents' cap, and for the agent to see its own (its
//! `session` tool). A message a harness tells in several events (Claude Code: one per content block, each with the
//! message's usage) counts once.
//!
//! Kept in the workspace's database (`agent_usage`, migration 37), a row per agent, day and place, added to as the
//! requests come.

use std::{
    collections::{HashMap, VecDeque},
    sync::{LazyLock, Mutex, PoisonError},
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentUsage, OldId, UsageDay, UsagePlace};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, now},
    error::ApiResult,
    harness::Spent,
    jobs::Place,
};

/// How many days the counts shown go back.
pub const DAYS: i64 = 7;
/// How many places they name, the most taken first.
const PLACES: usize = 8;
/// How many of the latest messages each place remembers, so one told in several events counts once.
const REMEMBERED: usize = 64;

/// The latest messages counted in each place, by agent and place.
type Seen = HashMap<(OldId, Place), VecDeque<String>>;
static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);

/// Whether the message `message` of the agent `agent` in `place` is counted already (and remembers it if not).
fn seen_already(agent: OldId, place: Place, message: &str) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let latest = seen.entry((agent, place)).or_default();
    if latest.iter().any(|m| m == message) {
        return true;
    }
    latest.push_back(message.to_owned());
    if latest.len() > REMEMBERED {
        latest.pop_front();
    }
    false
}

/// The day of `at` (milliseconds since 1970), in days since 1970 (UTC).
fn day_of(at: i64) -> i64 {
    at.div_euclid(86_400_000)
}

/// Counts one request of the agent `agent` in `place` (see the module's notes).
pub async fn spent(db: &Db, agent: OldId, place: Place, spent: &Spent) {
    if let Some(message) = &spent.message
        && seen_already(agent, place, message)
    {
        return;
    }
    let tokens = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let all = spent.input.saturating_add(spent.cache_read).saturating_add(spent.cache_write).saturating_add(spent.output);
    let (subagent_requests, subagent_tokens) = if spent.subagent { (1, tokens(all)) } else { (0, 0) };
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT INTO agent_usage (agent_id, day, channel_id, thread_root, requests, input_tokens, cache_read_tokens,
                 cache_write_tokens, output_tokens, subagent_requests, subagent_tokens)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (agent_id, day, channel_id, thread_root) DO UPDATE SET requests = requests + 1,
                 input_tokens = input_tokens + excluded.input_tokens,
                 cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
                 cache_write_tokens = cache_write_tokens + excluded.cache_write_tokens,
                 output_tokens = output_tokens + excluded.output_tokens,
                 subagent_requests = subagent_requests + excluded.subagent_requests,
                 subagent_tokens = subagent_tokens + excluded.subagent_tokens",
            vec![
                turso::Value::from(agent),
                day_of(now()).into(),
                place.0.into(),
                crate::db::key_of(place.1),
                tokens(spent.input).into(),
                tokens(spent.cache_read).into(),
                tokens(spent.cache_write).into(),
                tokens(spent.output).into(),
                turso::Value::from(subagent_requests),
                subagent_tokens.into(),
            ],
        )
        .await;
    if let Err(e) = kept {
        tracing::warn!("What agent {agent}'s request took could not be counted: {e}");
    }
}

/// A row of counts, as summed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    requests: u64,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    subagent_requests: u64,
    subagent_tokens: u64,
}

impl Counts {
    fn of(row: &turso::Row, from: usize) -> Result<Self, turso::Error> {
        let n = |i: usize| -> Result<u64, turso::Error> { Ok(u64::try_from(row.get::<i64>(from + i)?).unwrap_or(0)) };
        Ok(Counts {
            requests: n(0)?,
            input: n(1)?,
            cache_read: n(2)?,
            cache_write: n(3)?,
            output: n(4)?,
            subagent_requests: n(5)?,
            subagent_tokens: n(6)?,
        })
    }

    /// Every token read: anew, from the cache, and into it.
    fn read(&self) -> u64 {
        self.input.saturating_add(self.cache_read).saturating_add(self.cache_write)
    }
}

const SUMS: &str = "SUM(requests), SUM(input_tokens), SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(output_tokens),
     SUM(subagent_requests), SUM(subagent_tokens)";

/// What the agent `agent`'s requests took in the last `DAYS` days (today included): each day's, and the places that
/// took the most, each named for `agent` (see `agent_tools::place_name`).
pub async fn of_agent(state: &AppState, agent: OldId) -> ApiResult<AgentUsage> {
    let since = day_of(now()) - (DAYS - 1);
    let (days, places) = {
        let conn = state.db.conn().await;
        let mut days = Vec::new();
        let mut rows = conn
            .query(
                &format!("SELECT day, {SUMS} FROM agent_usage WHERE agent_id = ?1 AND day >= ?2 GROUP BY day ORDER BY day"),
                (agent, since),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            days.push((row.get::<i64>(0)?, Counts::of(&row, 1)?));
        }
        drop(rows);
        let mut places = Vec::new();
        let mut rows = conn
            .query(
                &format!(
                    "SELECT channel_id, thread_root, {SUMS} FROM agent_usage WHERE agent_id = ?1 AND day >= ?2
                     GROUP BY channel_id, thread_root"
                ),
                (agent, since),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            places.push((row.get::<OldId>(0)?, row.id_if_any(1)?, Counts::of(&row, 2)?));
        }
        (days, places)
    };
    let day = |(day, counts): (i64, Counts)| UsageDay {
        day: crate::db::utc(day * 86_400_000).chars().take(10).collect(),
        requests: counts.requests,
        read: counts.read(),
        cache_read: counts.cache_read,
        written: counts.output,
        subagent_requests: counts.subagent_requests,
        subagent_tokens: counts.subagent_tokens,
    };
    let mut places = places;
    places.sort_by_key(|(_, _, counts)| std::cmp::Reverse(counts.read().saturating_add(counts.output)));
    let mut named = Vec::new();
    for (channel_id, thread, counts) in places.into_iter().take(PLACES) {
        let place = match crate::chat::channel_by_id(&state.db, channel_id).await? {
            Some(channel) => crate::agent_tools::place_name(state, &channel, agent).await.unwrap_or(format!("#{channel_id}")),
            None => polybius_protocol::words::phrase("a conversation since deleted").to_owned(),
        };
        named.push(UsagePlace {
            place,
            channel_id,
            thread_root: thread,
            requests: counts.requests,
            read: counts.read(),
            written: counts.output,
            subagent_tokens: counts.subagent_tokens,
        });
    }
    Ok(AgentUsage { days: days.into_iter().map(day).collect(), places: named })
}

/// `GET /api/agents/{id}/usage`: what an agent's requests took in the last days (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<AgentUsage>> {
    crate::access::require_role(&me, polybius_protocol::access::Act::ManageAgent)?;
    let agent = crate::agents::agent_by_id(&state, id).await?;
    Ok(Json(of_agent(&state, agent.id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_request_counts_once_by_day_and_place() {
        let (state, data, users) = crate::agent_tools::tests::workspace("usage").await;
        let agent = users[3].id;
        let (direct, _) = crate::chat::direct_between(&state, agent, users[0].id).await.unwrap();
        let here = (direct.id, None);
        let nine = crate::ids::m(9);
        let one =
            Spent { message: Some("m1".into()), input: 4, cache_read: 1000, cache_write: 96, output: 80, subagent: false };
        // Told in two events (two content blocks), it counts once.
        spent(&state.db, agent, here, &one).await;
        spent(&state.db, agent, here, &one).await;
        let theirs = Spent { message: Some("m2".into()), input: 10, output: 5, subagent: true, ..Default::default() };
        spent(&state.db, agent, here, &theirs).await;
        // Another place, its own row.
        spent(&state.db, agent, (direct.id, Some(nine)), &Spent { input: 1, ..Default::default() }).await;
        let used = of_agent(&state, agent).await.unwrap();
        assert_eq!(used.days.len(), 1);
        let today = &used.days[0];
        assert_eq!((today.requests, today.read, today.cache_read, today.written), (3, 1111, 1000, 85));
        assert_eq!((today.subagent_requests, today.subagent_tokens), (1, 15));
        assert_eq!(used.places.len(), 2);
        assert_eq!((used.places[0].place.as_str(), used.places[0].requests, used.places[0].read), ("@ada", 2, 1110));
        assert_eq!(used.places[1].thread_root, Some(nine));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
