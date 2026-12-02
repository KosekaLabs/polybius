//! A message's edits, kept as git keeps a file's history: its text before its first edit, then each edit as what it
//! changed (a delta, see `delta`) and when. The current text stays the message's body, so nothing that reads messages
//! changes, and every version is rebuilt from the first, exactly. Only its author edits a message, and Polybius, as
//! its links follow a renamed channel (`slugs`): every edit is the author's but Polybius's, which say so. An edit that
//! changes nothing is none.
//!
//! A message edited before Polybius kept edits begins its history with its text as it was then: the first version kept
//! is dated by that older edit, and what came before it is unknown.
//!
//! The agent is told when a message addressed to it is edited (see `notice`), and looks the edits up with its `edits`
//! tool; people see when a message was last edited and how many times, and its versions
//! (`GET /api/messages/{id}/edits`).

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Id, Message, MessageHistory, MessageVersion};

use crate::{AppState, auth::CurrentUser, db::Db, error::ApiResult};

pub mod delta;
pub mod notice;

/// One version of a message's text: the first kept (`n` 0), then the text after each edit (`n` 1, 2…).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub n: i64,
    /// When it took the message's place: when the message was posted (or edited, before Polybius kept edits), for the
    /// first; when the edit was made, for the others.
    pub at: i64,
    pub text: String,
    /// Polybius made the edit that gave it, not the message's author.
    pub by_polybius: bool,
}

/// One edit as kept: its number, when it was made, and what it changed from the version before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub n: i64,
    pub at: i64,
    pub delta: delta::Delta,
    /// Polybius made it, not the message's author.
    pub by_polybius: bool,
}

/// A message's history as kept: its first version, then its edits, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    /// When the message was posted.
    pub posted_at: i64,
    pub first: Version,
    pub edits: Vec<Edit>,
}

impl History {
    /// Every version, oldest first: the first kept, then one after each edit. An error if an edit does not fit the
    /// version before it (a damaged history).
    pub fn versions(&self) -> Result<Vec<Version>, String> {
        let mut versions = vec![self.first.clone()];
        for edit in &self.edits {
            let before = &versions[versions.len() - 1].text;
            let text = delta::apply(before, &edit.delta).map_err(|e| format!("Edit {} cannot be read back: {e}", edit.n))?;
            versions.push(Version { n: edit.n, at: edit.at, text, by_polybius: edit.by_polybius });
        }
        Ok(versions)
    }

    /// Whether the first version kept is the text as posted (else it was edited before Polybius kept edits).
    pub fn as_posted(&self) -> bool {
        self.first.at == self.posted_at
    }
}

/// Keeps the edit of `message` (as it was before it) from `before` to `after`, made at `at`, on `conn`, which the
/// caller holds (in its transaction): the text before, first, if its history begins here, then the edit's delta.
pub(crate) async fn record(
    conn: &turso::Connection,
    message: &Message,
    before: &str,
    after: &str,
    at: i64,
) -> turso::Result<()> {
    keep(conn, message.id, message.edited_at.unwrap_or(message.created_at), before, after, at, false).await
}

/// Keeps the edit Polybius made of the message `id` (as its links followed a renamed channel, see `slugs`) from
/// `before` to `after`, at `at`, on `conn`, which the caller holds (in its transaction): `since` is when its text took
/// its place (its last edit, else its posting), for its first version if its history begins here.
pub(crate) async fn record_by_polybius(
    conn: &turso::Connection,
    id: Id,
    since: i64,
    before: &str,
    after: &str,
    at: i64,
) -> turso::Result<()> {
    keep(conn, id, since, before, after, at, true).await
}

/// Keeps an edit of the message `id` (see `record`).
async fn keep(
    conn: &turso::Connection,
    id: Id,
    since: i64,
    before: &str,
    after: &str,
    at: i64,
    by_polybius: bool,
) -> turso::Result<()> {
    let n = first_kept(conn, id, since, before).await? + 1;
    let change = delta::to_json(&delta::between(before, after));
    conn.execute(
        "INSERT INTO message_edits (message_id, n, at, change, by_polybius) VALUES (?1, ?2, ?3, ?4, ?5)",
        (id, n, at, change.as_str(), i64::from(by_polybius)),
    )
    .await?;
    Ok(())
}

/// Keeps the text of `message` as it is now as its first version, if its history has not begun (files are added to
/// it, its text unchanged, and it is dated anew: its history still says it was posted with that text).
pub(crate) async fn keep_first(conn: &turso::Connection, message: &Message) -> turso::Result<()> {
    first_kept(conn, message.id, message.edited_at.unwrap_or(message.created_at), &message.body).await.map(drop)
}

