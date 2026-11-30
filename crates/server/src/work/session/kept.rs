//! What the server keeps of each resident session a keeper holds (see `crate::keeper`), so that the server back from a
//! restart (an update's, or a crash's) takes it again where it was (see `super::adopt`): the keeper's socket, who asked
//! in it and whom it works for now, the messages it was given and not answered yet, its state as its events said, how
//! long it has lived, its copies and where each started, what its tools and approvals were made with, whether its work
//! is under way, and the subagents it runs. Written as it changes (so a crash finds it nearly as it was) and as the
//! server lets it go for a restart; gone when the session closes.
//!
//! Kept in the workspace's database (`agent_kept_sessions`, migration 39).

use std::path::PathBuf;

use polybius_protocol::{Id, LineAnchor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{db::Db, jobs::Place};

/// A message given to the session and not answered yet (see `super::Ask`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::work) enum KeptAsk {
    Request { message: Id, anchor: Option<LineAnchor> },
    Note,
    LastCall,
}

/// One of its copies (see `super::super::Copy`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::work) struct KeptCopy {
    pub channel: Id,
    pub path: PathBuf,
    pub name: String,
    pub main: String,
    pub base: String,
    pub writable: bool,
    pub asked_for: Option<Id>,
    pub askers: Vec<Id>,
    pub in_their_name: bool,
    /// The session's own copy (else the shared one, read only).
    pub own: bool,
}

/// A session a keeper holds, as kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::work) struct Record {
    /// The commit of the server that kept it (see `deploy::COMMIT`): a session taken back by another version renews
    /// itself once idle.
    pub version: Option<String>,
    /// Its keeper's socket.
    pub socket: PathBuf,
    /// Who asked in it, in order, and whom it works for now.
    pub people: Vec<Id>,
    pub now: Id,
    pub asks: Vec<KeptAsk>,
    pub taken: usize,
    /// What its task had of its state (see `super::Shared`): the messages sent in and not taken yet, whether a turn
    /// runs, whether its background tasks do.
    pub task_pending: u32,
    pub task_running: bool,
    pub task_background: bool,
    /// Its state as its events said (see `resident::State`).
    pub pending: u32,
    pub running: bool,
    pub background: bool,
    pub began: bool,
    pub warned: bool,
    pub finishing: bool,
    /// How long it had lived, in milliseconds.
    pub age_ms: u64,
    pub copies: Vec<KeptCopy>,
    pub speaks: bool,
    pub notices: bool,
    /// What its workspace tools were made with (none: it had none).
    pub tools: Option<KeptTools>,
    /// It had an approvals desk, from before agents worked unrestricted: always false now, written so that a Polybius
    /// rolled back to then takes the record back.
    #[serde(default)]
    pub desk: bool,
    /// Its work was under way (see `under_way`).
    pub under_way: bool,
    /// Its subagents, as the ledger had them (see `subagents::snapshot`).
    pub subagents: Value,
    /// It was to roll over (see `rollover`), and whether a fresh session then carries the work on at once: the server
    /// back from the restart rolls it over all the same.
    pub rolling: Option<bool>,
    /// Its harness runs under the supervisor that drains it as it rolls over (see `crate::drain`): where the drains'
    /// folders go, as its container shows it and on the server. (None for a session started without one.)
    #[serde(default)]
    pub supervised: Option<(PathBuf, PathBuf)>,
}

/// What a session's workspace tools were made with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::work) struct KeptTools {
    pub folders: crate::agent_tools::Folders,
    pub reads_server: bool,
    pub memory: bool,
    /// What runs its jobs (see `agent_jobs`), if anything does.
    pub jail: Option<crate::agent_jobs::Jail>,
}

/// Keeps (or keeps anew) the record of the agent `agent`'s session in `place`.
pub(in crate::work) async fn keep(db: &Db, agent: Id, place: Place, record: &Record) {
    let Ok(json) = serde_json::to_string(record) else { return };
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT OR REPLACE INTO agent_kept_sessions (agent_id, channel_id, thread_root, record, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (agent, place.0, place.1.unwrap_or(0), json.as_str(), crate::db::now()),
        )
        .await;
    if let Err(e) = kept {
        tracing::warn!("Could not keep agent {agent}'s session in channel {} for a restart: {e}", place.0);
    }
}

