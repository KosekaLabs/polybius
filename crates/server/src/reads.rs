//! Read receipts: how far each party has read in each place (a conversation, or a thread in it), kept on the server so
//! that every member sees who has read what. A person's page says what it shows them (`POST /api/channels/{id}/reads`),
//! posting a message reads up to it, and an agent reads up to what it reads with its `read` tool (or what it is given
//! to read: a scheduled look's thread), never up to what it is only told of (a notice, see `notices`). A mark only
//! moves forward; each move is told to the conversation's members (`Event::Read`), who load the marks with the
//! conversation (`GET /api/channels/{id}/reads`).

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{Channel, Event, Id, MarkRead, ReadMark, User};

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{accessible_channel, audience},
    db::{Db, now},
    error::{ApiError, ApiResult},
};

/// `user_id` has read `channel` (the thread `thread_root` in it, if given) up to `message_id`: their mark moves there
/// if that is further than it was, and the conversation's members are told. Only a member of the conversation reads
/// it. Nothing fails for the caller: a mark that cannot be kept is only logged.
pub async fn mark(state: &AppState, user_id: Id, channel: &Channel, thread_root: Option<Id>, message_id: Id) {
    if !channel.members.contains(&user_id) {
        return;
    }
    match advance(&state.db, user_id, channel.id, thread_root, message_id, now()).await {
        Ok(Some(mark)) => state.live.send(audience(channel), Event::Read(mark)),
        Ok(None) => {}
        Err(e) => tracing::warn!("Could not keep how far party {user_id} read in channel {}: {e}", channel.id),
    }
}

/// `user` wrote the message `message_id` in a place: a person has read the place up to it. An agent only if it had
/// read everything before it there: its mark moves only as it reads (with its `read` tool), so a message that came
/// while it was writing stays new to it (see `notices`).
pub async fn wrote(state: &AppState, user: &User, channel: &Channel, thread_root: Option<Id>, message_id: Id) {
    if user.is_agent {
        let before = crate::chat::messages_before(&state.db, channel.id, thread_root, message_id, 1).await;
        let read = last_read(&state.db, user.id, channel.id, thread_root).await;
        let caught_up = match (before, read) {
            (Ok(before), Ok(read)) => before.last().is_none_or(|m| read.is_some_and(|(at, _)| at >= m.id)),
            _ => false,
        };
        if !caught_up {
            return;
        }
    }
    mark(state, user.id, channel, thread_root, message_id).await;
}

/// How far a party has read in a place, and when: the newest message it read there, if any.
pub async fn last_read(db: &Db, user_id: Id, channel_id: Id, thread_root: Option<Id>) -> ApiResult<Option<(Id, i64)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT message_id, read_at FROM reads WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (user_id, channel_id, thread_root.unwrap_or(0)),
        )
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some((row.get(0)?, row.get(1)?)),
        None => None,
    })
}

/// A party has read a place again at the time `at`, its mark where it was: what was edited there before is no longer
/// new to it (see `notices`). Nothing fails for the caller.
pub async fn reread(db: &Db, user_id: Id, channel_id: Id, thread_root: Option<Id>, at: i64) {
    let done = db
        .conn()
        .await
        .execute(
            "UPDATE reads SET read_at = ?4 WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ?3 AND read_at < ?4",
            (user_id, channel_id, thread_root.unwrap_or(0), at),
        )
        .await;
    if let Err(e) = done {
        tracing::warn!("Could not keep when party {user_id} read channel {channel_id} again: {e}");
    }
}

/// Moves a party's mark in a place to `message_id` if that is further; answers the mark as it is then, or none when
/// it did not move.
async fn advance(
    db: &Db,
    user_id: Id,
    channel_id: Id,
    thread_root: Option<Id>,
    message_id: Id,
    at: i64,
) -> ApiResult<Option<ReadMark>> {
    let root = thread_root.unwrap_or(0);
    // (The connection is held from the read to the write: no other mark moves in between.)
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT message_id FROM reads WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (user_id, channel_id, root),
        )
        .await?;
    let before: Option<Id> = match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    };
    drop(rows);
    if before.is_some_and(|before| before >= message_id) {
        return Ok(None);
    }
    conn.execute(
        "INSERT OR REPLACE INTO reads (user_id, channel_id, thread_root, message_id, read_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        (user_id, channel_id, root, message_id, at),
    )
    .await?;
    Ok(Some(ReadMark { user_id, channel_id, thread_root, message_id, at }))
}

