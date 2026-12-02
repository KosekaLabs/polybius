//! A message's edits, kept as git keeps a file's history: its text before its first edit, then each edit as what it
//! changed (a delta, see `delta`) and when. The current text stays the message's body, so nothing that reads messages
//! changes, and every version is rebuilt from the first, exactly. Only its author edits a message, and Polybius, as
//! its links follow a renamed channel or workspace (`slugs`, `workspaces`): every edit is the author's but Polybius's,
//! which say so. An edit that changes nothing is none.
//!
//! The texts are kept as the message is, with each mention as a reference to its party (`mentions`), and shown with
//! each party's handle now, as the message is: renaming a party changes no version, and the last is always the
//! message's text as kept. Every change to a message's text goes through here (`edit`, `rewrite`); one made around it
//! (a decision added to a request's card) is kept as Polybius's at the next edit, so the history never stops fitting.
//!
//! A message edited before Polybius kept edits begins its history with its text as it was then: the first version kept
//! is dated by that older edit, and what came before it is unknown.
//!
//! The agent is told when a message addressed to it is edited (see `notice`), and looks the edits up with its `edits`
//! tool; people see when a message was last edited and how many times, and its versions
//! (`GET /api/messages/{id}/edits`).

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Id, Message, MessageHistory, MessageVersion};

use crate::{AppState, auth::CurrentUser, db::Db, error::ApiResult};

pub mod delta;
pub mod notice;

/// The setting that says a workspace's histories keep their texts as the messages are, with mentions by id.
const CONVERTED: &str = "message_edits_by_id";

/// A row of a message's history as kept: its number, when, its change (the text, for the first) and whether Polybius
/// made it.
type Row = (i64, i64, String, bool);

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
    /// Every version as kept, oldest first: the first kept, then one after each edit. An error if an edit does not fit
    /// the version before it (a damaged history).
    pub fn versions(&self) -> Result<Vec<Version>, String> {
        let mut versions = vec![self.first.clone()];
        for edit in &self.edits {
            let before = &versions[versions.len() - 1].text;
            let text = delta::apply(before, &edit.delta).map_err(|e| format!("Edit {} cannot be read back: {e}", edit.n))?;
            versions.push(Version { n: edit.n, at: edit.at, text, by_polybius: edit.by_polybius });
        }
        Ok(versions)
    }

    /// Every version as it reads, with each mention as its party's handle now (`handles`, see `mentions::handles`).
    pub fn shown(&self, handles: &HashMap<Id, String>) -> Result<Vec<Version>, String> {
        let mut versions = self.versions()?;
        for version in &mut versions {
            version.text = crate::mentions::shown(&version.text, handles);
        }
        Ok(versions)
    }

    /// Whether the first version kept is the text as posted (else it was edited before Polybius kept edits).
    pub fn as_posted(&self) -> bool {
        self.first.at == self.posted_at
    }
}

/// The message `id`'s author edits its text to `after` (as kept, see `mentions::keep`) at `at`, on `conn`, which the
/// caller holds (in its transaction): the edit is kept, its history begun with the text before if it had not, and the
/// text replaced. Answers whether it changed the text: the same text as kept (a mention typed in another case, say)
/// keeps no edit and leaves the message as it was, unless files were added to it or taken off (`files`), which date it
/// anew; its history begins all the same, so it still says it was posted with that text.
pub(crate) async fn edit(conn: &turso::Connection, id: Id, after: &str, at: i64, files: bool) -> turso::Result<bool> {
    let changed = keep(conn, id, after, at, false).await?;
    if changed || files {
        conn.execute("UPDATE messages SET body = ?1, edited_at = ?2 WHERE id = ?3", (after, at, id)).await?;
    }
    Ok(changed)
}

/// Polybius edits the message `id`'s text to `after` (as kept) at `at`, as its links follow a renamed channel or
/// workspace, on `conn`, which the caller holds (in its transaction): the edit is kept as Polybius's, and the message
/// says when, apart from its author's edits (`rewritten_at`), so that no one reads it as edited since.
pub(crate) async fn rewrite(conn: &turso::Connection, id: Id, after: &str, at: i64) -> turso::Result<()> {
    if keep(conn, id, after, at, true).await? {
        conn.execute("UPDATE messages SET body = ?1, rewritten_at = ?2 WHERE id = ?3", (after, at, id)).await?;
    }
    Ok(())
}