/// The number of the last version kept of the message `id`, after keeping `before` (its text before an edit, which
/// took its place at `since`) as its first if its history has not begun.
async fn first_kept(conn: &turso::Connection, id: Id, since: i64, before: &str) -> turso::Result<i64> {
    let last: Option<i64> = {
        let mut rows = conn.query("SELECT MAX(n) FROM message_edits WHERE message_id = ?1", [id]).await?;
        match rows.next().await? {
            Some(row) => row.get(0)?,
            None => None,
        }
    };
    if let Some(last) = last {
        return Ok(last);
    }
    conn.execute("INSERT INTO message_edits (message_id, n, at, change) VALUES (?1, 0, ?2, ?3)", (id, since, before)).await?;
    Ok(0)
}

/// The history of `message`: as kept, or, for one never edited since Polybius kept edits, its text as it is (dated by
/// its last edit, if it was edited before).
pub async fn history(db: &Db, message: &Message) -> ApiResult<History> {
    let rows: Vec<(i64, i64, String, bool)> = {
        let conn = db.conn().await;
        let sql = "SELECT n, at, change, by_polybius FROM message_edits WHERE message_id = ?1 ORDER BY n";
        let mut rows = conn.query(sql, [message.id]).await?;
        let mut found = Vec::new();
        while let Some(row) = rows.next().await? {
            found.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<i64>(3)? != 0));
        }
        found
    };
    let mut rows = rows.into_iter();
    let first = match rows.next() {
        Some((0, at, text, _)) => Version { n: 0, at, text, by_polybius: false },
        _ => Version {
            n: 0,
            at: message.edited_at.unwrap_or(message.created_at),
            text: message.body.clone(),
            by_polybius: false,
        },
    };
    let mut edits = Vec::new();
    for (n, at, change, by_polybius) in rows {
        match delta::from_json(&change) {
            Ok(delta) => edits.push(Edit { n, at, delta, by_polybius }),
            Err(problem) => {
                tracing::error!("Edit {n} of message {} cannot be read: {problem}", message.id);
                return Err(crate::error::ApiError::Internal);
            }
        }
    }
    Ok(History { posted_at: message.created_at, first, edits })
}

/// How many edits of the message `id` were made after the time `since`.
pub async fn count_since(db: &Db, id: Id, since: i64) -> ApiResult<i64> {
    let conn = db.conn().await;
    let mut rows =
        conn.query("SELECT COUNT(*) FROM message_edits WHERE message_id = ?1 AND n > 0 AND at > ?2", (id, since)).await?;
    Ok(match rows.next().await? {
        Some(row) => row.get(0)?,
        None => 0,
    })
}

/// Forgets the edits of the messages `ids` (deleted).
pub async fn forget(db: &Db, ids: &[Id]) -> ApiResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; ids.len()].join(", ");
    db.conn()
        .await
        .execute(
            format!("DELETE FROM message_edits WHERE message_id IN ({placeholders})"),
            turso::params_from_iter(ids.iter().copied()),
        )
        .await?;
    Ok(())
}

/// How long after a message was posted something happened (`ms` later), in words: "a moment", "40 s", "4 min",
/// "2 h 5 min", "3 days".
pub fn after_posting(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    match seconds {
        0 => "a moment".to_owned(),
        1..60 => format!("{seconds} s"),
        60..3_600 => format!("{} min", seconds / 60),
        3_600..86_400 => match (seconds / 3_600, seconds % 3_600 / 60) {
            (hours, 0) => format!("{hours} h"),
            (hours, minutes) => format!("{hours} h {minutes} min"),
        },
        _ => match seconds / 86_400 {
            1 => "1 day".to_owned(),
            days => format!("{days} days"),
        },
    }
}

