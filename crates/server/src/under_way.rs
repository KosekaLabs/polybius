//! The agents' work under way, kept as it goes, so that whatever stops the server (an update's restart, a crash, a
//! reboot, a power cut) each piece of work picks up where it was. A row per agent and place (a conversation, or a thread
//! in it) while its work there is under way: for whom, since when, and the subagents it runs (what each was started
//! for, and whether in the background), kept as they start and end. It goes when the work ends as usual: answered and
//! idle, stopped by a head, or at its session's limit. What a restart cut short, or what the server never saw end, is
//! still there when it starts again: each agent then carries on in each such place, in that conversation's session, told
//! which subagents were cut off (see `wakeups::after_restart`).
//!
//! Kept in the workspace's database (`agent_under_way`, migration 38).

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};

use crate::{db::Db, jobs::Place};

/// A subagent the work runs: what it was started for, and whether it runs in the background.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagent {
    pub description: String,
    pub background: bool,
}

/// Work found under way as the server starts: where, for whom, since when, and the subagents it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnderWay {
    pub place: Place,
    pub asker: Id,
    pub since: i64,
    pub subagents: Vec<Subagent>,
}

/// The agent `agent`'s work in `place` is under way, for `asker` (whom it works for now): kept until it ends. Its
/// subagents, if kept already, stay.
pub async fn begin(db: &Db, agent: Id, place: Place, asker: Id) {
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT INTO agent_under_way (agent_id, channel_id, thread_root, asker_id, since, subagents)
             VALUES (?1, ?2, ?3, ?4, ?5, '[]')
             ON CONFLICT (agent_id, channel_id, thread_root) DO UPDATE SET asker_id = excluded.asker_id",
            (agent, place.0, place.1.unwrap_or(0), asker, crate::db::now()),
        )
        .await;
    if let Err(e) = kept {
        tracing::warn!("Could not keep that agent {agent}'s work in channel {} is under way: {e}", place.0);
    }
}

/// The subagents the agent `agent`'s work in `place` runs now (as the subagents' ledger has them, see `subagents`).
pub async fn subagents(db: &Db, agent: Id, place: Place, running: &[Subagent]) {
    let json = serde_json::to_string(running).unwrap_or_else(|_| "[]".to_owned());
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "UPDATE agent_under_way SET subagents = ?4 WHERE agent_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (agent, place.0, place.1.unwrap_or(0), json.as_str()),
        )
        .await;
    if let Err(e) = kept {
        tracing::warn!("Could not keep the subagents of agent {agent}'s work in channel {}: {e}", place.0);
    }
}

/// The agent `agent`'s work in `place` ended as usual: nothing of it is to be carried on.
pub async fn end(db: &Db, agent: Id, place: Place) {
    let conn = db.conn().await;
    let gone = conn
        .execute(
            "DELETE FROM agent_under_way WHERE agent_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (agent, place.0, place.1.unwrap_or(0)),
        )
        .await;
    if let Err(e) = gone {
        tracing::warn!("Could not note that agent {agent}'s work in channel {} ended: {e}", place.0);
    }
}

/// The agent `agent`'s work found under way, taken (the rows go), but in the places `except` takes (its sessions taken
/// back after the restart, whose work goes on): what a restart, a crash or anything else that stopped the server cut
/// short, oldest first.
pub async fn take(db: &Db, agent: Id, except: impl Fn(Place) -> bool) -> Vec<UnderWay> {
    let conn = db.conn().await;
    let read = async {
        let mut found = Vec::new();
        let mut rows = conn
            .query(
                "SELECT channel_id, thread_root, asker_id, since, subagents FROM agent_under_way WHERE agent_id = ?1
                 ORDER BY since",
                [agent],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let thread: Id = row.get(1)?;
            let place: Place = (row.get(0)?, (thread != 0).then_some(thread));
            if except(place) {
                continue;
            }
            let subagents: String = row.get(4)?;
            found.push(UnderWay {
                place,
                asker: row.get(2)?,
                since: row.get(3)?,
                subagents: serde_json::from_str(&subagents).unwrap_or_default(),
            });
        }
        drop(rows);
        for taken in &found {
            conn.execute(
                "DELETE FROM agent_under_way WHERE agent_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
                (agent, taken.place.0, taken.place.1.unwrap_or(0)),
            )
            .await?;
        }
        Ok::<_, turso::Error>(found)
    };
    read.await.unwrap_or_else(|e| {
        tracing::warn!("Could not read what agent {agent} had under way: {e}");
        Vec::new()
    })
}

/// A piece of work kept under way while it lives (see `begin`): ended when it is done (`done`), or when dropped, unless
/// kept (`keep`: a restart cut it short, and it carries on once the server is back).
pub struct Guard {
    db: Db,
    agent: Id,
    place: Place,
    open: bool,
}

impl Guard {
    /// Keeps the agent `agent`'s work in `place`, for `asker`, under way.
    pub async fn begin(db: &Db, agent: Id, place: Place, asker: Id) -> Self {
        begin(db, agent, place, asker).await;
        Self { db: db.clone(), agent, place, open: true }
    }

    /// It ended as usual.
    pub async fn done(mut self) {
        self.open = false;
        end(&self.db, self.agent, self.place).await;
    }

    /// A restart cut it short: it stays under way, to be carried on.
    pub fn keep(mut self) {
        self.open = false;
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.open
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (db, agent, place) = (self.db.clone(), self.agent, self.place);
            runtime.spawn(async move { end(&db, agent, place).await });
        }
    }
}

/// The subagents at work in `place` now, as the subagents' ledger has them.
pub fn running_in(place: Place) -> Vec<Subagent> {
    crate::subagents::in_place(place)
        .into_iter()
        .map(|(description, background)| Subagent { description, background })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn work_under_way_is_kept_until_it_ends_and_taken_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("under-way").await;
        let (ada, bo, agent) = (users[0].id, users[1].id, users[3].id);
        let (here, there) = ((5, None), (6, Some(60)));
        begin(&state.db, agent, here, ada).await;
        begin(&state.db, agent, there, ada).await;
        let running = [Subagent { description: "Run the tests".into(), background: true }];
        subagents(&state.db, agent, there, &running).await;
        // Whom it works for changes; its subagents stay.
        begin(&state.db, agent, there, bo).await;
        // One ended as usual.
        end(&state.db, agent, here).await;
        // (Not where its session was taken back after the restart: its work goes on.)
        begin(&state.db, agent, (8, None), ada).await;
        let found = take(&state.db, agent, |place| place == (8, None)).await;
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].place, found[0].asker, found[0].subagents.as_slice()), (there, bo, &running[..]));
        assert!(take(&state.db, agent, |_| true).await.is_empty(), "taken once, and kept where the work goes on");
        assert_eq!(take(&state.db, agent, |_| false).await.len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
