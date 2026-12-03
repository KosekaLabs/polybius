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
use polybius_protocol::{Id, Kind, Message, MessageHistory, MessageVersion, Named};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds},
    error::ApiResult,
    handle_history::Holders,
};

pub mod delta;
pub mod notice;

/// The setting that says a workspace's histories keep their texts as the messages are, with mentions by id.
pub(crate) const CONVERTED: &str = "message_edits_by_id";

/// The setting that says how far a conversion of the histories went (see `convert_in`): the moment of the last message
/// whose history it wrote (its place in the order: see `MessageAt`), every history up to it being converted. Written in the transaction that writes that history, and removed
/// once they all are (`CONVERTED`).
const THROUGH: &str = "message_edits_by_id_through";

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

/// What the conversion of a workspace's histories did, or would do (see `convert`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Converted {
    /// The histories read.
    pub read: usize,
    /// Those that changed.
    pub changed: usize,
    /// Those that end with a version of Polybius's now: their message's text was changed around them (its links
    /// followed a renamed channel or workspace, a decision was added to a request's card) since its author's last edit.
    pub by_polybius: usize,
    /// Those cut short: an edit did not fit the version before it, and the ones after it were lost.
    pub cut: usize,
}

/// Keeps the workspace's histories with their texts as the messages are, once (see `CONVERTED`): those kept before held
/// each mention with the handle it had then (see `convert_in`). What cannot be read or written is said in the log, and
/// the next start tries again.
pub async fn convert(state: &AppState) {
    if crate::db::setting(&state.db, CONVERTED).await.ok().flatten().is_some() {
        return;
    }
    // (After the messages' own mentions only: a history is converted toward its message's text as kept by id.)
    if crate::db::setting(&state.db, crate::mentions::CONVERTED).await.ok().flatten().is_none() {
        tracing::warn!("The messages' histories wait for their mentions to be kept by id (the next start tries again)");
        return;
    }
    let holders = match crate::mentions::holders(&state.accounts, &state.db).await {
        Ok(holders) => holders,
        Err(e) => {
            tracing::error!("Who held which handle could not be read, to keep the histories with mentions by id: {e}");
            return;
        }
    };
    match convert_in(&state.db, &holders, true).await {
        Ok(done) => {
            if let Err(e) = crate::db::set_setting(&state.db, CONVERTED, Some("1")).await {
                tracing::error!("Could not note that the histories are kept with mentions by id: {e:?}");
            } else if let Err(e) = crate::db::set_setting(&state.db, THROUGH, None).await {
                tracing::warn!("Could not forget how far the histories' conversion went: {e:?}");
            }
            tracing::info!(
                "{} messages' histories keep their mentions by id now ({} end with a version of Polybius's, {} were cut short)",
                done.changed,
                done.by_polybius,
                done.cut
            );
        }
        Err(e) => tracing::error!("The messages' histories could not all be kept with mentions by id (tried again): {e}"),
    }
}

/// A message as its history's conversion reads it: its text as kept, and when its author last edited it.
struct Stored {
    body: String,
    edited_at: Option<i64>,
}

