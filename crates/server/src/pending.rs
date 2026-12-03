//! What is asked of the agent, kept from the moment it is accepted until its answer is posted, so a restart (an update,
//! say) loses none. At start-up, every request still kept is run again, oldest first, each in its place, where the
//! place's session goes on (`--resume`). A request a restart cut short is kept too, though its place heard where the
//! work stood: it runs again once the server is back.

use std::{
    future::Future,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
};

use polybius_protocol::{Id};

use crate::{
    AppState,
    db::{Db, RowIds},
    jobs::Place,
};

/// How long a request is kept to run again: one older than that (the server was down that long) is dropped.
const KEPT_FOR: i64 = 24 * 60 * 60 * 1000;

/// A request kept: its message, its place, who asked, the agent asked (each agent mentioned in a message has its own),
/// and when it was accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub message: Id,
    pub place: Place,
    pub asker: Id,
    /// The agent's account.
    pub agent: Id,
    pub at: i64,
}

/// When a request is accepted, in milliseconds: now, or just after the request accepted last when that is not earlier
/// (two in the same millisecond, or the clock set back), so the requests kept are in the order they were accepted in,
/// which a clock counting milliseconds alone cannot tell.
fn accepted_at() -> i64 {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = crate::db::now();
    let last = LAST.update(Ordering::SeqCst, Ordering::SeqCst, |last| now.max(last + 1));
    now.max(last + 1)
}

/// Keeps a request accepted: the agent `agent` works on (or answers) `message` in `place`, for `asker`.
pub async fn accept(db: &Db, message: Id, place: Place, asker: Id, agent: Id) {
    let at = accepted_at();
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT OR REPLACE INTO agent_pending (message_id, agent_id, channel_id, thread_root, asked_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            (message, agent, place.0, crate::db::key_of(place.1), asker, at),
        )
        .await;
    if let Err(e) = kept {
        tracing::error!("Could not keep the request of message {message} to the agent: {e}");
    }
}

/// Forgets the agent `agent`'s requests: their answers are posted (or they are dropped). Each is kept a day more as
/// answered, with its place and asker, through restarts (see `answered_lately`).
pub async fn answered(db: &Db, agent: Id, messages: &[Id]) {
    let now = crate::db::now();
    let conn = db.conn().await;
    for message in messages {
        let kept = conn
            .execute(
                "INSERT OR REPLACE INTO agent_answered (message_id, agent_id, channel_id, thread_root, asked_by, created_at,
                 answered_at)
                 SELECT message_id, agent_id, channel_id, thread_root, asked_by, created_at, ?3 FROM agent_pending
                 WHERE message_id = ?1 AND agent_id = ?2",
                (*message, agent, now),
            )
            .await;
        if let Err(e) = kept {
            tracing::error!("Could not keep the request of message {message} to the agent as answered: {e}");
        }
        let forgotten =
            conn.execute("DELETE FROM agent_pending WHERE message_id = ?1 AND agent_id = ?2", (*message, agent)).await;
        if let Err(e) = forgotten {
            tracing::error!("Could not forget the request of message {message} to the agent: {e}");
        }
    }
    if let Err(e) = conn.execute("DELETE FROM agent_answered WHERE answered_at < ?1", [now - ANSWERED_FOR]).await {
        tracing::warn!("Could not forget the requests answered more than a day ago: {e}");
    }
}

/// Forgets every request kept in a channel's places: the channel is archived or deleted, so none runs again there, and
/// none answered there lately may be named by a call any more (see `answered_lately`).
pub async fn forget_channel(db: &Db, channel_id: Id) {
    let conn = db.conn().await;
    for table in ["agent_pending", "agent_answered"] {
        if let Err(e) = conn.execute(&format!("DELETE FROM {table} WHERE channel_id = ?1"), [channel_id]).await {
            tracing::error!("Could not forget the requests to the agent in channel {channel_id}: {e}");
        }
    }
}