/// `GET /api/messages/{id}/edits`: a message's versions, oldest first, for whoever may read it.
pub async fn versions(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<MessageHistory>> {
    let (message, _) = crate::chat::accessible_message(&state.db, id, &me).await?;
    let history = history(&state.db, &message).await?;
    let versions = history.versions().map_err(|problem| {
        tracing::error!("Message {id}'s edits cannot be read back: {problem}");
        crate::error::ApiError::Internal
    })?;
    Ok(Json(MessageHistory {
        message_id: id,
        posted_at: message.created_at,
        from_posting: history.as_posted(),
        versions: versions.into_iter().map(|v| MessageVersion { at: v.at, body: v.text, by_polybius: v.by_polybius }).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{EditMessage, NewMessage};

    use super::*;

    #[test]
    fn times_after_posting_in_words() {
        assert_eq!(after_posting(400), "a moment");
        assert_eq!(after_posting(-5), "a moment");
        assert_eq!(after_posting(40_000), "40 s");
        assert_eq!(after_posting(4 * 60_000 + 30_000), "4 min");
        assert_eq!(after_posting(2 * 3_600_000), "2 h");
        assert_eq!(after_posting(2 * 3_600_000 + 5 * 60_000), "2 h 5 min");
        assert_eq!(after_posting(86_400_000 + 1), "1 day");
        assert_eq!(after_posting(3 * 86_400_000), "3 days");
    }

    #[tokio::test]
    async fn every_version_comes_back_exactly_with_its_time() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits").await;
        let ada = &users[0];
        let say =
            NewMessage { body: "Can you check the build?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, 1, ada, say, None).await.unwrap();
        let edit = |body: &str| {
            crate::chat::edit_message(
                State(state.clone()),
                CurrentUser(ada.clone()),
                Path(posted.id),
                Json(EditMessage { body: body.into(), attachments: Vec::new(), remove: Vec::new() }),
            )
        };
        // Never edited: its one version is its text, from its posting.
        let got = history(&state.db, &posted).await.unwrap();
        assert!(got.edits.is_empty() && got.as_posted());
        let texts = ["Can you fix the build?", "Can you fix the build on dev, please?", "Fixed it myself, never mind."];
        let mut times = Vec::new();
        for text in texts {
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
            let edited = edit(text).await.unwrap().0;
            assert_eq!(edited.body, text);
            times.push(edited.edited_at.unwrap());
        }
        // An edit that changes nothing is none.
        let same = edit(texts[2]).await.unwrap().0;
        assert_eq!((same.edited_at, same.edits), (Some(times[2]), 3));
        let message = crate::chat::message_by_id(&state.db, posted.id).await.unwrap().unwrap();
        assert_eq!(message.edits, 3);
        let got = history(&state.db, &message).await.unwrap();
        assert!(got.as_posted());
        let versions = got.versions().unwrap();
        let shown: Vec<(i64, i64, &str)> = versions.iter().map(|v| (v.n, v.at, v.text.as_str())).collect();
        assert_eq!(
            shown,
            vec![
                (0, posted.created_at, "Can you check the build?"),
                (1, times[0], texts[0]),
                (2, times[1], texts[1]),
                (3, times[2], texts[2]),
            ]
        );
        // Kept as deltas, not copies: the first edit says only its word.
        let kept: String = {
            let conn = state.db.conn().await;
            let mut rows =
                conn.query("SELECT change FROM message_edits WHERE message_id = ?1 AND n = 1", [posted.id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(kept, r#"[8,-5,"fix",11]"#);
        assert_eq!(count_since(&state.db, posted.id, times[0]).await.unwrap(), 2);
        assert_eq!(count_since(&state.db, posted.id, 0).await.unwrap(), 3);
        // People who may read it see its versions; others do not.
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        assert_eq!(seen.versions.len(), 4);
        assert_eq!(seen.versions[3].body, texts[2]);
        assert!(seen.from_posting);
        assert!(matches!(versions_of(&state, &users[2], posted.id).await, Err(crate::error::ApiError::NotFound(_))));
        // Deleted, its edits go with it.
        crate::chat::delete_message(State(state.clone()), CurrentUser(ada.clone()), Path(posted.id)).await.unwrap();
        let left: i64 = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM message_edits WHERE message_id = ?1", [posted.id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(left, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_message_edited_before_edits_were_kept_starts_its_history_then() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-old").await;
        let ada = &users[0];
        let say = NewMessage { body: "First.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, 1, ada, say, None).await.unwrap();
        let earlier = posted.created_at + 1_000;
        state
            .db
            .conn()
            .await
            .execute("UPDATE messages SET body = 'Second.', edited_at = ?1 WHERE id = ?2", (earlier, posted.id))
            .await
            .unwrap();
        let message = crate::chat::message_by_id(&state.db, posted.id).await.unwrap().unwrap();
        assert_eq!((message.edits, message.edited_at), (0, Some(earlier)));
        let edited = crate::chat::edit_message(
            State(state.clone()),
            CurrentUser(ada.clone()),
            Path(posted.id),
            Json(EditMessage { body: "Third.".into(), attachments: Vec::new(), remove: Vec::new() }),
        )
        .await
        .unwrap()
        .0;
        let got = history(&state.db, &edited).await.unwrap();
        assert!(!got.as_posted());
        let versions = got.versions().unwrap();
        assert_eq!(
            versions.iter().map(|v| (v.at, v.text.as_str())).collect::<Vec<_>>(),
            vec![(earlier, "Second."), (edited.edited_at.unwrap(), "Third.")]
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// What `GET /api/messages/{id}/edits` answers `user`.
    async fn versions_of(state: &AppState, user: &polybius_protocol::User, id: Id) -> ApiResult<MessageHistory> {
        versions(State(state.clone()), CurrentUser(user.clone()), Path(id)).await.map(|json| json.0)
    }
}