/// Keeps the histories of the workspace whose database is `db` with their texts as the messages are, mentions by id
/// (written, if `write`; else only counted, see `migration_rehearsal`), as `holders` tells who held each handle when.
/// Each version kept before held its mentions as shown when it was written: its handles are the parties who held them
/// then (the first version's, when its history began, else when it was posted). An edit was kept against the text
/// before it as it was shown then, with the handles of the time of the edit: a party renamed between two edits does
/// not break it. Each version stays its author's; where the last is not the message's text (it was changed around its
/// history), it is made the message's text if the two differ only by their mentions (whose by its handle then, whose by
/// id now), else Polybius's version follows it, as `keep` would have kept it. A history that cannot be read back keeps
/// what it can: the edit that does not fit brings the text to the message's, as of the last edit, and the later ones,
/// whose texts are lost, go.
///
/// Each history is written in a transaction of its own, which also says how far the conversion went (`THROUGH`): a
/// conversion cut short (a failure, a stop) takes up after the last history it wrote, and never converts one twice
/// (a history converted already would be read again as if its mentions were handles).
pub async fn convert_in(db: &Db, holders: &Holders, write: bool) -> Result<Converted, String> {
    let through: i64 = match crate::db::setting(db, THROUGH).await {
        Ok(through) => through.and_then(|t| t.parse().ok()).unwrap_or(crate::chat::BEFORE_EVERY),
        Err(e) => return Err(format!("how far the histories' conversion went could not be read ({e:?})")),
    };
    let mut found: Vec<(Id, i64, Stored, Vec<Row>)> = Vec::new();
    {
        let conn = db.conn().await;
        let sql = "SELECT e.message_id, m.body, m.edited_at, e.n, e.at, e.change, e.by_polybius, m.created_at
                   FROM message_edits e JOIN messages m ON m.id = e.message_id WHERE m.created_at > ?1
                   ORDER BY m.created_at, e.n";
        let read = async {
            let mut rows = conn.query(sql, [through]).await?;
            while let Some(row) = rows.next().await? {
                let id = row.id(0)?;
                let edit = (row.get(3)?, row.get(4)?, row.get(5)?, row.get::<i64>(6)? != 0);
                match found.last_mut() {
                    Some((last, _, _, edits)) if *last == id => edits.push(edit),
                    _ => {
                        let stored = Stored { body: row.get(1)?, edited_at: row.get(2)? };
                        found.push((id, row.get(7)?, stored, vec![edit]));
                    }
                }
            }
            Ok::<_, turso::Error>(())
        };
        read.await.map_err(|e| format!("the histories could not be read ({e})"))?;
    }
    let mut done = Converted { read: found.len(), ..Converted::default() };
    for (id, posted_at, stored, kept) in found {
        let Some((rows, outcome)) = converted(id, &stored, &kept, holders) else { continue };
        done.changed += 1;
        done.by_polybius += usize::from(outcome == Outcome::ByPolybius);
        done.cut += usize::from(outcome == Outcome::Cut);
        if !write {
            continue;
        }
        let conn = db.conn().await;
        conn.execute("BEGIN", ()).await.map_err(|e| e.to_string())?;
        let written = async {
            conn.execute("DELETE FROM message_edits WHERE message_id = ?1", [id]).await?;
            for (n, at, change, by_polybius) in &rows {
                let sql = "INSERT INTO message_edits (message_id, n, at, change, by_polybius) VALUES (?1, ?2, ?3, ?4, ?5)";
                conn.execute(sql, (id, *n, *at, change.as_str(), i64::from(*by_polybius))).await?;
            }
            let sql = "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)";
            conn.execute(sql, (THROUGH, posted_at.to_string())).await?;
            #[cfg(test)]
            tests::fail_at(id)?;
            Ok::<_, turso::Error>(())
        }
        .await;
        let ended = match written {
            Ok(()) => conn.execute("COMMIT", ()).await.map(drop),
            Err(e) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(e)
            }
        };
        ended.map_err(|e| format!("message {id}'s history could not be written ({e})"))?;
    }
    Ok(done)
}

/// How a history's conversion ended (see `converted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// Its versions as they were, mentions by id, the last the message's text.
    Kept,
    /// Polybius's version follows its author's last.
    ByPolybius,
    /// An edit did not fit: the history ends there.
    Cut,
}

/// `text` (as kept: mentions by id) with each mention of `holders` as `@` and the handle its party held at `at`.
fn shown_at(text: &str, holders: &Holders, at: i64) -> String {
    polybius_protocol::handles::decode(text, |id| holders.held_by(id, at).map(str::to_owned))
}

/// `text` (as shown at `at`) with each mention of a party who held its handle then as a reference to its id (else, for
/// the first version, `or`: when its message was posted).
fn kept_at(text: &str, holders: &Holders, at: i64, or: Option<i64>) -> String {
    polybius_protocol::handles::encode(text, |handle| {
        holders.holder(handle, at).or_else(|| or.and_then(|or| holders.holder(handle, or)))
    })
}

/// `text` with every mention, by id or by handle, as one and the same: what two texts that differ only by their
/// mentions have alike.
fn without_mentions(text: &str) -> String {
    let named = polybius_protocol::handles::decode(text, |_| Some("x".to_owned()));
    polybius_protocol::handles::encode(&named, |_| Some(polybius_protocol::Id::constant("anyone000000")))
}

