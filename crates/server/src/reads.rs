//! Read receipts: how far each party has read in each place (a conversation, or a thread in it), kept on the server so
//! that every member sees who has read what. A person's page says what it shows them (`POST /api/channels/{id}/reads`),
//! posting a message reads up to it, and an agent reads up to what it reads with its `read` tool (or what it is given
//! to read: a scheduled wake-up's thread), never up to what it is only told of (a notice, see `notices`). A mark only
//! moves forward; each move is told to the conversation's members (`Event::Read`), who load the marks with the
//! conversation (`GET /api/channels/{id}/reads`).
//!
//! The same marks say what is unread for a person, so it is theirs and not a device's: a conversation is unread while
//! something that is not their own doing came there past their mark, outside threads or in one of their threads (in a
//! direct conversation, one they started, read in or are mentioned in: `ReadState`, with the workspace and from
//! `GET /api/reads`): someone else's message, a notice of Polybius's, or a change someone else made, even one
//! told as from them (the agent's commits in their name), by the rule of `Message::is_own`. A change they made
//! themselves (a push from their own git, a merge) is theirs, whoever's commits it brought. The reader is among the members told of each move, on every connection they have open, so what
//! they read on one device stops being unread on the others at once.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{
    Channel, Event, Id, MarkRead, MessageAt, Place, PlaceState, ReadMark, ReadState, User, follows_thread, mentions,
    shows,
};

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{accessible_channel, audience},
    db::{Db, RowIds, key_of, now},
    error::{ApiError, ApiResult},
};

/// `user_id` has read `channel` (the thread `thread_root` in it, if given) up to `message`: their mark moves there if
/// that is further than it was (later in the order messages were posted in: see `MessageAt`), and the conversation's
/// members are told. Only a member of the conversation reads it. Nothing fails for the caller: a mark that cannot be
/// kept is only logged.
pub async fn mark(state: &AppState, user_id: Id, channel: &Channel, thread_root: Option<Id>, message: MessageAt) {
    mark_at(state, user_id, channel, thread_root, message, now()).await;
}

/// `mark`, saying the party read the place at the time `at`.
async fn mark_at(state: &AppState, user_id: Id, channel: &Channel, thread_root: Option<Id>, message: MessageAt, at: i64) {
    if !channel.members.contains(&user_id) {
        return;
    }
    match advance(&state.db, user_id, channel.id, thread_root, message, at).await {
        Ok(Some(mark)) => state.live.send(audience(channel), Event::Read(mark)),
        Ok(None) => {}
        Err(e) => tracing::warn!("Could not keep how far party {user_id} read in channel {}: {e}", channel.id),
    }
}

/// `user` wrote the message `message` in a place: a person has read the place up to it. An agent only if it had read
/// everything before it there: its mark moves only as it reads (with its `read` tool), so a message that came while
/// it was writing stays new to it (see `notices`). And its mark moves past what it wrote, but when it last read there
/// stays as it was: a message edited since then is still one it has not read as it is now.
pub async fn wrote(state: &AppState, user: &User, channel: &Channel, thread_root: Option<Id>, message: MessageAt) {
    if user.is_agent {
        let before = crate::chat::messages_before(&state.db, channel.id, thread_root, message.at, 1).await;
        let read = last_read(&state.db, user.id, channel.id, thread_root).await;
        let caught_up = match (before, &read) {
            (Ok(before), Ok(read)) => before.last().is_none_or(|m| read.is_some_and(|(upto, _)| upto.at >= m.created_at)),
            _ => false,
        };
        if !caught_up {
            return;
        }
        let read_at = read.ok().flatten().map_or_else(now, |(_, at)| at);
        mark_at(state, user.id, channel, thread_root, message, read_at).await;
        return;
    }
    mark(state, user.id, channel, thread_root, message).await;
}

/// How far a party has read in a place, and when: the newest message it read there, if any.
pub async fn last_read(db: &Db, user_id: Id, channel_id: Id, thread_root: Option<Id>) -> ApiResult<Option<(MessageAt, i64)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT message_id, upto_at, read_at FROM reads WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (user_id, channel_id, key_of(thread_root)),
        )
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some((MessageAt { id: row.id(0)?, at: row.get(1)? }, row.get(2)?)),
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
            (user_id, channel_id, key_of(thread_root), at),
        )
        .await;
    if let Err(e) = done {
        tracing::warn!("Could not keep when party {user_id} read channel {channel_id} again: {e}");
    }
}

/// Moves a party's mark in a place to `message` if that is further; answers the mark as it is then, or none when it
/// did not move.
pub(crate) async fn advance(
    db: &Db,
    user_id: Id,
    channel_id: Id,
    thread_root: Option<Id>,
    message: MessageAt,
    at: i64,
) -> ApiResult<Option<ReadMark>> {
    let root = key_of(thread_root);
    // (The connection is held from the read to the write: no other mark moves in between.)
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT upto_at FROM reads WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
            (user_id, channel_id, root.clone()),
        )
        .await?;
    let before: Option<i64> = match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    };
    drop(rows);
    if before.is_some_and(|before| before >= message.at) {
        return Ok(None);
    }
    conn.execute(
        "INSERT OR REPLACE INTO reads (user_id, channel_id, thread_root, message_id, upto_at, read_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (user_id, channel_id, root, message.id, message.at, at),
    )
    .await?;
    Ok(Some(ReadMark { user_id, channel_id, thread_root, message, at }))
}