/// Every mark in a conversation (outside threads, and in each thread) of the parties in it now, oldest first.
pub async fn marks(db: &Db, channel_id: Id) -> ApiResult<Vec<ReadMark>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.user_id, r.thread_root, r.message_id, r.read_at
             FROM reads r JOIN members m ON m.channel_id = r.channel_id AND m.user_id = r.user_id
             WHERE r.channel_id = ?1 ORDER BY r.read_at, r.user_id",
            [channel_id],
        )
        .await?;
    let mut marks = Vec::new();
    while let Some(row) = rows.next().await? {
        let root: Id = row.get(1)?;
        marks.push(ReadMark {
            user_id: row.get(0)?,
            channel_id,
            thread_root: (root != 0).then_some(root),
            message_id: row.get(2)?,
            at: row.get(3)?,
        });
    }
    Ok(marks)
}

/// Whether a message (in `channel`, in the thread `root` or outside threads) is in the place `channel_id` and
/// `thread_root`: a thread holds its first message and its replies.
fn in_place(message_id: Id, (channel, root): (Id, Option<Id>), channel_id: Id, thread_root: Option<Id>) -> bool {
    channel == channel_id
        && match thread_root {
            None => root.is_none(),
            Some(thread) => root == Some(thread) || (message_id == thread && root.is_none()),
        }
}

/// Where a message is: its conversation, and its thread (none outside threads).
async fn place_of(db: &Db, message_id: Id) -> ApiResult<Option<(Id, Option<Id>)>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT channel_id, thread_root FROM messages WHERE id = ?1", [message_id]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some((row.get(0)?, row.get(1)?)),
        None => None,
    })
}

/// `GET /api/channels/{id}/reads`: how far each of the conversation's parties has read, outside threads and in each.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<Vec<ReadMark>>> {
    accessible_channel(&state.db, id, &me).await?;
    Ok(Json(marks(&state.db, id).await?))
}