/// Keeps an edit of the message `id` to `after`, at `at`, by Polybius or its author, after its text as kept: false if
/// it changes nothing (its history begun all the same). A text changed around the history (`stored`) is kept first as
/// Polybius's edit, at the same time.
async fn keep(conn: &turso::Connection, id: Id, after: &str, at: i64, by_polybius: bool) -> turso::Result<bool> {
    let Some((before, since)) = stored(conn, id).await? else { return Ok(false) };
    if by_polybius && after == before {
        return Ok(false);
    }
    let mut n = match last_kept(conn, id).await? {
        None => {
            conn.execute("INSERT INTO message_edits (message_id, n, at, change) VALUES (?1, 0, ?2, ?3)", (id, since, &*before))
                .await?;
            0
        }
        Some((last, Ok(text))) if text != before => {
            tracing::warn!("Message {id}'s text changed around its history: the change is kept as Polybius's");
            add(conn, id, last + 1, at, &text, &before, true).await?;
            last + 1
        }
        Some((last, Ok(_))) => last,
        Some((last, Err(problem))) => {
            tracing::error!("Message {id}'s history cannot be read back ({problem}): its next edit is kept all the same");
            last
        }
    };
    if after == before {
        return Ok(false);
    }
    n += 1;
    add(conn, id, n, at, &before, after, by_polybius).await?;
    Ok(true)
}

/// Inserts the edit `n` of the message `id`, from `before` to `after`.
async fn add(
    conn: &turso::Connection,
    id: Id,
    n: i64,
    at: i64,
    before: &str,
    after: &str,
    by_polybius: bool,
) -> turso::Result<()> {
    let change = delta::to_json(&delta::between(before, after));
    let sql = "INSERT INTO message_edits (message_id, n, at, change, by_polybius) VALUES (?1, ?2, ?3, ?4, ?5)";
    conn.execute(sql, (id, n, at, change.as_str(), i64::from(by_polybius))).await?;
    Ok(())
}

/// The message `id`'s text as kept, and when it took its place (its last edit, its author's or Polybius's, else its
/// posting), if it exists.
async fn stored(conn: &turso::Connection, id: Id) -> turso::Result<Option<(String, i64)>> {
    let sql = "SELECT body, created_at, edited_at, rewritten_at FROM messages WHERE id = ?1";
    let mut rows = conn.query(sql, [id]).await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    let (created, edited, rewritten): (i64, Option<i64>, Option<i64>) = (row.get(1)?, row.get(2)?, row.get(3)?);
    Ok(Some((row.get(0)?, edited.max(rewritten).unwrap_or(created))))
}

/// The number of the last version kept of the message `id` and its text, rebuilt (or why it cannot be), if its
/// history has begun.
async fn last_kept(conn: &turso::Connection, id: Id) -> turso::Result<Option<(i64, Result<String, String>)>> {
    let mut rows = conn.query("SELECT n, change FROM message_edits WHERE message_id = ?1 ORDER BY n", [id]).await?;
    let mut last: Option<(i64, Result<String, String>)> = None;
    while let Some(row) = rows.next().await? {
        let (n, change): (i64, String) = (row.get(0)?, row.get(1)?);
        last = Some(match last {
            None => (n, Ok(change)),
            Some((_, Ok(text))) => (n, delta::from_json(&change).and_then(|d| delta::apply(&text, &d))),
            Some((_, Err(problem))) => (n, Err(problem)),
        });
    }
    Ok(last)
}