/// Every mark in a conversation (outside threads, and in each thread) of the parties in it now, oldest first.
pub async fn marks(db: &Db, channel_id: Id) -> ApiResult<Vec<ReadMark>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.user_id, r.thread_root, r.message_id, r.upto_at, r.read_at
             FROM reads r JOIN members m ON m.channel_id = r.channel_id AND m.user_id = r.user_id
             WHERE r.channel_id = ?1 ORDER BY r.read_at, r.user_id",
            [channel_id],
        )
        .await?;
    let mut marks = Vec::new();
    while let Some(row) = rows.next().await? {
        marks.push(ReadMark {
            user_id: row.id(0)?,
            channel_id,
            thread_root: row.id_if_any(1)?,
            message: MessageAt { id: row.id(2)?, at: row.get(3)? },
            at: row.get(4)?,
        });
    }
    Ok(marks)
}

/// What makes a message `m` new to the member `mb`, whose mark in the message's place is `r`: it is past their mark
/// there, or with no mark, it came since they joined; and it is not their own doing (`Message::is_own`: someone else
/// wrote it, or made the change it records, or an agent wrote it in their name, or it is a notice of Polybius's). The
/// one rule, in every place.
const NEW_TO_THEM: &str = "m.created_at > COALESCE(r.upto_at, 0) AND (r.message_id IS NOT NULL OR m.created_at >= mb.joined_at)
     AND (json_extract(CASE WHEN json_valid(m.push) THEN m.push END, '$.by') IS 'polybius' OR m.via_agent IS NOT NULL OR COALESCE(
          json_extract(CASE WHEN json_valid(m.push) THEN m.push END, '$.made_by'), m.author_id) <> mb.user_id)";

/// Where a person stands in the place `place`: their mark there (`read`) and the newest message new to them.
fn stand((channel_id, thread_root): Place, read: Option<MessageAt>, newest: Option<MessageAt>) -> PlaceState {
    PlaceState { channel_id, thread_root, read, newest }
}

/// Where `user_id` stands in each of their places (an archived channel's aside): each conversation they are in
/// outside threads, and each thread there where they have a mark or something new. What is new to them in a place is
/// said by `NEW_TO_THEM`, the same in every place; which places are theirs is all that differs: everyone in a
/// conversation follows it outside threads, a thread is a person's by `follows_thread`, and in a thread not theirs
/// only a reply that mentions them is new to them (`mentions`). By conversation, then outside threads first.
async fn standing(conn: &turso::Connection, user_id: Id) -> ApiResult<Vec<PlaceState>> {
    // Their conversations, and their marks there, place by place (outside threads: '').
    let mut rows = conn
        .query(
            "SELECT mb.channel_id, r.thread_root, r.message_id, r.upto_at
             FROM members mb
             JOIN channels c ON c.id = mb.channel_id
             LEFT JOIN reads r ON r.user_id = mb.user_id AND r.channel_id = mb.channel_id
             WHERE mb.user_id = ?1 AND c.archived_at IS NULL
             ORDER BY mb.channel_id, r.thread_root",
            [user_id],
        )
        .await?;
    let mut stands: Vec<PlaceState> = Vec::new();
    while let Some(row) = rows.next().await? {
        let channel_id: Id = row.id(0)?;
        if stands.last().is_none_or(|last| last.channel_id != channel_id) {
            stands.push(stand((channel_id, None), None, None));
        }
        let read = match row.id_if_any(2)? {
            Some(id) => Some(MessageAt { id, at: row.get(3)? }),
            None => None,
        };
        match row.get::<Option<String>>(1)? {
            Some(root) if root.is_empty() => {
                if let Some(outside) = stands.last_mut() {
                    outside.read = read;
                }
            }
            Some(_) => stands.push(stand((channel_id, row.id_if_any(1)?), read, None)),
            None => {}
        }
    }
    drop(rows);
    // What may be new to them, place by place: the place, their mark there (the message, and its place in the order),
    // what says whether a thread is theirs (it is in a direct conversation; they began it), when the newest message
    // new to them was posted, and the newest whose text may mention them (their handle after an `@`: looked at below).
    // Outside threads, through the index, by conversation; in threads, by thread. (No two messages were posted at the
    // same moment: the newest's moment names it, see `MessageAt`.)
    let outside = format!(
        "SELECT mb.channel_id, '', r.message_id, r.upto_at, 0, 0,
                (SELECT MAX(m.created_at) FROM messages m
                 WHERE m.channel_id = mb.channel_id AND m.thread_root IS NULL AND {NEW_TO_THEM}),
                NULL
         FROM members mb
         JOIN channels c ON c.id = mb.channel_id
         LEFT JOIN reads r ON r.user_id = mb.user_id AND r.channel_id = mb.channel_id AND r.thread_root = ''
         WHERE mb.user_id = ?1 AND c.archived_at IS NULL
         ORDER BY mb.channel_id"
    );
    let in_threads = format!(
        "SELECT m.channel_id, m.thread_root, r.message_id, r.upto_at, c.kind = 'direct', root.author_id = mb.user_id,
                MAX(m.created_at),
                MAX(CASE WHEN (instr(lower(m.body), '@' || lower(me.username)) > 0 OR instr(m.body, '<@' || me.id || '>') > 0) THEN m.created_at END)
         FROM members mb
         JOIN channels c ON c.id = mb.channel_id
         JOIN users me ON me.id = mb.user_id
         JOIN messages m ON m.channel_id = mb.channel_id AND m.thread_root IS NOT NULL
         JOIN messages root ON root.id = m.thread_root
         LEFT JOIN reads r ON r.user_id = mb.user_id AND r.channel_id = mb.channel_id AND r.thread_root = m.thread_root
         WHERE mb.user_id = ?1 AND c.archived_at IS NULL AND {NEW_TO_THEM}
         GROUP BY m.channel_id, m.thread_root
         ORDER BY m.channel_id, m.thread_root"
    );
    // (The threads not theirs where a reply may mention them.)
    let mut asked: Vec<Place> = Vec::new();
    let mut found: Vec<PlaceState> = Vec::new();
    let mut newest_at = Vec::new();
    for sql in [outside, in_threads] {
        let mut rows = conn.query(&sql, [user_id]).await?;
        while let Some(row) = rows.next().await? {
            let place: Place = (row.id(0)?, row.id_if_any(1)?);
            let read = match row.id_if_any(2)? {
                Some(id) => Some(MessageAt { id, at: row.get(3)? }),
                None => None,
            };
            let (direct, began) = (row.get::<i64>(4)? != 0, row.get::<i64>(5)? != 0);
            let (newest, may_mention): (Option<i64>, Option<i64>) = (row.get(6)?, row.get(7)?);
            // Everyone in a conversation follows it outside threads; a thread is theirs or not.
            if place.1.is_none() || follows_thread(direct, began, read.is_some()) {
                found.push(stand(place, read, None));
                newest_at.push(newest);
            } else if may_mention.is_some() {
                asked.push(place);
            }
        }
    }
    // (The newest messages, named by their moments.)
    for (stand, at) in found.iter_mut().zip(newest_at) {
        if let Some(at) = at {
            let mut rows = conn.query("SELECT id FROM messages WHERE created_at = ?1", [at]).await?;
            if let Some(row) = rows.next().await? {
                stand.newest = Some(MessageAt { id: row.id(0)?, at });
            }
        }
    }
    if !asked.is_empty() {
        // In a thread not theirs, the newest reply that mentions them is new to them (they have no mark there: one
        // would make it theirs).
        let mut rows = conn
            .query(
                &format!(
                    "SELECT m.channel_id, m.thread_root, m.id, m.created_at, m.body, me.username
                     FROM members mb
                     JOIN channels c ON c.id = mb.channel_id
                     JOIN users me ON me.id = mb.user_id
                     JOIN messages m ON m.channel_id = mb.channel_id AND m.thread_root IS NOT NULL
                     LEFT JOIN reads r
                       ON r.user_id = mb.user_id AND r.channel_id = mb.channel_id AND r.thread_root = m.thread_root
                     WHERE mb.user_id = ?1 AND c.archived_at IS NULL AND r.message_id IS NULL AND {NEW_TO_THEM}
                       AND (instr(lower(m.body), '@' || lower(me.username)) > 0 OR instr(m.body, '<@' || me.id || '>') > 0)
                     ORDER BY m.created_at DESC"
                ),
                [user_id],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let place: Place = (row.id(0)?, row.id_if_any(1)?);
            let newest = MessageAt { id: row.id(2)?, at: row.get(3)? };
            let (body, username): (String, String) = (row.get(4)?, row.get(5)?);
            // (Newest first: the first one that mentions them is the thread's.)
            if asked.contains(&place)
                && (mentions(&body, &username) || polybius_protocol::handles::referred(&body).contains(&user_id))
            {
                asked.retain(|other| *other != place);
                found.push(stand(place, None, Some(newest)));
            }
        }
    }
    for new in found {
        match stands.iter_mut().find(|s| s.place() == new.place()) {
            Some(known) => known.newest = new.newest,
            None if new.newest.is_some() => stands.push(new),
            None => {}
        }
    }
    stands.sort_by(|a, b| polybius_protocol::listing_order(&a.place(), &b.place()));
    Ok(stands)
}