/// Writes the subagents of the agent `agent`'s session in `place` anew into its record, if it has one: what the ledger
/// has of them now (`subagents::snapshot`), each review counted for a task with it. The rest of the record as it was.
pub(in crate::work) async fn subagents(db: &Db, agent: Id, place: Place, subagents: Value) {
    let conn = db.conn().await;
    let thread = place.1.unwrap_or(0);
    let written = async {
        let mut rows = conn
            .query(
                "SELECT record FROM agent_kept_sessions WHERE agent_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
                (agent, place.0, thread),
            )
            .await?;
        let Some(row) = rows.next().await? else { return Ok(()) };
        let mut record: Value = serde_json::from_str(&row.get::<String>(0)?).unwrap_or(Value::Null);
        drop(rows);
        let Some(fields) = record.as_object_mut() else { return Ok(()) };
        fields.insert("subagents".into(), subagents);
        conn.execute(
            "UPDATE agent_kept_sessions SET record = ?4, updated_at = ?5 WHERE agent_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (agent, place.0, thread, record.to_string(), crate::db::now()),
        )
        .await?;
        Ok::<_, turso::Error>(())
    };
    if let Err(e) = written.await {
        tracing::warn!("Could not keep the subagents of agent {agent}'s session in channel {} for a restart: {e}", place.0);
    }
}

/// The agent `agent`'s session in `place` closed: nothing of it is to be taken back.
pub(in crate::work) async fn forget(db: &Db, agent: Id, place: Place) {
    let conn = db.conn().await;
    let gone = conn
        .execute(
            "DELETE FROM agent_kept_sessions WHERE agent_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (agent, place.0, place.1.unwrap_or(0)),
        )
        .await;
    if let Err(e) = gone {
        tracing::warn!("Could not forget agent {agent}'s session in channel {}: {e}", place.0);
    }
}

/// The agent `agent`'s sessions kept, taken (the records go: those taken back are kept anew).
pub(in crate::work) async fn take(db: &Db, agent: Id) -> Vec<(Place, Record)> {
    let conn = db.conn().await;
    let read = async {
        let mut found = Vec::new();
        let mut rows =
            conn.query("SELECT channel_id, thread_root, record FROM agent_kept_sessions WHERE agent_id = ?1", [agent]).await?;
        while let Some(row) = rows.next().await? {
            let thread: Id = row.get(1)?;
            let record: String = row.get(2)?;
            match serde_json::from_str::<Record>(&record) {
                Ok(record) => found.push(((row.get(0)?, (thread != 0).then_some(thread)), record)),
                Err(e) => tracing::warn!("A session kept for agent {agent} cannot be read ({e}): it is not taken back"),
            }
        }
        drop(rows);
        conn.execute("DELETE FROM agent_kept_sessions WHERE agent_id = ?1", [agent]).await?;
        Ok::<_, turso::Error>(found)
    };
    read.await.unwrap_or_else(|e| {
        tracing::warn!("Could not read agent {agent}'s kept sessions: {e}");
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_kept_session_is_taken_back_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("kept-sessions").await;
        let agent = users[3].id;
        let record = Record {
            version: Some("abc1234".into()),
            socket: "/run/s/keeper.sock".into(),
            people: vec![users[0].id, users[1].id],
            now: users[1].id,
            asks: vec![KeptAsk::Request { message: 12, anchor: None }, KeptAsk::Note],
            taken: 1,
            task_pending: 1,
            task_running: true,
            task_background: false,
            pending: 1,
            running: true,
            background: false,
            began: true,
            warned: false,
            finishing: false,
            age_ms: 60_000,
            copies: vec![KeptCopy {
                channel: 4,
                path: "/data/copies/x".into(),
                name: "x".into(),
                main: "dev".into(),
                base: "a".repeat(40),
                writable: true,
                asked_for: None,
                askers: vec![users[0].id],
                in_their_name: true,
                own: true,
            }],
            speaks: true,
            notices: true,
            tools: None,
            desk: false,
            under_way: true,
            subagents: Value::Array(Vec::new()),
            rolling: None,
            supervised: None,
        };
        keep(&state.db, agent, (5, Some(6)), &record).await;
        keep(&state.db, agent, (7, None), &record).await;
        forget(&state.db, agent, (7, None)).await;
        // Its subagents written anew alone (a review counted for a task), the rest as it was; none for a session not kept.
        let reviewed = serde_json::json!({ "uses": [], "finished": [{ "began": 5, "description": "Review", "reviewed": 9 }] });
        subagents(&state.db, agent, (5, Some(6)), reviewed.clone()).await;
        subagents(&state.db, agent, (8, None), reviewed.clone()).await;
        let taken = take(&state.db, agent).await;
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0, (5, Some(6)));
        assert_eq!(taken[0].1.subagents, reviewed);
        assert_eq!((taken[0].1.asks.clone(), taken[0].1.copies.clone()), (record.asks.clone(), record.copies.clone()));
        assert!(take(&state.db, agent).await.is_empty(), "taken once");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