/// The rows of the message `id`'s history (`kept`, its texts with handles) with its texts as kept (`stored`, the message
/// as it is now), each mention by id (see `convert_in`), and how it ended, if they change.
fn converted(id: Id, stored: &Stored, kept: &[Row], holders: &Holders) -> Option<(Vec<Row>, Outcome)> {
    let [(0, first_at, first, _), ..] = kept else {
        tracing::error!("Message {id}'s history has no first version: it is left as it is");
        return None;
    };
    // (The first version was kept as shown when its history began: at its first edit, else as files were added to the
    // message, which dated it anew.)
    let began = kept.get(1).map(|(_, at, ..)| *at).or(stored.edited_at).unwrap_or(*first_at).max(*first_at);
    let mut shown = vec![first.clone()];
    let mut texts = vec![kept_at(first, holders, began, Some(*first_at))];
    let mut outcome = Outcome::Kept;
    for (n, at, change, _) in &kept[1..] {
        let applied = delta::from_json(change).and_then(|delta| {
            // (Kept against the text before as shown at the edit, with mentions by id; or, before they were, as written.)
            let before = shown_at(&texts[texts.len() - 1], holders, *at);
            delta::apply(&before, &delta).or_else(|_| delta::apply(&shown[shown.len() - 1], &delta))
        });
        match applied {
            Ok(text) => {
                texts.push(kept_at(&text, holders, *at, None));
                shown.push(text);
            }
            Err(problem) => {
                tracing::warn!("Edit {n} of message {id} cannot be read back ({problem}): it ends its history now");
                texts.push(stored.body.clone());
                outcome = Outcome::Cut;
                break;
            }
        }
    }
    let mut rows: Vec<Row> = kept[..texts.len()]
        .iter()
        .enumerate()
        .map(|(i, (n, at, _, by_polybius))| {
            let change = if i == 0 { texts[0].clone() } else { delta::to_json(&delta::between(&texts[i - 1], &texts[i])) };
            (*n, *at, change, *by_polybius)
        })
        .collect();
    let last = texts.len() - 1;
    if outcome == Outcome::Cut {
        // (The text as of the last edit, which the lost ones led to.)
        rows[last].1 = kept[kept.len() - 1].1;
    } else if texts[last] != stored.body {
        if without_mentions(&texts[last]) == without_mentions(&stored.body) {
            stored.body.clone_into(&mut texts[last]);
            rows[last].2 =
                if last == 0 { texts[0].clone() } else { delta::to_json(&delta::between(&texts[last - 1], &texts[last])) };
        } else {
            let (n, at) = (rows[last].0 + 1, rows[last].1);
            rows.push((n, at, delta::to_json(&delta::between(&texts[last], &stored.body)), true));
            outcome = Outcome::ByPolybius;
        }
    }
    (rows != kept).then_some((rows, outcome))
}