/// Forgets what was asked of the agent `agent` in a channel's places (it was taken out of the channel), open or
/// answered lately (no call of its may name one any more, see `answered_lately`); what was asked of the others there
/// stays.
pub async fn forget_channel_of(db: &Db, agent: Id, channel_id: Id) {
    let conn = db.conn().await;
    for table in ["agent_pending", "agent_answered"] {
        let sql = format!("DELETE FROM {table} WHERE channel_id = ?1 AND agent_id = ?2");
        if let Err(e) = conn.execute(&sql, (channel_id, agent)).await {
            tracing::error!("Could not forget the requests to agent {agent} in channel {channel_id}: {e}");
        }
    }
}

/// Every request kept, oldest first.
pub async fn all(db: &Db) -> Vec<Pending> {
    let conn = db.conn().await;
    let rows = conn
        .query(
            "SELECT message_id, channel_id, thread_root, asked_by, created_at, agent_id FROM agent_pending
             ORDER BY created_at, agent_id",
            (),
        )
        .await;
    read_rows(rows).await
}

/// The requests kept for the agent `agent`, whatever place, oldest first: those its one session has open.
pub async fn of_agent(db: &Db, agent: Id) -> Vec<Pending> {
    let conn = db.conn().await;
    let rows = conn
        .query(
            "SELECT message_id, channel_id, thread_root, asked_by, created_at, agent_id FROM agent_pending
             WHERE agent_id = ?1 ORDER BY created_at",
            [agent],
        )
        .await;
    read_rows(rows).await
}

/// The requests the agent `agent` was asked and answered in the last day (kept in the database, so a restart forgets
/// none), each with its place and asker, and when it was answered: a call may still be `for` one (see
/// `agent_tools::for_request`).
pub async fn answered_lately(db: &Db, agent: Id) -> Vec<(Pending, i64)> {
    let conn = db.conn().await;
    let rows = conn
        .query(
            "SELECT message_id, channel_id, thread_root, asked_by, created_at, agent_id, answered_at FROM agent_answered
             WHERE agent_id = ?1 AND answered_at >= ?2 ORDER BY answered_at, created_at",
            (agent, crate::db::now() - ANSWERED_FOR),
        )
        .await;
    let mut found = Vec::new();
    let Ok(mut rows) = rows.inspect_err(|e| tracing::error!("Could not read the requests the agent answered: {e}")) else {
        return found;
    };
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> Result<(Pending, i64), turso::Error> {
            let pending = Pending {
                message: row.id(0)?,
                place: (row.id(1)?, row.id_if_any(2)?),
                asker: row.id(3)?,
                agent: row.id(5)?,
                at: row.get(4)?,
            };
            Ok((pending, row.get(6)?))
        };
        match read() {
            Ok(answered) => found.push(answered),
            Err(e) => tracing::error!("A request the agent answered could not be read: {e}"),
        }
    }
    found
}

/// Whether the agent `agent`'s request of message `message` is open (kept, its answer not posted yet) or was answered in
/// the last day: the window in which what follows it up (a job or a watch set for it ending) still does, as its
/// follow-up (see `agent_jobs::tell`). Past it (or forgotten: its channel left, archived), no longer: a job set again on
/// each follow-up never keeps it going for ever. Not when it cannot be read.
pub async fn followed_up(db: &Db, agent: Id, message: Id) -> bool {
    let conn = db.conn().await;
    let rows = conn
        .query(
            "SELECT 1 FROM agent_pending WHERE message_id = ?1 AND agent_id = ?2
             UNION ALL
             SELECT 1 FROM agent_answered WHERE message_id = ?1 AND agent_id = ?2 AND answered_at >= ?3
             LIMIT 1",
            (message, agent, crate::db::now() - ANSWERED_FOR),
        )
        .await;
    match rows {
        Ok(mut rows) => match rows.next().await {
            Ok(found) => found.is_some(),
            Err(e) => {
                tracing::error!("Could not read whether the request of message {message} is still followed up: {e}");
                false
            }
        },
        Err(e) => {
            tracing::error!("Could not read whether the request of message {message} is still followed up: {e}");
            false
        }
    }
}

