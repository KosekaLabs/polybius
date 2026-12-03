//! Commitments coming due: an agent that keeps a fact with a `due` time (see `remember`) is woken when that time comes,
//! once, where it wrote it (the conversation, its thread), for whom it was working then. So an agent waiting on
//! something it cannot be told of (an outcome it must look at, a promise to someone) asks to be woken, and is, rather
//! than waiting for its next scheduled wake-up. Polybius looks every minute, with no model asked: a turn starts only
//! when something came due.
//!
//! What came due is told once: Polybius keeps up to when it looked (`CHECKED`), and only a time passed since then wakes
//! the agent, so a restart does not tell again what was told, and what came due while it was down is told once it is
//! back. The first time it looks, nothing already due is told.

use std::time::Duration;

use polybius_protocol::{
    Id, Timestamp,
    memory::{Memory, MemoryKind, MemoryStatus},
};

use crate::AppState;

/// How often Polybius looks for what came due.
const TICK: Duration = Duration::from_secs(60);
/// The setting that keeps up to when it looked.
const CHECKED: &str = "due_checked_at";

/// Looks every minute for what came due in the workspace `state`, and wakes the agents keeping it.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            look(&state).await;
        }
    });
}

/// Wakes each agent for what came due since Polybius last looked.
async fn look(state: &AppState) {
    let now = crate::db::now();
    let since = crate::db::setting(&state.db, CHECKED).await.ok().flatten().and_then(|at| at.parse::<Timestamp>().ok());
    if let Err(e) = crate::db::set_setting(&state.db, CHECKED, Some(&now.to_string())).await {
        tracing::warn!("Could not note when Polybius last looked for what came due: {e}");
        return;
    }
    // (The first time, nothing already due is told: only what comes due from now on.)
    let Some(since) = since else { return };
    for agent in crate::agents::all(state).await {
        let own = crate::agents::state_for(state, agent.id).await;
        let Ok(memories) = crate::memory::of_agent(&own.db, agent.id).await else { continue };
        for memory in memories.iter().filter(|m| came_due(m, since, now)) {
            wake(state, &agent, memory).await;
        }
    }
}

/// Whether `memory` is a commitment that came due after `since`, up to `now`.
fn came_due(memory: &Memory, since: Timestamp, now: Timestamp) -> bool {
    memory.status == MemoryStatus::Active
        && memory.kind == MemoryKind::Fact
        && memory.due_at.is_some_and(|due| since < due && due <= now)
}

/// Wakes `agent` for `memory`, come due: where it wrote it, for whom it worked then (or whom it is about).
async fn wake(state: &AppState, agent: &polybius_protocol::User, memory: &Memory) {
    let Some(channel_id) = memory.source_channel else {
        tracing::info!("{}'s memory {} came due, but where it was written is not known", agent.username, memory.id);
        return;
    };
    let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, channel_id).await else { return };
    let Some(asker) = asker_of(state, memory).await else {
        tracing::info!("{}'s memory {} came due, but for whom is not known", agent.username, memory.id);
        return;
    };
    let said = words(memory);
    match crate::agent_tools::wake(state, agent, &asker, &channel, memory.source_thread, said, "note").await {
        Ok(how) => tracing::info!("{} is told its memory {} came due: {how}", agent.username, memory.id),
        Err(why) => tracing::warn!("{} could not be told its memory {} came due: {why}", agent.username, memory.id),
    }
}

/// For whom the agent is woken: whom it worked for when it wrote it, else whom it is about.
async fn asker_of(state: &AppState, memory: &Memory) -> Option<polybius_protocol::User> {
    let id: Id = memory.asked_by.or(memory.subject_id)?;
    crate::auth::user_by_id(&state.db, id).await.ok().flatten().filter(|u| !u.removed)
}

/// What the agent is told of `memory`, come due.
fn words(memory: &Memory) -> String {
    let due = memory.due_at.map(crate::db::utc).unwrap_or_default();
    let due = due.get(..16).unwrap_or(&due).replace('T', " ");
    let key = memory.key.as_deref().map(|k| format!(" (`{k}`)")).unwrap_or_default();
    format!(
        "A note from Polybius: something you keep came due at {due} UTC{key}: {}\n\nDo now what it asks, if it still \
         needs doing. Then keep it as it is now: `remember` it again under its key, with a later `due` or none, or \
         `forget` it. If nothing needs anyone, answer only the word quiet.",
        memory.text.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, u};

    fn fact(due: Option<Timestamp>) -> Memory {
        let mut memory: Memory = serde_json::from_value(serde_json::json!({
            "id": crate::ids::memory(7), "agent_id": u(3), "kind": "fact", "key": "release.check",
            "text": "Look at the release's build.",
            "audience": "member", "audience_id": u(1), "subject_id": null, "source_channel": c(9), "source_thread": null,
            "source_message": null, "asked_by": u(1), "written_by": u(3), "pinned": false, "status": "active",
            "revision": 1, "created_at": 0, "updated_at": 0,
        }))
        .unwrap();
        memory.due_at = due;
        memory
    }

    #[test]
    fn only_what_came_due_since_the_last_look_wakes() {
        assert!(came_due(&fact(Some(150)), 100, 200));
        assert!(came_due(&fact(Some(200)), 100, 200));
        // Told already, or not yet due, or no commitment.
        assert!(!came_due(&fact(Some(100)), 100, 200));
        assert!(!came_due(&fact(Some(201)), 100, 200));
        assert!(!came_due(&fact(None), 100, 200));
        let mut forgotten = fact(Some(150));
        forgotten.status = MemoryStatus::Forgotten;
        assert!(!came_due(&forgotten, 100, 200));
    }

    #[test]
    fn the_agent_is_told_what_came_due_and_what_to_do_with_it() {
        let said = words(&fact(Some(0)));
        let start = "A note from Polybius: something you keep came due at 1970-01-01 00:00 UTC (`release.check`)";
        assert!(said.starts_with(start), "{said}");
        assert!(said.contains("Look at the release's build."));
        assert!(said.contains("answer only the word quiet"));
    }
}