/// The messages of the workspace whose database is `db` whose history cannot be read back (an edit that does not fit
/// the version before it), each with why: none, once their histories are sound.
pub async fn unreadable(db: &Db) -> Result<Vec<(Id, String)>, String> {
    let conn = db.conn().await;
    let read = async {
        let mut rows = conn.query("SELECT message_id, n, change FROM message_edits ORDER BY message_id, n", ()).await?;
        let mut broken = Vec::new();
        let mut last: Option<(Id, Result<String, String>)> = None;
        let close = |last: Option<(Id, Result<String, String>)>, broken: &mut Vec<(Id, String)>| {
            if let Some((id, Err(problem))) = last {
                broken.push((id, problem));
            }
        };
        while let Some(row) = rows.next().await? {
            let (id, n, change): (Id, i64, String) = (row.id(0)?, row.get(1)?, row.get(2)?);
            last = match last {
                Some((at, text)) if at == id => Some((
                    id,
                    text.and_then(|text| {
                        delta::from_json(&change)
                            .and_then(|d| delta::apply(&text, &d))
                            .map_err(|problem| format!("edit {n}: {problem}"))
                    }),
                )),
                other => {
                    close(other, &mut broken);
                    Some((id, if n == 0 { Ok(change) } else { Err("it has no first version".to_owned()) }))
                }
            };
        }
        close(last, &mut broken);
        Ok::<_, turso::Error>(broken)
    };
    read.await.map_err(|e| format!("the histories could not be read ({e})"))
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
    Path(id): Path<Named>,
) -> ApiResult<Json<MessageHistory>> {
    let id = id.id(Kind::Message);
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
    use crate::ids::c;

    /// The messages whose history's conversion fails as it is written, as a stop would leave it (taken back whole),
    /// once each time listed. (Ids of the tests' own, which no other test's messages have.)
    static FAIL: std::sync::Mutex<Vec<Id>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn fail_at(id: Id) -> turso::Result<()> {
        let mut listed = FAIL.lock().unwrap();
        match listed.iter().position(|m| *m == id) {
            Some(k) => {
                listed.remove(k);
                Err(turso::Error::Error("A stop, as a test asks.".into()))
            }
            None => Ok(()),
        }
    }

    /// A conversion cut short takes up after the last history it wrote: those written already are not read again, the
    /// others are converted, and it is done once they all are. It waits for the messages' mentions to be kept by id.
    #[tokio::test]
    async fn a_conversion_cut_short_takes_up_where_it_stopped() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-resume").await;
        let (ada, bo) = (&users[0], &users[1]);
        let b = format!("<@{}>", bo.id);
        let ids = [crate::ids::m(9_310_001), crate::ids::m(9_310_002), crate::ids::m(9_310_003)];
        // (Posted after the workspace's own messages, each at a moment of its own.)
        let posted = [2_001, 2_002, 2_003];
        {
            let conn = state.db.conn().await;
            for (id, at) in ids.into_iter().zip(posted) {
                let sql = "INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";
                conn.execute(sql, (id, c(1), ada.id, format!("{b}, fixed it."), at)).await.unwrap();
                let fix = delta::to_json(&delta::between("@bo, fix it?", "@bo, fixed it."));
                let sql = "INSERT INTO message_edits (message_id, n, at, change)
                           VALUES (?1, 0, 0, '@bo, fix it?'), (?1, 1, 1000, ?2)";
                conn.execute(sql, (id, fix)).await.unwrap();
            }
        }
        let kept = async |id: Id| {
            let message = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
            history(&state.db, &message).await.unwrap().versions().unwrap().into_iter().map(|v| v.text).collect::<Vec<_>>()
        };
        let converted = [format!("{b}, fix it?"), format!("{b}, fixed it.")];
        let setting = async |key: &str| crate::db::setting(&state.db, key).await.unwrap();
        // (Not before the messages' own mentions.)
        crate::db::set_setting(&state.db, crate::mentions::CONVERTED, None).await.unwrap();
        convert(&state).await;
        assert_eq!(setting(CONVERTED).await, None);
        assert_eq!(setting(THROUGH).await, None);
        crate::db::set_setting(&state.db, crate::mentions::CONVERTED, Some("1")).await.unwrap();
        // Stopped as it writes the second: the first is converted, and says so.
        FAIL.lock().unwrap().push(ids[1]);
        convert(&state).await;
        assert_eq!(setting(CONVERTED).await, None);
        assert_eq!(setting(THROUGH).await, Some(posted[0].to_string()));
        assert_eq!(kept(ids[0]).await, converted);
        assert_eq!(kept(ids[1]).await, ["@bo, fix it?", "@bo, fixed it."]);
        // The next takes up after it: the other two are read, the first never again.
        let holders = crate::mentions::holders(&state.accounts, &state.db).await.unwrap();
        let counted = convert_in(&state.db, &holders, false).await.unwrap();
        assert_eq!(counted, Converted { read: 2, changed: 2, by_polybius: 0, cut: 0 });
        convert(&state).await;
        for id in ids {
            assert_eq!(kept(id).await, converted, "{id}");
        }
        assert!(unreadable(&state.db).await.unwrap().is_empty());
        assert_eq!(setting(CONVERTED).await.as_deref(), Some("1"));
        assert_eq!(setting(THROUGH).await, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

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
        let (posted, _) = crate::chat::post_anchored(&state, c(1), ada, say, None).await.unwrap();
        let edit = |body: &str| {
            crate::chat::edit_message(
                State(state.clone()),
                CurrentUser(ada.clone()),
                Path(polybius_protocol::Named::Id(posted.id)),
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
        crate::chat::delete_message(State(state.clone()), CurrentUser(ada.clone()), Path(polybius_protocol::Named::Id(posted.id))).await.unwrap();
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
        let (posted, _) = crate::chat::post_anchored(&state, c(1), ada, say, None).await.unwrap();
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
            Path(polybius_protocol::Named::Id(posted.id)),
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
        crate::chat::edit_message(State(state.clone()), CurrentUser(user.clone()), Path(polybius_protocol::Named::Id(id)), form).await.unwrap().0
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
        let (posted, _) = crate::chat::post_anchored(&state, c(1), ada, say, None).await.unwrap();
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
        assert!(crate::chat::edited_after(&state.db, c(1), None, posted.created_at, since).await.unwrap().is_empty());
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
        assert!(!crate::chat::edited_after(&state.db, c(1), None, posted.created_at, since).await.unwrap().is_empty());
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
        let (posted, _) = crate::chat::post_anchored(&state, c(1), ada, say, None).await.unwrap();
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
        let (posted, _) = crate::chat::post_anchored(&state, c(1), ada, say, None).await.unwrap();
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
        let (posted, _) = crate::chat::post_anchored(&state, c(1), ada, say, None).await.unwrap();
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

    /// Inserts a message by `author` whose text as kept is `body`, posted at `posted` (or just after the newest message, if
    /// that is later: each message at a moment of its own), with the history `texts` (each
    /// version's time and text, the first's as kept, the others' as deltas from the text `bases` gives before each, or
    /// the version before): its id.
    async fn kept_before(
        state: &AppState,
        author: Id,
        body: &str,
        posted: i64,
        texts: &[(i64, &str)],
        bases: &[Option<&str>],
    ) -> Id {
        let conn = state.db.conn().await;
        let id = crate::ids::new();
        // (At `posted` itself, which its history begins at: each test's its own, never the fixture's 1, 1000 or 1001.)
        let sql = "INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";
        conn.execute(sql, (id, c(1), author, body, posted)).await.unwrap();
        for (n, (at, text)) in texts.iter().enumerate() {
            let change = match n {
                0 => (*text).to_owned(),
                _ => delta::to_json(&delta::between(bases.get(n).copied().flatten().unwrap_or(texts[n - 1].1), text)),
            };
            let sql = "INSERT INTO message_edits (message_id, n, at, change) VALUES (?1, ?2, ?3, ?4)";
            conn.execute(sql, (id, n as i64, *at, change)).await.unwrap();
        }
        id
    }

    /// The histories kept with handles are kept with mentions by id, once: each version's handles are the parties who
    /// held them then, an edit kept against the text before as shown with a handle renamed since reads back, the
    /// author's versions stay theirs, what changed around a history is Polybius's version after them, and a history
    /// that does not read back keeps what does.
    #[tokio::test]
    async fn histories_kept_with_handles_are_converted_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("message-edits-convert").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let (b, c) = (format!("<@{}>", bo.id), format!("<@{}>", cy.id));
        // Bo went by @robert until 1500, and by @bo since; Cy took @robert at 2000, and goes by it now.
        {
            let conn = state.accounts.conn().await;
            conn.execute("DELETE FROM handle_history", ()).await.unwrap();
            conn.execute(
                "INSERT INTO handle_history (user_id, handle, since, until, from_creation) VALUES
                 (?1, 'robert', 0, 1500, 1), (?1, 'bo', 1500, NULL, 0), (?2, 'cy', 0, 2000, 1), (?2, 'robert', 2000, NULL, 0)",
                (bo.id, cy.id),
            )
            .await
            .unwrap();
            state.db.conn().await.execute("UPDATE users SET username = 'robert' WHERE id = ?1", [cy.id]).await.unwrap();
        }
        let ids = [
            // (Bo mentioned in each version.)
            kept_before(
                &state,
                ada.id,
                &format!("{b}, fixed it."),
                1600,
                &[(1600, "@bo, fix it?"), (1700, "@bo, fixed it.")],
                &[],
            )
            .await,
            // (Written and edited to Bo as @robert; edited again once he was @bo, against the text as the edit's page
            // showed it, when @robert was Cy.)
            kept_before(
                &state,
                ada.id,
                &format!("{b}, done, and {c}?"),
                1100,
                &[(1100, "@robert, do it?"), (1200, "@robert, doing it?"), (2500, "@bo, done, and @robert?")],
                &[None, None, Some("@bo, doing it?")],
            )
            .await,
            // (As posted, files added since; a decision added to its text since, around its history.)
            kept_before(&state, ada.id, &format!("{b}, may I? Approved."), 1601, &[(1601, "@bo, may I?")], &[]).await,
            // (Its links followed a renamed channel since its author's last edit, around its history.)
            kept_before(
                &state,
                ada.id,
                "Please see [[#beta/a]]",
                1602,
                &[(1602, "See [[#alpha/a]]"), (1700, "Please see [[#alpha/a]]")],
                &[],
            )
            .await,
            // (Its mention, of Cy when it was written, kept as Bo's in its text since: they differ only by it.)
            kept_before(&state, ada.id, &format!("{b}, hi."), 3000, &[(3000, "@robert, hi.")], &[]).await,
        ];
        // (One whose second edit does not fit: the third is lost.)
        let broken = {
            let conn = state.db.conn().await;
            let id = crate::ids::new();
            let sql = "INSERT INTO messages (id, channel_id, author_id, body, created_at)
                       VALUES (?1, ?2, ?3, 'Three.', (SELECT COALESCE(MAX(created_at), 0) + 1 FROM messages))";
            conn.execute(sql, (id, crate::ids::c(1), ada.id)).await.unwrap();
            let one = delta::to_json(&delta::between("One.", "Two."));
            for (n, change) in [(0, "One."), (1, one.as_str()), (2, "[100]"), (3, r#"[1,"x"]"#)] {
                let sql = "INSERT INTO message_edits (message_id, n, at, change) VALUES (?1, ?2, ?3, ?4)";
                conn.execute(sql, (id, n, n * 1000, change)).await.unwrap();
            }
            id
        };
        crate::db::set_setting(&state.db, CONVERTED, None).await.unwrap();
        crate::db::set_setting(&state.db, crate::mentions::CONVERTED, Some("1")).await.unwrap();
        // Counted first (as the migration's rehearsal does), nothing written.
        let holders = crate::mentions::holders(&state.accounts, &state.db).await.unwrap();
        let counted = convert_in(&state.db, &holders, false).await.unwrap();
        assert_eq!(counted, Converted { read: 6, changed: 6, by_polybius: 2, cut: 1 });
        assert_eq!(unreadable(&state.db).await.unwrap().len(), 2, "the second and the broken one, as kept with handles");
        convert(&state).await;
        assert!(unreadable(&state.db).await.unwrap().is_empty());
        let read = async |id: Id| {
            let message = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
            let history = history(&state.db, &message).await.unwrap();
            let kept: Vec<(String, bool)> = history.versions().unwrap().into_iter().map(|v| (v.text, v.by_polybius)).collect();
            let shown = versions_of(&state, ada, id).await.unwrap();
            (kept, shown.versions.into_iter().map(|v| v.body).collect::<Vec<_>>(), history.as_posted())
        };
        let author = |text: &str| (text.to_owned(), false);
        let (kept, shown, _) = read(ids[0]).await;
        assert_eq!(kept, [author(&format!("{b}, fix it?")), author(&format!("{b}, fixed it."))]);
        assert_eq!(shown, ["@bo, fix it?", "@bo, fixed it."]);
        // Each mention is whoever held its handle then: Bo, then Cy, who holds it now; and the edit made once Bo was
        // renamed reads back.
        let (kept, shown, _) = read(ids[1]).await;
        let texts = [format!("{b}, do it?"), format!("{b}, doing it?"), format!("{b}, done, and {c}?")];
        assert_eq!(kept, texts.iter().map(|t| author(t)).collect::<Vec<_>>());
        assert_eq!(shown, ["@bo, do it?", "@bo, doing it?", "@bo, done, and @robert?"]);
        // What changed around a history is Polybius's, after its author's versions as they were.
        let (kept, _, as_posted) = read(ids[2]).await;
        assert_eq!(kept, [author(&format!("{b}, may I?")), (format!("{b}, may I? Approved."), true)]);
        assert!(as_posted, "its first version is still the text as posted");
        let (kept, _, _) = read(ids[3]).await;
        assert_eq!(
            kept,
            [author("See [[#alpha/a]]"), author("Please see [[#alpha/a]]"), ("Please see [[#beta/a]]".to_owned(), true)]
        );
        assert_eq!(read(ids[4]).await.0, [author(&format!("{b}, hi."))]);
        let (kept, _, _) = read(broken).await;
        assert_eq!(kept, [author("One."), author("Two."), author("Three.")]);
        // Once: a history still kept with handles afterwards is left as it is, and Bo renamed since changes no text.
        let late = kept_before(&state, ada.id, &format!("{b}, late."), 4000, &[(4000, "@bo, late.")], &[]).await;
        state.db.conn().await.execute("UPDATE users SET username = 'bob' WHERE id = ?1", [bo.id]).await.unwrap();
        convert(&state).await;
        assert_eq!(read(late).await.0, [author("@bo, late.")]);
        assert_eq!(read(ids[0]).await.1, ["@bob, fix it?", "@bob, fixed it."]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// What `GET /api/messages/{id}/edits` answers `user`.
    async fn versions_of(state: &AppState, user: &polybius_protocol::User, id: Id) -> ApiResult<MessageHistory> {
        versions(State(state.clone()), CurrentUser(user.clone()), Path(polybius_protocol::Named::Id(id))).await.map(|json| json.0)
    }
}