/// Makes the agent `agent`'s request of message `message`, answered, as if answered `by` milliseconds earlier (a test's
/// request answered hours ago).
#[cfg(test)]
pub async fn backdate(db: &Db, agent: Id, message: Id, by: i64) {
    let conn = db.conn().await;
    conn.execute(
        "UPDATE agent_answered SET answered_at = answered_at - ?3 WHERE message_id = ?1 AND agent_id = ?2",
        (message, agent, by),
    )
    .await
    .unwrap();
}

/// How long an answered request may still be named by a call (`for`): a day.
const ANSWERED_FOR: i64 = 24 * 3_600_000;

/// The requests in `rows` (as `all` and `of_agent` select them).
async fn read_rows(rows: Result<turso::Rows, turso::Error>) -> Vec<Pending> {
    let mut rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("Could not read the requests kept for the agent: {e}");
            return Vec::new();
        }
    };
    let mut kept = Vec::new();
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> Result<Pending, turso::Error> {
            Ok(Pending {
                message: row.id(0)?,
                place: (row.id(1)?, row.id_if_any(2)?),
                asker: row.id(3)?,
                agent: row.id(5)?,
                at: row.get(4)?,
            })
        };
        match read() {
            Ok(pending) => kept.push(pending),
            Err(e) => tracing::error!("A request kept for the agent could not be read: {e}"),
        }
    }
    kept
}

/// The requests a restart cut short (their places told where the work stood), to run again at once if the restart
/// does not happen after all.
static SET_ASIDE: LazyLock<Mutex<Vec<Id>>> = LazyLock::new(Default::default);

/// Sets requests aside: a restart cut them short, and they stay kept, to run again after it.
pub fn set_aside(messages: &[Id]) {
    SET_ASIDE.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(messages);
}

/// Runs again every request kept (at start-up), in the background.
pub fn resume(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move { run_again(&state, None, crate::agents::carry_again).await });
}

/// Runs again, in the background, the requests a restart set aside, when it did not happen after all.
pub fn resume_set_aside(state: &AppState) {
    let set_aside = std::mem::take(&mut *SET_ASIDE.lock().unwrap_or_else(PoisonError::into_inner));
    if set_aside.is_empty() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move { run_again(&state, Some(set_aside), crate::agents::carry_again).await });
}