/// Where `user_id` stands, place by place (`standing`), as their pages take it.
pub async fn states(db: &Db, user_id: Id) -> ApiResult<ReadState> {
    let conn = db.conn().await;
    // (Taken first: whatever comes after it is past it, and kept by the page as it heard it.)
    let mut rows = conn.query("SELECT MAX(created_at) FROM messages", ()).await?;
    let upto: Option<i64> = match rows.next().await? {
        Some(row) => row.get(0)?,
        None => None,
    };
    drop(rows);
    Ok(ReadState { places: standing(&conn, user_id).await?, upto })
}

/// Where a message is: its conversation, and its thread (none outside threads); and when it was posted (its place in
/// the order: see `MessageAt`).
async fn place_of(db: &Db, message_id: Id) -> ApiResult<Option<(Place, i64)>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT channel_id, thread_root, created_at FROM messages WHERE id = ?1", [message_id]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(((row.id(0)?, row.id_if_any(1)?), row.get(2)?)),
        None => None,
    })
}

/// `GET /api/channels/{id}/reads`: how far each of the conversation's parties has read, outside threads and in each.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<Json<Vec<ReadMark>>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    accessible_channel(&state.db, id, &me).await?;
    Ok(Json(marks(&state.db, id).await?))
}

/// `GET /api/reads`: where the person stands in each of their places, so a page that was away (a phone in the
/// background) catches up with what they read elsewhere meanwhile.
pub async fn mine(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<ReadState>> {
    Ok(Json(states(&state.db, me.id).await?))
}

/// `POST /api/channels/{id}/reads`: the person has read the conversation (or a thread in it) up to a message there.
/// Outside threads, the message may be a reply in one of its threads: the conversation shown, the person has looked
/// at it up to that reply (its thread's new replies show as the thread's dot, no longer as the conversation unread,
/// `ReadState::is_unread`).
pub async fn read(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<MarkRead>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let channel = accessible_channel(&state.db, id, &me).await?;
    let not_there = || ApiError::NotFound("This message is not there.".into());
    let (written, at) = place_of(&state.db, form.message_id).await?.ok_or_else(not_there)?;
    if !(shows((id, form.thread_root), form.message_id, written) || (form.thread_root.is_none() && written.0 == id)) {
        return Err(not_there());
    }
    mark(&state, me.id, &channel, form.thread_root, MessageAt { id: form.message_id, at }).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Named, NewMessage};

    use super::*;
    use crate::ids::{c, m, u};

    /// A workspace of its own: Ada (the admin), Bo and Cy, and the agent; #general (Ada, Bo, the agent) with a
    /// message of Ada's, Bo's reply in its thread, and a message of Bo's; #design (Cy alone) with a message of Cy's.
    /// (Its messages are the tests' numbered ones, `m(1)` to `m(4)`.)
    async fn workspace(name: &str) -> (AppState, std::path::PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-reads-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'cy', 'Cy', 'member', 0, 3),
                        ('{u4}', 'claude', 'Claude', 'agent', 1, 4);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{general}', 'channel', 'general', '{u1}', 0), ('{design}', 'channel', 'design', '{u3}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{general}', '{u1}', 0), ('{general}', '{u2}', 0), ('{general}', '{u4}', 0), ('{design}', '{u3}', 0);
                 INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at)
                 VALUES ('{}', '{general}', '{u1}', NULL, 'Lunch?', 1), ('{}', '{general}', '{u2}', '{}', 'Yes.', 1000),
                        ('{}', '{general}', '{u2}', NULL, 'Where?', 2000), ('{}', '{design}', '{u3}', NULL, 'Mine.', 2);",
                m(1),
                m(2),
                m(1),
                m(3),
                m(4),
                general = c(1),
                design = c(2),
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
                u4 = u(4),
            ))
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    async fn post(state: &AppState, who: &User, mark: MarkRead) -> ApiResult<StatusCode> {
        read(State(state.clone()), CurrentUser(who.clone()), Path(Named::Id(c(1))), Json(mark)).await
    }

    fn at(marks: &[ReadMark], user_id: Id, thread_root: Option<Id>) -> Option<Id> {
        marks.iter().find(|mark| (mark.user_id, mark.thread_root) == (user_id, thread_root)).map(|mark| mark.message.id)
    }

    #[tokio::test]
    async fn marks_only_move_forward_and_are_told_to_the_members() {
        let (state, data, users) = workspace("forward").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let mut heard = state.live.listen();
        let main = |n| MarkRead { thread_root: None, message_id: m(n) };

        assert_eq!(post(&state, bo, main(3)).await.unwrap(), StatusCode::NO_CONTENT);
        let told = heard.drain();
        let [(Some(audience), Event::Read(mark))] = told.as_slice() else { panic!("{told:?}") };
        let audience: std::collections::HashSet<Id> = audience.iter().copied().collect();
        assert_eq!(audience, [1, 2, 4].map(crate::ids::u).into());
        assert_eq!((mark.user_id, mark.channel_id, mark.thread_root, mark.message.id), (bo.id, c(1), None, m(3)));

        // Back, or the same again: it stays, and nothing is told.
        post(&state, bo, main(1)).await.unwrap();
        post(&state, bo, main(3)).await.unwrap();
        assert!(heard.drain().is_empty());
        let kept = super::marks(&state.db, c(1)).await.unwrap();
        assert_eq!(at(&kept, bo.id, None), Some(m(3)));

        // A thread has its own mark: its replies, and its first message.
        post(&state, bo, MarkRead { thread_root: Some(m(1)), message_id: m(2) }).await.unwrap();
        post(&state, ada, MarkRead { thread_root: Some(m(1)), message_id: m(1) }).await.unwrap();
        let kept = super::marks(&state.db, c(1)).await.unwrap();
        assert_eq!((at(&kept, bo.id, Some(m(1))), at(&kept, bo.id, None)), (Some(m(2)), Some(m(3))));
        assert_eq!((at(&kept, ada.id, Some(m(1))), at(&kept, ada.id, None)), (Some(m(1)), None));

        // Only where the message is: outside threads, a reply in one of its threads too (the conversation looked at).
        for wrong in [MarkRead { thread_root: Some(m(1)), message_id: m(3) }, main(4), main(99)] {
            assert!(matches!(post(&state, bo, wrong).await, Err(ApiError::NotFound(_))), "{wrong:?}");
        }
        assert_eq!(post(&state, ada, main(2)).await.unwrap(), StatusCode::NO_CONTENT);
        let kept = super::marks(&state.db, c(1)).await.unwrap();
        assert_eq!(at(&kept, ada.id, None), Some(m(2)));

        // Only in a conversation one is in, and its marks are read only by its members.
        assert!(matches!(post(&state, cy, main(3)).await, Err(ApiError::NotFound(_))));
        let refused = list(State(state.clone()), CurrentUser(cy.clone()), Path(Named::Id(c(1)))).await;
        assert!(matches!(refused, Err(ApiError::NotFound(_))));
        let Json(listed) = list(State(state.clone()), CurrentUser(ada.clone()), Path(Named::Id(c(1)))).await.unwrap();
        assert_eq!(listed.len(), 4);

        // Someone who left no longer counts.
        let gone = "DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2";
        state.db.conn().await.execute(gone, (c(1), bo.id)).await.unwrap();
        let kept = super::marks(&state.db, c(1)).await.unwrap();
        assert_eq!(kept.iter().map(|m| m.user_id).collect::<Vec<_>>(), [ada.id, ada.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Where a person stands in a conversation outside threads: their mark there, and the newest message new to them.
    async fn standing(state: &AppState, who: &User, channel_id: Id) -> Option<(Option<Id>, Option<Id>)> {
        let states = states(&state.db, who.id).await.unwrap();
        states.at((channel_id, None)).map(|s| (s.read.map(|r| r.id), s.newest.map(|n| n.id)))
    }

    #[tokio::test]
    async fn what_is_unread_is_the_persons_and_reaches_all_their_devices() {
        let (state, data, users) = workspace("unread").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        // Unread: someone else wrote outside threads past one's mark (none yet: since one joined). Neither one's own
        // messages nor a thread's replies count; only one's own conversations are listed.
        assert_eq!(standing(&state, bo, c(1)).await, Some((None, Some(m(1)))));
        assert_eq!(standing(&state, ada, c(1)).await, Some((None, Some(m(3)))));
        assert_eq!(standing(&state, cy, c(2)).await, Some((None, None)));
        assert_eq!(standing(&state, cy, c(1)).await, None);

        // Ada has Polybius open on her computer and her phone; Cy on his. She reads #general on her computer: both her
        // devices are told, and Cy, who is not in it, is not.
        let (mut computer, mut phone, mut theirs) =
            (state.live.connect_as(ada.id), state.live.connect_as(ada.id), state.live.connect_as(cy.id));
        post(&state, ada, MarkRead { thread_root: None, message_id: m(3) }).await.unwrap();
        for device in [&mut computer, &mut phone] {
            let told = device.drain();
            let [Event::Read(mark)] = told.as_slice() else { panic!("{told:?}") };
            assert_eq!((mark.user_id, mark.channel_id, mark.thread_root, mark.message.id), (ada.id, c(1), None, m(3)));
        }
        assert!(theirs.drain().is_empty());
        // Read for her, wherever she asks from (a page that was away catches up so).
        assert_eq!(standing(&state, ada, c(1)).await, Some((Some(m(3)), None)));
        let Json(asked) = mine(State(state.clone()), CurrentUser(ada.clone())).await.unwrap();
        assert_eq!(asked, states(&state.db, ada.id).await.unwrap());

        // Bo writes: unread for her again, and read for him (posting reads up to one's message), on all his devices.
        let mut his = state.live.connect_as(bo.id);
        let form = NewMessage { body: "Here.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (here, _) = crate::chat::post_as(&state, c(1), bo, form).await.unwrap();
        assert_eq!(standing(&state, ada, c(1)).await, Some((Some(m(3)), Some(here.id))));
        assert_eq!(standing(&state, bo, c(1)).await, Some((Some(here.id), None)));
        assert!(his.drain().iter().any(|e| matches!(e, Event::Read(r) if r.user_id == bo.id && r.message.id == here.id)));
        // A reply in a thread leaves the conversation outside threads as it was.
        let form = NewMessage { body: "Fine.".into(), thread_root: Some(m(1)), attachments: Vec::new(), anchor: None };
        crate::chat::post_as(&state, c(1), bo, form).await.unwrap();
        assert_eq!(standing(&state, ada, c(1)).await, Some((Some(m(3)), Some(here.id))));

        // Joining a conversation, what was written before is not new; what comes after is.
        let conn = state.db.conn().await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 5000)";
        conn.execute(joined, (c(2), ada.id)).await.unwrap();
        drop(conn);
        assert_eq!(standing(&state, ada, c(2)).await, Some((None, None)));
        let welcome = write(&state, c(2), u(3), None, "Welcome.", crate::db::now() + 6000).await;
        assert_eq!(standing(&state, ada, c(2)).await.and_then(|(_, newest)| newest), Some(welcome));
        // An archived channel is no one's.
        state.db.conn().await.execute("UPDATE channels SET archived_at = 1 WHERE id = ?1", [c(2)]).await.unwrap();
        assert_eq!(standing(&state, ada, c(2)).await, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A change to #general's repository: one commit on dev, written by `author` (committed by `committer`, if
    /// another).
    fn change(author: &User, committer: Option<&User>) -> polybius_protocol::Push {
        let commit = polybius_protocol::CommitSummary {
            id: "a".repeat(40),
            summary: "feat: the engine".into(),
            author: author.display_name.clone(),
            time: 0,
            committer: committer.map(|c| c.display_name.clone()),
            author_id: Some(author.id),
            committer_id: committer.map(|c| c.id),
        };
        let update = polybius_protocol::RefUpdate {
            name: "dev".into(),
            tag: false,
            before: Some("b".repeat(40)),
            after: Some("a".repeat(40)),
            forced: false,
            commits: vec![commit],
            total: 1,
        };
        polybius_protocol::Push { repository: "general".into(), refs: vec![update], more: 0, merged: None, made_by: None }
    }

    /// The newest message in #general.
    async fn last_in_general(state: &AppState) -> polybius_protocol::Message {
        crate::chat::messages_in(&state.db, c(1), None, Some(1)).await.unwrap().remove(0)
    }

    /// Reads #general to its newest message, as `who`, and checks nothing is new to them there then.
    async fn catch_up(state: &AppState, who: &User) {
        let newest = last_in_general(state).await.id;
        post(state, who, MarkRead { thread_root: None, message_id: newest }).await.unwrap();
        assert_eq!(standing(state, who, c(1)).await, Some((Some(newest), None)));
    }

    /// The newest message in #general new to `who` by `Message::is_own` (the page's rule): the server's must agree.
    async fn new_by_the_page_s_rule(state: &AppState, who: &User) -> Option<Id> {
        let states = states(&state.db, who.id).await.unwrap();
        let read = states.at((c(1), None)).and_then(|s| s.read).map_or(0, |r| r.at);
        let messages = crate::chat::messages_in(&state.db, c(1), None, Some(100)).await.unwrap();
        let new = messages.iter().filter(|m| m.thread_root.is_none() && m.created_at > read && !m.is_own(who.id));
        new.max_by_key(|m| m.created_at).map(|m| m.id)
    }

    #[tokio::test]
    async fn what_the_agent_landed_for_someone_is_unread_for_them_too() {
        let (state, data, users) = workspace("landed").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        for who in [ada, bo] {
            catch_up(&state, who).await;
        }

        // The agent's commits in Ada's name, landed by Polybius: told as from her, as before, and new to her as to Bo.
        crate::announce::post(&state, c(1), claude, change(ada, Some(claude))).await;
        let record = last_in_general(&state).await;
        assert_eq!((record.author_id, record.push.as_ref().and_then(|p| p.made_by)), (ada.id, Some(claude.id)));
        assert!(record.body.ends_with("feat: the engine (Ada, with Claude)"), "{}", record.body);
        for who in [ada, bo] {
            assert_eq!(standing(&state, who, c(1)).await, Some((Some(m(3)), Some(record.id))));
            assert_eq!(new_by_the_page_s_rule(&state, who).await, Some(record.id));
            catch_up(&state, who).await;
        }

        // What Ada pushed herself, from her own git: never new to her; new to Bo.
        crate::announce::post(&state, c(1), ada, change(ada, None)).await;
        let own = last_in_general(&state).await;
        assert_eq!((own.author_id, own.push.as_ref().and_then(|p| p.made_by)), (ada.id, Some(ada.id)));
        assert_eq!(standing(&state, ada, c(1)).await, Some((Some(record.id), None)));
        assert_eq!(new_by_the_page_s_rule(&state, ada).await, None);
        assert_eq!(standing(&state, bo, c(1)).await, Some((Some(record.id), Some(own.id))));
        catch_up(&state, bo).await;

        // Bo's commits merged by Ada: new to Bo, who did not land them; not to Ada, who did.
        crate::announce::post(&state, c(1), ada, change(bo, None)).await;
        let merged = last_in_general(&state).await;
        assert_eq!(merged.author_id, bo.id);
        assert_eq!(standing(&state, bo, c(1)).await, Some((Some(own.id), Some(merged.id))));
        assert_eq!(standing(&state, ada, c(1)).await, Some((Some(record.id), None)));
        catch_up(&state, bo).await;

        // A record from before who made the change was kept counts as its author's own, as it did.
        let mut old = change(ada, Some(claude));
        old.made_by = None;
        let id =
            crate::chat::insert_record(&state.db, c(1), ada.id, "Pushed 1 commit to dev in general.", Some(&old)).await.unwrap();
        assert_eq!(standing(&state, ada, c(1)).await, Some((Some(record.id), None)));
        assert_eq!(standing(&state, bo, c(1)).await, Some((Some(merged.id), Some(id))));
        catch_up(&state, bo).await;

        // A notice of Polybius's (about the agent, so told as from it): new to every person in the conversation.
        let said = polybius_protocol::words::words("{agent}'s commit went onto {branch}.").with("agent", "Claude");
        let notice = crate::chat::post_notice(&state, c(1), claude, None, &said.with("branch", "dev").into()).await.unwrap();
        assert!(notice.by_polybius && notice.notice.is_some());
        for who in [ada, bo] {
            assert_eq!(standing(&state, who, c(1)).await.and_then(|(_, newest)| newest), Some(notice.id));
            assert_eq!(new_by_the_page_s_rule(&state, who).await, Some(notice.id));
        }
        // Even one about a person, told as from them.
        let about_ada =
            crate::chat::post_notice(&state, c(1), ada, None, &polybius_protocol::words::words("Done.").into()).await.unwrap();
        assert_eq!(standing(&state, ada, c(1)).await.and_then(|(_, newest)| newest), Some(about_ada.id));
        // And one from before its words were kept.
        let older = write(&state, c(1), u(1), None, "Ada stopped Claude.", crate::db::now() + 1000).await;
        let conn = state.db.conn().await;
        conn.execute("UPDATE messages SET push = ?1 WHERE id = ?2", (crate::chat::BY_POLYBIUS, older)).await.unwrap();
        drop(conn);
        assert_eq!(standing(&state, ada, c(1)).await.and_then(|(_, newest)| newest), Some(older));
        // A record that cannot be read as one counts as its author's, and spoils nothing else.
        let spoilt = write(&state, c(1), u(1), None, "?", crate::db::now() + 2000).await;
        let conn = state.db.conn().await;
        conn.execute("UPDATE messages SET push = '{oops' WHERE id = ?1", [spoilt]).await.unwrap();
        drop(conn);
        assert_eq!(standing(&state, ada, c(1)).await.and_then(|(_, newest)| newest), Some(older));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A person's threads with replies new to them: each one's first message, their mark there and the newest reply
    /// (in their listing's order, see `listing_order`: `in_listing` puts what a test expects in it too).
    async fn threads(state: &AppState, who: &User, channel_id: Id) -> Vec<(Id, Option<Id>, Id)> {
        let states = states(&state.db, who.id).await.unwrap();
        let there = states.places.iter().filter(|p| p.channel_id == channel_id);
        there.filter_map(|p| Some((p.thread_root?, p.read.map(|r| r.id), p.newest?.id))).collect()
    }

    fn in_listing(mut threads: Vec<(Id, Option<Id>, Id)>) -> Vec<(Id, Option<Id>, Id)> {
        threads.sort_by(|a, b| crate::ids::fixed_order(&a.0, &b.0));
        threads
    }

    /// Writes a message as `author` (in the thread `root`, if given) at the time `at` (later than every message
    /// before it: the order messages are posted in): its id.
    async fn write(state: &AppState, channel: Id, author: Id, root: Option<Id>, body: &str, at: i64) -> Id {
        let id = crate::ids::new();
        let conn = state.db.conn().await;
        conn.execute(
            "INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            (id, channel, author, root, body, at),
        )
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn a_reply_is_unread_in_ones_own_threads() {
        let (state, data, users) = workspace("threads").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        // Bo answered Ada's message in its thread: new to her, whose thread it is; the conversation is unread for it,
        // until she looks at the conversation past that reply (it stays new in its thread).
        assert_eq!(threads(&state, ada, c(1)).await, [(m(1), None, m(2))]);
        post(&state, ada, MarkRead { thread_root: None, message_id: m(1) }).await.unwrap();
        let unread = async || states(&state.db, ada.id).await.unwrap().is_unread(c(1));
        assert!(unread().await);
        post(&state, ada, MarkRead { thread_root: None, message_id: m(3) }).await.unwrap();
        assert!(!unread().await);
        assert_eq!(threads(&state, ada, c(1)).await, [(m(1), None, m(2))]);
        // Not to Bo, whose reply it is, nor to the agent, whose thread it is not.
        assert!(threads(&state, bo, c(1)).await.is_empty());
        assert!(threads(&state, claude, c(1)).await.is_empty());
        // She opens it: read, on all her devices, and the thread is now one she has read in.
        post(&state, ada, MarkRead { thread_root: Some(m(1)), message_id: m(2) }).await.unwrap();
        assert!(threads(&state, ada, c(1)).await.is_empty());
        let mine = states(&state.db, ada.id).await.unwrap();
        assert!(!mine.is_unread(c(1)) && !mine.any_unread());
        let there = mine.at((c(1), Some(m(1)))).map(|s| (s.read.map(|r| (r.id, r.at)), s.newest));
        assert_eq!(there, Some((Some((m(2), 1000)), None)));
        // (Each of her conversations outside threads, then its threads, and nothing else.)
        assert_eq!(mine.places.iter().map(PlaceState::place).collect::<Vec<_>>(), [(c(1), None), (c(1), Some(m(1)))]);

        // The agent answers there too: new to her, still not to Bo, who never read in it; once he replies, it is his.
        let answer = write(&state, c(1), claude.id, Some(m(1)), "Noon.", 3000).await;
        assert_eq!(threads(&state, ada, c(1)).await, [(m(1), Some(m(2)), answer)]);
        assert!(threads(&state, bo, c(1)).await.is_empty());
        let form = NewMessage { body: "Good.".into(), thread_root: Some(m(1)), attachments: Vec::new(), anchor: None };
        let (his, _) = crate::chat::post_as(&state, c(1), bo, form).await.unwrap();
        assert!(threads(&state, bo, c(1)).await.is_empty());
        // (Posted now, as a message is: what the tests write after it comes later still.)
        let later = his.created_at;
        let again = write(&state, c(1), claude.id, Some(m(1)), "See you.", later + 1000).await;
        assert_eq!(threads(&state, bo, c(1)).await, [(m(1), Some(his.id), again)]);

        // A reply mentioning someone is theirs, in any thread.
        let called = write(&state, c(1), claude.id, Some(m(3)), "@Ada, the usual place?", later + 2000).await;
        assert_eq!(threads(&state, ada, c(1)).await, in_listing(vec![(m(1), Some(m(2)), again), (m(3), None, called)]));
        assert_eq!(threads(&state, bo, c(1)).await, in_listing(vec![(m(1), Some(his.id), again), (m(3), None, called)]));

        // In a direct conversation, every thread is the person's.
        let conn = state.db.conn().await;
        conn.execute_batch(&format!(
            "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{direct}', 'direct', '', '{cy}', 0);
             INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{direct}', '{ada}', 0), ('{direct}', '{cy}', 0);",
            direct = c(9),
            ada = ada.id,
            cy = cy.id,
        ))
        .await
        .unwrap();
        drop(conn);
        let root = write(&state, c(9), cy.id, None, "Look.", later + 3000).await;
        let more = write(&state, c(9), cy.id, Some(root), "And this.", later + 4000).await;
        assert_eq!(threads(&state, ada, c(9)).await, [(root, None, more)]);
        assert!(threads(&state, cy, c(9)).await.is_empty());

        // With no mark in a thread, replies from before one joined are not new; those after are.
        let conn = state.db.conn().await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, ?3)";
        conn.execute(joined, (c(1), cy.id, later + 5000)).await.unwrap();
        drop(conn);
        write(&state, c(1), claude.id, Some(m(3)), "@cy was not here yet.", later + 4500).await;
        assert!(threads(&state, cy, c(1)).await.is_empty());
        // (Nor is a reply that mentions someone whose handle begins as theirs.)
        write(&state, c(1), claude.id, Some(m(3)), "@cyril, are you there?", later + 5500).await;
        assert!(threads(&state, cy, c(1)).await.is_empty());
        let asked = write(&state, c(1), claude.id, Some(m(3)), "@cy, and you?", later + 6000).await;
        assert_eq!(threads(&state, cy, c(1)).await, [(m(3), None, asked)]);
        // With a mark there, whatever is past it is new (as outside threads).
        post(&state, cy, MarkRead { thread_root: Some(m(3)), message_id: asked }).await.unwrap();
        assert!(threads(&state, cy, c(1)).await.is_empty());
        let late = write(&state, c(1), claude.id, Some(m(3)), "One more.", later + 7000).await;
        assert_eq!(threads(&state, cy, c(1)).await, [(m(3), Some(asked), late)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_times_unread_counted_from_became_marks() {
        let folder = std::env::temp_dir().join(format!("polybius-reads-floors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("workspace.db").to_string_lossy().into_owned();
        // A workspace from before migration 44, where messages counted from the time 50 and threads' replies from the
        // time 1000. #general (Ada, Bo, the agent; Cy since 1500): Ada's message with replies before and after that
        // time, Bo's with a reply that mentions Ada and Cy. Ada's and Bo's direct conversation: a thread of Bo's that
        // Ada read up to its first reply.
        let older = Db::open_before(&path, 44).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', 'head', 0, 0), ('bo', 'Bo', 'member', 0, 0), ('cy', 'Cy', 'member', 0, 0),
                        ('claude', 'Claude', 'agent', 1, 0);
                 INSERT INTO channels (kind, name, created_by, created_at)
                 VALUES ('channel', 'general', 1, 0), ('direct', '', 2, 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES (1, 1, 0), (1, 2, 0), (1, 4, 0), (1, 3, 1500), (2, 1, 0), (2, 2, 0);
                 INSERT INTO messages (channel_id, author_id, thread_root, body, created_at)
                 VALUES (1, 1, NULL, 'Lunch?', 100), (1, 2, 1, '@claude, yes.', 200), (1, 4, 1, 'Noon.', 300),
                        (1, 2, 1, 'Where?', 2000), (1, 2, NULL, 'Plans.', 400), (1, 4, 5, '@ada @cy, look.', 500),
                        (1, 1, 5, 'Seen.', 600), (2, 2, NULL, 'Look.', 700), (2, 2, 8, 'And this.', 800),
                        (2, 2, 8, 'And that.', 900), (2, 2, 8, 'And more.', 3000);
                 INSERT INTO reads (user_id, channel_id, thread_root, message_id, read_at) VALUES (1, 2, 8, 9, 850);
                 INSERT INTO settings (key, value) VALUES ('unread_since', '50'), ('unread_threads_since', '1000');",
            )
            .await
            .unwrap();
        drop(older);
        let db = Db::open(&path).await.unwrap();
        // Each person's mark, in each of their threads with a reply only that time kept from being new, is at the
        // thread's newest reply from before it, read then: Ada's own thread, the one she is mentioned in, the one she
        // had read in; Bo's own. Not where nothing was kept from them (Bo, in Ada's thread and in his own replies; Cy,
        // who came later), and never an agent's.
        let conn = db.conn().await;
        let mut rows = conn
            .query("SELECT user_id, channel_id, thread_root, message_id, read_at FROM reads ORDER BY 1, 2, 3", ())
            .await
            .unwrap();
        let mut marks: Vec<(Id, Id, Id, Id, i64)> = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            let place = (row.id(0).unwrap(), row.id(1).unwrap(), row.id(2).unwrap());
            marks.push((place.0, place.1, place.2, row.id(3).unwrap(), row.get(4).unwrap()));
        }
        drop(rows);
        // (Sorted as the database lists them: by person, conversation, then thread.)
        marks.sort_by(|a, b| (a.0.as_str(), a.1.as_str(), a.2.as_str()).cmp(&(b.0.as_str(), b.1.as_str(), b.2.as_str())));
        let mut expected: [(Id, Id, Id, Id, i64); 4] = [
            (u(1), c(1), m(1), m(3), 1000),
            (u(1), c(1), m(5), m(7), 1000),
            (u(1), c(2), m(8), m(10), 1000),
            (u(2), c(1), m(5), m(7), 1000),
        ];
        expected.sort_by(|a, b| (a.0.as_str(), a.1.as_str(), a.2.as_str()).cmp(&(b.0.as_str(), b.1.as_str(), b.2.as_str())));
        assert_eq!(marks, expected);
        // The two settings are gone.
        let mut rows = conn.query("SELECT COUNT(*) FROM settings WHERE key LIKE 'unread_%'", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0);
        drop(rows);
        drop(conn);
        // What is new to each is what was: the replies since that time, in their threads.
        let threads = async |who: Id| {
            let states = states(&db, who).await.unwrap();
            let threads = states.places.iter().filter_map(|p| Some((p.channel_id, p.thread_root?, p.read, p.newest?)));
            threads.collect::<Vec<_>>()
        };
        let threads = async |who: Id| {
            let found = threads(who).await;
            let mut found: Vec<_> = found.into_iter().map(|(channel, root, read, newest)| (channel, root, read.map(|r| r.id), newest.id)).collect();
            // (In no order of their channels' own: identifiers have none.)
            found.sort_by_key(|(channel, ..)| [c(1), c(2)].iter().position(|c| c == channel));
            found
        };
        assert_eq!(threads(u(1)).await, [(c(1), m(1), Some(m(3)), m(4)), (c(2), m(8), Some(m(10)), m(11))]);
        assert!(threads(u(2)).await.is_empty());
        assert!(threads(u(3)).await.is_empty());
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn posting_and_the_agent_reading_move_marks() {
        let (state, data, users) = workspace("posting").await;
        let (ada, claude) = (&users[0], &users[3]);
        // Posting reads up to one's message, in its thread.
        let form = NewMessage { body: "At noon.".into(), thread_root: Some(m(2)), attachments: Vec::new(), anchor: None };
        let (reply, channel) = crate::chat::post_as(&state, c(1), ada, form).await.unwrap();
        let kept = super::marks(&state.db, c(1)).await.unwrap();
        assert_eq!((at(&kept, ada.id, Some(m(1))), at(&kept, ada.id, None)), (Some(reply.id), None));

        // The agent, given a request, has read its place up to it.
        let asked = crate::chat::message_by_id(&state.db, m(3)).await.unwrap().unwrap();
        crate::agents::transcript_since(&state, claude.id, &channel, &asked, None, None).await.unwrap();
        let kept = super::marks(&state.db, c(1)).await.unwrap();
        assert_eq!((at(&kept, claude.id, None), at(&kept, claude.id, Some(m(1)))), (Some(m(3)), None));

        // Never where it is not a party.
        let design = crate::chat::channel_by_id(&state.db, c(2)).await.unwrap().unwrap();
        let theirs = crate::chat::message_by_id(&state.db, m(4)).await.unwrap().unwrap();
        crate::agents::transcript_since(&state, claude.id, &design, &theirs, None, None).await.unwrap();
        assert!(super::marks(&state.db, c(2)).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