/// `POST /api/channels/{id}/reads`: the person has read the conversation (or a thread in it) up to a message there.
pub async fn read(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<MarkRead>,
) -> ApiResult<StatusCode> {
    let channel = accessible_channel(&state.db, id, &me).await?;
    let there =
        place_of(&state.db, form.message_id).await?.is_some_and(|place| in_place(form.message_id, place, id, form.thread_root));
    if !there {
        return Err(ApiError::NotFound("This message is not there.".into()));
    }
    mark(&state, me.id, &channel, form.thread_root, form.message_id).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use polybius_protocol::NewMessage;

    use super::*;

    /// A workspace of its own: Ada (the admin), Bo and Cy, and the agent; #general (Ada, Bo, the agent) with a
    /// message of Ada's, Bo's reply in its thread, and a message of Bo's; #design (Cy alone) with a message of Cy's.
    async fn workspace(name: &str) -> (AppState, std::path::PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-reads-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(data.clone()).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, is_admin, is_agent, created_at)
                 VALUES ('ada', 'Ada', '!', 1, 0, 0), ('bo', 'Bo', '!', 0, 0, 0), ('cy', 'Cy', '!', 0, 0, 0),
                        ('claude', 'Claude', '!', 0, 1, 0);
                 INSERT INTO channels (kind, name, created_by, created_at)
                 VALUES ('channel', 'general', 1, 0), ('channel', 'design', 3, 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES (1, 1, 0), (1, 2, 0), (1, 4, 0), (2, 3, 0);
                 INSERT INTO messages (channel_id, author_id, thread_root, body, created_at)
                 VALUES (1, 1, NULL, 'Lunch?', 0), (1, 2, 1, 'Yes.', 1000), (1, 2, NULL, 'Where?', 2000),
                        (2, 3, NULL, 'Mine.', 0);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    async fn post(state: &AppState, who: &User, mark: MarkRead) -> ApiResult<StatusCode> {
        read(State(state.clone()), CurrentUser(who.clone()), Path(1), Json(mark)).await
    }

    fn at(marks: &[ReadMark], user_id: Id, thread_root: Option<Id>) -> Option<Id> {
        marks.iter().find(|m| (m.user_id, m.thread_root) == (user_id, thread_root)).map(|m| m.message_id)
    }

    #[test]
    fn a_thread_holds_its_first_message_and_its_replies() {
        // Outside threads: the conversation's messages that are no reply.
        assert!(in_place(3, (1, None), 1, None));
        assert!(!in_place(2, (1, Some(1)), 1, None));
        assert!(!in_place(3, (2, None), 1, None));
        // A thread: its first message and its replies, nothing else.
        assert!(in_place(1, (1, None), 1, Some(1)));
        assert!(in_place(2, (1, Some(1)), 1, Some(1)));
        assert!(!in_place(3, (1, None), 1, Some(1)));
        assert!(!in_place(5, (1, Some(3)), 1, Some(1)));
    }

    #[tokio::test]
    async fn marks_only_move_forward_and_are_told_to_the_members() {
        let (state, data, users) = workspace("forward").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let mut heard = state.live.listen();
        let main = |message_id| MarkRead { thread_root: None, message_id };

        assert_eq!(post(&state, bo, main(3)).await.unwrap(), StatusCode::NO_CONTENT);
        let told = heard.drain();
        let [(Some(audience), Event::Read(mark))] = told.as_slice() else { panic!("{told:?}") };
        let mut audience = audience.clone();
        audience.sort_unstable();
        assert_eq!(audience, [1, 2, 4]);
        assert_eq!((mark.user_id, mark.channel_id, mark.thread_root, mark.message_id), (bo.id, 1, None, 3));

        // Back, or the same again: it stays, and nothing is told.
        post(&state, bo, main(1)).await.unwrap();
        post(&state, bo, main(3)).await.unwrap();
        assert!(heard.drain().is_empty());
        let kept = super::marks(&state.db, 1).await.unwrap();
        assert_eq!(at(&kept, bo.id, None), Some(3));

        // A thread has its own mark: its replies, and its first message.
        post(&state, bo, MarkRead { thread_root: Some(1), message_id: 2 }).await.unwrap();
        post(&state, ada, MarkRead { thread_root: Some(1), message_id: 1 }).await.unwrap();
        let kept = super::marks(&state.db, 1).await.unwrap();
        assert_eq!((at(&kept, bo.id, Some(1)), at(&kept, bo.id, None)), (Some(2), Some(3)));
        assert_eq!((at(&kept, ada.id, Some(1)), at(&kept, ada.id, None)), (Some(1), None));

        // Only where the message is.
        for wrong in [MarkRead { thread_root: Some(1), message_id: 3 }, main(2), main(4), main(99)] {
            assert!(matches!(post(&state, bo, wrong).await, Err(ApiError::NotFound(_))), "{wrong:?}");
        }

        // Only in a conversation one is in, and its marks are read only by its members.
        assert!(matches!(post(&state, cy, main(3)).await, Err(ApiError::NotFound(_))));
        let refused = list(State(state.clone()), CurrentUser(cy.clone()), Path(1)).await;
        assert!(matches!(refused, Err(ApiError::NotFound(_))));
        let Json(listed) = list(State(state.clone()), CurrentUser(ada.clone()), Path(1)).await.unwrap();
        assert_eq!(listed.len(), 3);

        // Someone who left no longer counts.
        state.db.conn().await.execute("DELETE FROM members WHERE channel_id = 1 AND user_id = 2", ()).await.unwrap();
        let kept = super::marks(&state.db, 1).await.unwrap();
        assert_eq!(kept.iter().map(|m| m.user_id).collect::<Vec<_>>(), [ada.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn posting_and_the_agent_reading_move_marks() {
        let (state, data, users) = workspace("posting").await;
        let (ada, claude) = (&users[0], &users[3]);
        // Posting reads up to one's message, in its thread.
        let form = NewMessage { body: "At noon.".into(), thread_root: Some(2), attachments: Vec::new(), anchor: None };
        let (reply, channel) = crate::chat::post_as(&state, 1, ada, form).await.unwrap();
        let kept = super::marks(&state.db, 1).await.unwrap();
        assert_eq!((at(&kept, ada.id, Some(1)), at(&kept, ada.id, None)), (Some(reply.id), None));

        // The agent, given a request, has read its place up to it.
        let asked = crate::chat::message_by_id(&state.db, 3).await.unwrap().unwrap();
        crate::agents::transcript_since(&state, claude.id, &channel, &asked, None, None).await.unwrap();
        let kept = super::marks(&state.db, 1).await.unwrap();
        assert_eq!((at(&kept, claude.id, None), at(&kept, claude.id, Some(1))), (Some(3), None));

        // Never where it is not a party.
        let design = crate::chat::channel_by_id(&state.db, 2).await.unwrap().unwrap();
        let theirs = crate::chat::message_by_id(&state.db, 4).await.unwrap().unwrap();
        crate::agents::transcript_since(&state, claude.id, &design, &theirs, None, None).await.unwrap();
        assert!(super::marks(&state.db, 2).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