/// Runs again the requests kept (only those of `only`, if given), with `carry`: oldest first, the places side by side,
/// each place's requests one after another, in order. One kept too long is dropped. Waits until all are carried.
async fn run_again<F, Fut>(state: &AppState, only: Option<Vec<Id>>, carry: F)
where
    F: Fn(AppState, Pending) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let now = crate::db::now();
    let mut places: Vec<(Place, Vec<Pending>)> = Vec::new();
    let mut dropped = Vec::new();
    for pending in all(&state.db).await {
        if only.as_ref().is_some_and(|only| !only.contains(&pending.message)) {
            continue;
        }
        // (A session taken back after the restart answers it: see `work::session::adopt_all`.)
        if crate::work::taken_back(pending.message) {
            continue;
        }
        if now - pending.at > KEPT_FOR {
            tracing::warn!("The request of message {} to the agent is too old to run again: it is dropped", pending.message);
            dropped.push(pending);
            continue;
        }
        match places.iter_mut().find(|(place, _)| *place == pending.place) {
            Some((_, list)) => list.push(pending),
            None => places.push((pending.place, vec![pending])),
        }
    }
    for pending in dropped {
        answered(&state.db, pending.agent, &[pending.message]).await;
    }
    if !places.is_empty() {
        let count: usize = places.iter().map(|(_, list)| list.len()).sum();
        tracing::info!("Running again {count} request(s) to the agent that a restart cut short");
    }
    let mut running = Vec::new();
    for (_, list) in places {
        let (state, carry) = (state.clone(), carry.clone());
        running.push(tokio::spawn(async move {
            for pending in list {
                carry(state.clone(), pending).await;
            }
        }));
    }
    for place in running {
        let _ = place.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, m, u};


    #[test]
    fn requests_are_stamped_in_the_order_they_are_accepted() {
        // (Many in the same millisecond: each still comes after the one before.)
        let stamps: Vec<i64> = (0..1_000).map(|_| accepted_at()).collect();
        assert!(stamps.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(stamps[0] >= crate::db::now() - 60_000);
    }

    #[tokio::test]
    async fn requests_are_kept_until_answered_and_run_again_in_order() {
        let data = std::env::temp_dir().join(format!("polybius-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{ada}', 'ada', 'Ada', 'head', 0, 0), ('{bo}', 'bo', 'Bo', 'member', 0, 0);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{general}', 'channel', 'general', '{ada}', 0);",
                ada = u(1),
                bo = u(2),
                general = c(1)
            ))
            .await
            .unwrap();
        crate::accounts::take_in(&state).await.unwrap();
        // Three requests in a thread and one in a direct conversation, accepted in this order (kept so even within one
        // millisecond).
        let (thread, direct) = ((c(1), Some(m(10))), (c(2), None));
        accept(&state.db, m(11), thread, u(1), u(9)).await;
        accept(&state.db, m(20), direct, u(2), u(9)).await;
        accept(&state.db, m(12), thread, u(2), u(9)).await;
        accept(&state.db, m(13), thread, u(1), u(9)).await;
        // One kept since long ago.
        accept(&state.db, m(5), thread, u(1), u(9)).await;
        state.db.conn().await.execute("UPDATE agent_pending SET created_at = 0 WHERE message_id = ?1", [m(5)]).await.unwrap();
        let order: Vec<Id> = all(&state.db).await.iter().map(|p| p.message).collect();
        assert_eq!(order[0], m(5));
        assert_eq!(all(&state.db).await.iter().find(|p| p.message == m(20)).unwrap().place, direct);

        // One is answered: it is forgotten.
        answered(&state.db, u(9), &[m(12)]).await;
        let carried = std::sync::Arc::new(Mutex::new(Vec::new()));
        let record = {
            let carried = carried.clone();
            move |_: AppState, pending: Pending| {
                let carried = carried.clone();
                async move {
                    // (Slow, so the places' requests would mix if they were not carried in order.)
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    carried.lock().unwrap().push(pending.message);
                }
            }
        };
        run_again(&state, None, record.clone()).await;
        let seen = carried.lock().unwrap().clone();
        assert_eq!(seen.len(), 3, "{seen:?}");
        let in_thread: Vec<Id> = seen.iter().copied().filter(|message| *message != m(20)).collect();
        assert_eq!(in_thread, [m(11), m(13)], "each place's requests in order");
        // The one too old is dropped; the others stay kept until their answers are posted.
        let left: Vec<Id> = all(&state.db).await.iter().map(|p| p.message).collect();
        assert_eq!(left, [m(11), m(20), m(13)]);

        // A restart that did not happen runs again only what it set aside.
        carried.lock().unwrap().clear();
        run_again(&state, Some(vec![m(13)]), record).await;
        assert_eq!(*carried.lock().unwrap(), [m(13)]);

        // A message asking two agents is kept for each, and each answer forgets only its own.
        accept(&state.db, m(30), thread, u(1), u(9)).await;
        accept(&state.db, m(30), thread, u(1), u(8)).await;
        let asked: Vec<Id> = all(&state.db).await.iter().filter(|p| p.message == m(30)).map(|p| p.agent).collect();
        assert_eq!(asked, [u(9), u(8)], "in the order they were accepted");
        answered(&state.db, u(9), &[m(30)]).await;
        let asked: Vec<Id> = all(&state.db).await.iter().filter(|p| p.message == m(30)).map(|p| p.agent).collect();
        assert_eq!(asked, [u(8)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