/// The history of `message`: as kept, or, for one never edited since Polybius kept edits, its text as it is (dated by
/// its last edit, if it was edited before). Its texts are as kept, with mentions by id (see `History::shown`).
pub async fn history(db: &Db, message: &Message) -> ApiResult<History> {
    let (mut rows, first): (Vec<Row>, Version) = {
        let conn = db.conn().await;
        let sql = "SELECT n, at, change, by_polybius FROM message_edits WHERE message_id = ?1 ORDER BY n";
        let mut rows = conn.query(sql, [message.id]).await?;
        let mut found = Vec::new();
        while let Some(row) = rows.next().await? {
            found.push((row.get::<i64>(0)?, row.get::<i64>(1)?, row.get::<String>(2)?, row.get::<i64>(3)? != 0));
        }
        let first = match found.first() {
            Some((0, at, text, _)) => Version { n: 0, at: *at, text: text.clone(), by_polybius: false },
            _ => {
                let gone = || crate::error::ApiError::NotFound("This message does not exist.".into());
                let (text, at) = stored(&conn, message.id).await?.ok_or_else(gone)?;
                Version { n: 0, at, text, by_polybius: false }
            }
        };
        (found, first)
    };
    if rows.first().is_some_and(|row| row.0 == 0) {
        rows.remove(0);
    }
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

/// How many edits of the message `id` its author made after the time `since` (Polybius's are not news to anyone).
pub async fn count_since(db: &Db, id: Id, since: i64) -> ApiResult<i64> {
    let conn = db.conn().await;
    let sql = "SELECT COUNT(*) FROM message_edits WHERE message_id = ?1 AND n > 0 AND at > ?2 AND by_polybius = 0";
    let mut rows = conn.query(sql, (id, since)).await?;
    Ok(match rows.next().await? {
        Some(row) => row.get(0)?,
        None => 0,
    })
}

/// Keeps the workspace's histories with their texts as the messages are, once (see `CONVERTED`): those kept before
/// held each mention with the handle it had then. Each version is rebuilt and each handle a party has now turned into
/// its reference, and the last is made the message's text as kept, so that what changed around the history (a handle
/// renamed since its last edit) is part of that edit. A history that cannot be read back keeps what it can: the edit
/// that does not fit brings the text to the message's as kept, and the later ones, whose texts are lost, go.
pub async fn convert(state: &AppState) {
    if crate::db::setting(&state.db, CONVERTED).await.ok().flatten().is_some() {
        return;
    }
    let parties = crate::mentions::parties(state).await;
    let mut found: Vec<(Id, String, Vec<Row>)> = Vec::new();
    {
        let conn = state.db.conn().await;
        let sql = "SELECT e.message_id, m.body, e.n, e.at, e.change, e.by_polybius
                   FROM message_edits e JOIN messages m ON m.id = e.message_id ORDER BY e.message_id, e.n";
        let read = async {
            let mut rows = conn.query(sql, ()).await?;
            while let Some(row) = rows.next().await? {
                let id: Id = row.get(0)?;
                let edit = (row.get(2)?, row.get(3)?, row.get(4)?, row.get::<i64>(5)? != 0);
                match found.last_mut() {
                    Some((last, _, edits)) if *last == id => edits.push(edit),
                    _ => found.push((id, row.get(1)?, vec![edit])),
                }
            }
            Ok::<_, turso::Error>(())
        };
        if let Err(e) = read.await {
            tracing::error!("The messages' histories could not be read to keep them with mentions by id: {e}");
            return;
        }
    }
    let mut turned = 0;
    for (id, body, kept) in found {
        let Some(rows) = converted(id, &body, &kept, &parties) else { continue };
        let conn = state.db.conn().await;
        let done = async {
            conn.execute("BEGIN", ()).await?;
            let written = async {
                conn.execute("DELETE FROM message_edits WHERE message_id = ?1", [id]).await?;
                for (n, at, change, by_polybius) in &rows {
                    let sql = "INSERT INTO message_edits (message_id, n, at, change, by_polybius) VALUES (?1, ?2, ?3, ?4, ?5)";
                    conn.execute(sql, (id, *n, *at, change.as_str(), i64::from(*by_polybius))).await?;
                }
                Ok::<_, turso::Error>(())
            }
            .await;
            match written {
                Ok(()) => conn.execute("COMMIT", ()).await.map(drop),
                Err(e) => {
                    let _ = conn.execute("ROLLBACK", ()).await;
                    Err(e)
                }
            }
        };
        if let Err(e) = done.await {
            tracing::error!("Message {id}'s history could not be kept with mentions by id: {e}");
            return;
        }
        turned += 1;
    }
    if let Err(e) = crate::db::set_setting(&state.db, CONVERTED, Some("1")).await {
        tracing::error!("Could not note that the histories are kept with mentions by id: {e:?}");
    }
    tracing::info!("{turned} messages' histories keep their mentions by id now");
}

/// The rows of the message `id`'s history (`kept`, its texts with handles) with its texts as kept (`body`, its text
/// now), each mention of one of the `parties` by id (see `convert`), if they change.
fn converted(id: Id, body: &str, kept: &[Row], parties: &HashMap<String, Id>) -> Option<Vec<Row>> {
    let [(0, ..), ..] = kept else {
        tracing::error!("Message {id}'s history has no first version: it is left as it is");
        return None;
    };
    let mut texts = vec![kept[0].2.clone()];
    for (n, _, change, _) in &kept[1..] {
        let before = &texts[texts.len() - 1];
        match delta::from_json(change).and_then(|d| delta::apply(before, &d)) {
            Ok(text) => texts.push(text),
            Err(problem) => {
                tracing::warn!("Edit {n} of message {id} cannot be read back ({problem}): it ends its history now");
                texts.push(body.to_owned());
                break;
            }
        }
    }
    let mut texts: Vec<String> =
        texts.iter().map(|text| polybius_protocol::handles::encode(text, |handle| parties.get(handle).copied())).collect();
    let last = texts.len() - 1;
    body.clone_into(&mut texts[last]);
    let rows: Vec<Row> = kept[..texts.len()]
        .iter()
        .enumerate()
        .map(|(i, (n, at, _, by_polybius))| {
            let change = if i == 0 { texts[0].clone() } else { delta::to_json(&delta::between(&texts[i - 1], &texts[i])) };
            (*n, *at, change, *by_polybius)
        })
        .collect();
    (rows != kept).then_some(rows)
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
    let versions = history.shown(&crate::mentions::handles(&state.db).await).map_err(|problem| {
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

    /// The message `id`'s author edits it to `body`.
    async fn edit_as(state: &AppState, user: &polybius_protocol::User, id: Id, body: &str) -> Message {
        let form = Json(EditMessage { body: body.into(), attachments: Vec::new(), remove: Vec::new() });
        crate::chat::edit_message(State(state.clone()), CurrentUser(user.clone()), Path(id), form).await.unwrap().0
    }

    /// Polybius edits the message `id`, its text as kept turned by `turn`, as its links follow a renamed channel.
    async fn rewrite_as_polybius(state: &AppState, id: Id, turn: impl Fn(&str) -> String) -> i64 {
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let conn = state.db.conn().await;
        let (body, _) = stored(&conn, id).await.unwrap().unwrap();
        let at = crate::db::now();
        rewrite(&conn, id, &turn(&body), at).await.unwrap();
        at
    }

    /// A message's mentions stay its parties' through its author's edits, Polybius's and a party's new handle: every
    /// version reads back, with each party's handle now, and Polybius's edits are not its author's.
    #[tokio::test]
    async fn mentions_read_back_through_every_edit_and_rename() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-mentions").await;
        let (ada, bo) = (&users[0], &users[1]);
        let say = NewMessage { body: "@bo, see [[#alpha/a]]".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, 1, ada, say, None).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let edited = edit_as(&state, ada, posted.id, "@bo, please see [[#alpha/a]]").await;
        let at = rewrite_as_polybius(&state, posted.id, |body| body.replace("#alpha", "#beta")).await;
        let message = crate::chat::message_by_id(&state.db, posted.id).await.unwrap().unwrap();
        assert_eq!(message.body, "@bo, please see [[#beta/a]]");
        assert_eq!((message.edited_at, message.rewritten_at, message.edits), (edited.edited_at, Some(at), 2));
        assert_eq!(message.last_edit(), Some((at, true)));
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        let shown: Vec<(&str, bool)> = seen.versions.iter().map(|v| (v.body.as_str(), v.by_polybius)).collect();
        assert_eq!(
            shown,
            [("@bo, see [[#alpha/a]]", false), ("@bo, please see [[#alpha/a]]", false), ("@bo, please see [[#beta/a]]", true)]
        );
        // Polybius's edit is no news to anyone who read the message before it.
        let since = edited.edited_at.unwrap();
        assert_eq!(count_since(&state.db, posted.id, since).await.unwrap(), 0);
        assert_eq!(count_since(&state.db, posted.id, 0).await.unwrap(), 1);
        assert!(crate::chat::edited_after(&state.db, 1, None, posted.id, since).await.unwrap().is_empty());
        // Bo goes by another handle: every version names him by it, and the next edit keeps the history whole.
        state.db.conn().await.execute("UPDATE users SET username = 'bob' WHERE id = ?1", [bo.id]).await.unwrap();
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        assert!(seen.versions.iter().all(|v| v.body.starts_with("@bob, ")), "{:?}", seen.versions);
        let last = edit_as(&state, ada, posted.id, "@bob, please read [[#beta/a]]").await;
        assert_eq!(last.body, "@bob, please read [[#beta/a]]");
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        let shown: Vec<&str> = seen.versions.iter().map(|v| v.body.as_str()).collect();
        assert_eq!(
            shown,
            [
                "@bob, see [[#alpha/a]]",
                "@bob, please see [[#alpha/a]]",
                "@bob, please see [[#beta/a]]",
                "@bob, please read [[#beta/a]]"
            ]
        );
        assert_eq!(last.last_edit(), Some((last.edited_at.unwrap(), false)));
        assert!(!crate::chat::edited_after(&state.db, 1, None, posted.id, since).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A text typed otherwise that is kept the same (a mention in another case) is no edit: the message is not dated
    /// anew, and no version is kept.
    #[tokio::test]
    async fn a_text_kept_the_same_is_no_edit() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-same").await;
        let ada = &users[0];
        let say = NewMessage { body: "@bo, look.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, 1, ada, say, None).await.unwrap();
        let same = edit_as(&state, ada, posted.id, "@Bo, look.").await;
        assert_eq!((same.body.as_str(), same.edited_at, same.edits), ("@bo, look.", None, 0));
        let kept: i64 = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM message_edits WHERE message_id = ?1", [posted.id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(kept, 0);
        // A real edit after it is one.
        let edited = edit_as(&state, ada, posted.id, "@Bo, look again.").await;
        assert_eq!((edited.body.as_str(), edited.edits), ("@bo, look again.", 1));
        assert!(edited.edited_at.is_some());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A message Polybius edits first begins its history with its text as posted, and its author's next edit follows.
    #[tokio::test]
    async fn a_message_first_edited_by_polybius_reads_back() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-polybius").await;
        let ada = &users[0];
        let say = NewMessage { body: "@bo: [[#alpha/b]]".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, 1, ada, say, None).await.unwrap();
        let at = rewrite_as_polybius(&state, posted.id, |body| body.replace("#alpha", "#beta")).await;
        // (The same text again is no edit.)
        rewrite_as_polybius(&state, posted.id, str::to_owned).await;
        let message = crate::chat::message_by_id(&state.db, posted.id).await.unwrap().unwrap();
        assert_eq!((message.edited_at, message.rewritten_at, message.edits), (None, Some(at), 1));
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        assert!(seen.from_posting);
        let shown: Vec<(i64, &str, bool)> = seen.versions.iter().map(|v| (v.at, v.body.as_str(), v.by_polybius)).collect();
        assert_eq!(shown, [(posted.created_at, "@bo: [[#alpha/b]]", false), (at, "@bo: [[#beta/b]]", true)]);
        let edited = edit_as(&state, ada, posted.id, "@bo: [[#beta/b]], please.").await;
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        assert_eq!(seen.versions.len(), 3);
        assert_eq!((seen.versions[2].body.as_str(), seen.versions[2].by_polybius), ("@bo: [[#beta/b]], please.", false));
        assert_eq!(edited.last_edit(), Some((edited.edited_at.unwrap(), false)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A text changed around the history (a decision added to a request's card) is kept as Polybius's edit at the next
    /// one, so the history still reads back.
    #[tokio::test]
    async fn a_text_changed_around_the_history_is_kept_at_the_next_edit() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-around").await;
        let ada = &users[0];
        let say = NewMessage { body: "May I?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, 1, ada, say, None).await.unwrap();
        edit_as(&state, ada, posted.id, "May I, please?").await;
        let sql = "UPDATE messages SET body = body || ' Approved.' WHERE id = ?1";
        state.db.conn().await.execute(sql, [posted.id]).await.unwrap();
        edit_as(&state, ada, posted.id, "May I, please? Approved, thanks.").await;
        let seen = versions_of(&state, ada, posted.id).await.unwrap();
        let shown: Vec<(&str, bool)> = seen.versions.iter().map(|v| (v.body.as_str(), v.by_polybius)).collect();
        assert_eq!(
            shown,
            [
                ("May I?", false),
                ("May I, please?", false),
                ("May I, please? Approved.", true),
                ("May I, please? Approved, thanks.", false)
            ]
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The histories kept with handles are kept with mentions by id, once: each version reads back as it did, the last
    /// is the message's text, and one that does not read back keeps what does.
    #[tokio::test]
    async fn histories_kept_with_handles_are_converted_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-convert").await;
        let (ada, bo) = (&users[0], &users[1]);
        let mut ids = Vec::new();
        {
            let conn = state.db.conn().await;
            let messages = [
                // (Bo mentioned in each version; the last edit's text as kept now.)
                ("<@2>, fixed it.", vec!["@bo, fix it?", "@bo, fixed it."]),
                // (Bo was @robert at the last edit.)
                ("<@2>, done.", vec!["@robert, do it?", "@robert, done."]),
                // (Only its first version: files added.)
                ("<@2>, look.", vec!["@bo, look."]),
            ];
            for (body, texts) in messages {
                let sql = "INSERT INTO messages (channel_id, author_id, body, created_at) VALUES (1, ?1, ?2, 0)";
                conn.execute(sql, (ada.id, body)).await.unwrap();
                let id = conn.last_insert_rowid();
                for (n, text) in texts.iter().enumerate() {
                    let change =
                        if n == 0 { (*text).to_owned() } else { delta::to_json(&delta::between(texts[n - 1], text)) };
                    let sql = "INSERT INTO message_edits (message_id, n, at, change) VALUES (?1, ?2, ?3, ?4)";
                    conn.execute(sql, (id, n as i64, n as i64 * 1000, change)).await.unwrap();
                }
                ids.push(id);
            }
            // (One whose second edit does not fit: the third is lost.)
            conn.execute("INSERT INTO messages (channel_id, author_id, body, created_at) VALUES (1, ?1, 'Three.', 0)", [ada.id])
                .await
                .unwrap();
            let id = conn.last_insert_rowid();
            let one = delta::to_json(&delta::between("One.", "Two."));
            for (n, change) in [(0, "One."), (1, one.as_str()), (2, "[100]"), (3, r#"[1,"x"]"#)] {
                let sql = "INSERT INTO message_edits (message_id, n, at, change) VALUES (?1, ?2, ?3, ?4)";
                conn.execute(sql, (id, n, n * 1000, change)).await.unwrap();
            }
            ids.push(id);
        }
        crate::db::set_setting(&state.db, CONVERTED, None).await.unwrap();
        convert(&state).await;
        let read = async |id: Id| {
            let message = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
            let history = history(&state.db, &message).await.unwrap();
            let kept: Vec<String> = history.versions().unwrap().into_iter().map(|v| v.text).collect();
            let shown = versions_of(&state, ada, id).await.unwrap();
            (kept, shown.versions.into_iter().map(|v| v.body).collect::<Vec<_>>())
        };
        let (kept, shown) = read(ids[0]).await;
        assert_eq!(kept, ["<@2>, fix it?", "<@2>, fixed it."]);
        assert_eq!(shown, ["@bo, fix it?", "@bo, fixed it."]);
        assert_eq!(read(ids[1]).await.1, ["@robert, do it?", "@bo, done."]);
        assert_eq!(read(ids[2]).await.0, ["<@2>, look."]);
        let (kept, _) = read(ids[3]).await;
        assert_eq!(kept, ["One.", "Two.", "Three."]);
        // Once: Bo renamed since, nothing is turned again.
        state.db.conn().await.execute("UPDATE users SET username = 'bob' WHERE id = ?1", [bo.id]).await.unwrap();
        convert(&state).await;
        assert_eq!(read(ids[0]).await.1, ["@bob, fix it?", "@bob, fixed it."]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// What `GET /api/messages/{id}/edits` answers `user`.
    async fn versions_of(state: &AppState, user: &polybius_protocol::User, id: Id) -> ApiResult<MessageHistory> {
        versions(State(state.clone()), CurrentUser(user.clone()), Path(id)).await.map(|json| json.0)
    }
}
