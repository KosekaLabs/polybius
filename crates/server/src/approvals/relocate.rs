//! Moves the cards of requests posted in a channel, from before requests lived only in direct conversations, into
//! direct conversations with the agent (see `approvals`). A card still waiting goes to each person it waits on now: the
//! heads, or the leads of the channel it is about and the heads; one waiting on no one any more is settled first, as
//! outdated. A card settled goes only to the person who decided it, or, if no person did, to the person who asked for
//! the work, at the moment it was posted and read already: it is a record, not news. Each copy keeps its card's text
//! (without the mentions and the last line cards in channels had, saying who could decide them), state, decision,
//! result and request, so a request decided stays decided, and one waiting can be decided from any copy. Copies a
//! request has already in a direct conversation stay as they are. A card that began a thread, whoever replied in it,
//! stays in its channel as a plain message (its thread is kept whole), saying where its card went; any other goes, as a
//! deletion removes it. A card settled that concerns no person stays where it is, as its record.
//!
//! It runs for every workspace as Polybius starts (see `workspaces::convert`), and finds nothing left to do once done:
//! what it does is read from where the cards are, so running it again changes nothing. Each card moves as one change:
//! one that cannot is left as it was, for the next start, and the others move all the same.

use std::path::Path;

use polybius_protocol::{Id, MessageAt};

use super::{AUTHORSHIP, CHANNEL_COMMITS, asked_each, deciders_now, deciding_leads, late, settle_saying, subject};
use crate::{
    AppState,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult},
};

/// A card in a channel, as found: its message and its request.
struct InChannel {
    card: Id,
    request: Id,
}

/// A card in a channel as it is: its kind and state, its conversation, its author (the agent), its text, push
/// (Polybius's mark) and moment, the person who decided it and the person who asked for the work (people only), and
/// whether anyone replied to it in a thread (its agent and Polybius's notices included).
struct AsItIs {
    kind: String,
    state: String,
    channel: Id,
    agent: Id,
    body: String,
    push: Option<String>,
    at: i64,
    decider: Option<Id>,
    asker: Option<Id>,
    replied: bool,
}

/// What a card that stays as a plain message says of where its card went: to the people it waits on, to the person
/// who decided it, to the person who asked for the work, or (settled, concerning no person) to the direct
/// conversations its request had copies in already.
const MOVED_TO_DECIDERS: &str = "\n\n(This card moved to the direct conversations of the people it waits on.)";
const MOVED_TO_DECIDER: &str = "\n\n(This card moved to the direct conversation of the person who decided it.)";
const MOVED_TO_ASKER: &str = "\n\n(This card moved to the direct conversation of the person who asked for it.)";
const MOVED_TO_COPIES: &str = "\n\n(This card is kept in the direct conversations its request has copies in.)";

/// What a card waiting on no one any more says as it is settled.
const NO_ONE_LEFT: &str = "Outdated: no one is left who could decide it.";

/// The sentences cards in channels ended with, saying who could decide them: a copy says none of them.
const OLD_LINES: &[&str] = &[
    "Only a head can approve or deny it, in Polybius.",
    "Only an admin can approve or deny it, in Polybius.",
    "Only the admin can approve or deny it, in Polybius.",
    "Only the channel's leads and the workspace's heads can approve or deny it, in Polybius.",
];

/// What a move of the cards in channels did (see `relocate_in`).
#[derive(Debug, Default)]
pub(crate) struct Relocated {
    /// How many cards moved.
    pub moved: usize,
    /// The requests settled as outdated as they moved, waiting on no one any more: each is marked until its agent is
    /// told (see `tell_settled`).
    pub settled: Vec<Id>,
    /// The cards that could not be moved, each with why: each is left as it was, to be moved at the next start.
    pub failed: Vec<(Id, String)>,
}

/// What the move did to one card: if it went, the attachments of its thread whose files are to be deleted now that it
/// is in; and whether its request was settled first, as waiting on no one any more.
#[derive(Default, Clone)]
struct Done {
    moved: Option<Vec<Id>>,
    settled: bool,
}

/// Moves every card in a channel of the workspace's database `db` into direct conversations (`files`: where its
/// attachments are kept, for the cards that go), each card as one change: one that cannot move is logged and left as it
/// was, and the others move all the same. Answers what it did.
pub(crate) async fn relocate_in(db: &Db, files: &Path) -> ApiResult<Relocated> {
    let mut done = Relocated::default();
    for card in in_channels(db).await? {
        let (id, request) = (card.card, card.request);
        match at_once(db, card).await {
            Ok(Done { moved, settled }) => {
                if settled {
                    done.settled.push(request);
                }
                if let Some(stored) = moved {
                    crate::files::remove_stored(files, &stored).await;
                    done.moved += 1;
                }
            }
            Err(e) => {
                tracing::error!("The card {id} could not be moved into direct conversations, and stays as it was: {e}");
                done.failed.push((id, e.to_string()));
            }
        }
    }
    if done.moved > 0 {
        tracing::info!("{} card(s) moved from channels into direct conversations", done.moved);
    }
    Ok(done)
}

/// Tells the agent of each request the move settled and its agent was not told of yet (settled as it moved, waiting on
/// no one any more: see `relocate_in`) what became of it, as a decision is told (see `late::note`), woken for it, its
/// held commits' branch flagged first (see `authorship::outdated`); then unmarks it, once it is told (or no one is left
/// to tell). It runs as the workspace starts, once its sessions may (see `workspaces::start`): a start cut short before,
/// or a request that could not be read, tells them at the next.
pub(crate) async fn tell_settled(state: &AppState) {
    let untold: Vec<Id> = {
        let conn = state.db.conn().await;
        let found = async {
            let mut rows = conn.query("SELECT DISTINCT request_id FROM agent_requests WHERE untold = 1", ()).await?;
            let mut untold = Vec::new();
            while let Some(row) = rows.next().await? {
                untold.push(row.id(0)?);
            }
            Ok::<_, ApiError>(untold)
        };
        match found.await {
            Ok(untold) => untold,
            Err(e) => return tracing::error!("The requests settled as their cards moved could not be read: {e}"),
        }
    };
    for id in untold {
        if !tell_one(state, id).await {
            continue;
        }
        let conn = state.db.conn().await;
        if let Err(e) = conn.execute("UPDATE agent_requests SET untold = 0 WHERE request_id = ?1", [id]).await {
            tracing::error!("The request {id} could not be marked as told: its agent may be told it again: {e}");
        }
    }
}

/// `tell_settled`, for the request `id`. Answers whether it is done with (see `late::note`).
async fn tell_one(state: &AppState, id: Id) -> bool {
    let request = match late::kept(&state.db, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return true,
        Err(e) => {
            tracing::error!("The agent's request {id} could not be read, so it is not told it was settled: {e}");
            return false;
        }
    };
    let held = (request.kind == AUTHORSHIP || request.kind == CHANNEL_COMMITS)
        .then(|| serde_json::from_str::<crate::work::authorship::Held>(&request.summary).ok())
        .flatten();
    let told = match held {
        Some(held) => {
            crate::work::authorship::outdated(state, &held).await;
            format!(
                "Your commits held on {} in #{} (request {id}) were settled. {NO_ONE_LEFT} They stay on that branch, \
                 not brought in: leave it (never merge it yourself), and if their changes are still wanted, ask \
                 whoever asked for them.",
                held.branch, held.channel_name
            )
        }
        None => format!("Your request {id} ({}) was settled. {NO_ONE_LEFT} Nothing came of it.", request.what()),
    };
    late::note(state, id, &told, late::Wake::Yes).await
}

/// Moves `card` (see `move_card`) as one change: its copies and its removal, or nothing if a step fails. It runs apart,
/// to its end, so the one connection is never left inside an open transaction (nor when it stops half way, a panic
/// say: what it began is taken back); and before the workspace starts (see `workspaces::convert`), so nothing else
/// writes in between. Stopped as it was committing, it reads whether the card left its channel all the same: if so,
/// it answers what it did, as if it had not stopped.
async fn at_once(db: &Db, card: InChannel) -> ApiResult<Done> {
    let id = card.card;
    let run = db.clone();
    let committing: std::sync::Arc<std::sync::Mutex<Option<Done>>> = std::sync::Arc::default();
    let kept = committing.clone();
    let ran = tokio::spawn(async move {
        run.conn().await.execute("BEGIN IMMEDIATE", ()).await?;
        let done = move_card(&run, &card).await;
        let conn = run.conn().await;
        let ended = match &done {
            Ok(done) => {
                *kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done.clone());
                conn.execute("COMMIT", ()).await
            }
            Err(_) => conn.execute("ROLLBACK", ()).await,
        };
        if let Err(e) = ended {
            let _ = conn.execute("ROLLBACK", ()).await;
            done?;
            return Err(e.into());
        }
        done
    })
    .await;
    let stopped = match ran {
        Ok(done) => return done,
        Err(stopped) => stopped,
    };
    // (Whatever it began is taken back: with no transaction open, this only fails, harmlessly.)
    let _ = db.conn().await.execute("ROLLBACK", ()).await;
    let committing = committing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    match (committing, in_its_channel(db, id).await) {
        (Some(done), Ok(false)) => {
            tracing::error!("Moving the card {id} stopped as its change went in, which it did all the same: {stopped}");
            Ok(done)
        }
        (_, Err(e)) => {
            tracing::error!("Moving the card {id} stopped half way ({stopped}), and where it is now could not be read: {e}");
            Err(ApiError::Internal)
        }
        _ => {
            tracing::error!("Moving the card {id} stopped half way, and what it did was taken back: {stopped}");
            Err(ApiError::Internal)
        }
    }
}

/// Moves `card` (see the module's text): its copies, then the card itself out of its channel. Answers what it did (see
/// `Done`): nothing moved if it stays where it is.
async fn move_card(db: &Db, card: &InChannel) -> ApiResult<Done> {
    let Some(mut found) = as_it_is(db, card.card).await? else { return Ok(Done::default()) };
    let subject = subject(db, card.request, &found.kind).await?;
    let kept = subject.as_ref().map(|c| c.id);
    let mut moved_to = MOVED_TO_DECIDERS;
    let mut settled = false;
    if found.state == "pending" {
        let people = deciders_now(db, &found.kind, subject.as_ref()).await?;
        if people.is_empty() {
            tracing::warn!("The card {} waits on no one any more: it is settled as outdated", card.card);
            settled = settle_saying(db, card.request, "outdated", None, Some(NO_ONE_LEFT.to_owned()), None).await?;
            found = as_it_is(db, card.card).await?.ok_or(ApiError::Internal)?;
        } else {
            let body = format!("{}{}", cleaned(&found.body), asked_each(deciding_leads(&found.kind, subject.as_ref())));
            for person in &people {
                copy_to(db, card, &found, person.id, kept, &body, false).await?;
            }
        }
    }
    if found.state != "pending" {
        let (person, said) = match (found.decider, found.asker) {
            (Some(decider), _) => (Some(decider), MOVED_TO_DECIDER),
            (None, Some(asker)) => (Some(asker), MOVED_TO_ASKER),
            (None, None) => (None, MOVED_TO_COPIES),
        };
        moved_to = said;
        if let Some(person) = person {
            copy_to(db, card, &found, person, kept, &cleaned(&found.body), true).await?;
        }
    }
    if settled {
        // (Its agent is told once the workspace has started: see `tell_settled`.)
        let conn = db.conn().await;
        conn.execute("UPDATE agent_requests SET untold = 1 WHERE request_id = ?1", [card.request]).await?;
    }
    if !has_copies(db, card).await? {
        return Ok(Done { moved: None, settled });
    }
    // (Only now that it goes do the cards it replaced name its copies instead: one that stays is still theirs to name.)
    point_at_copies(db, card.card).await?;
    if found.replied {
        let conn = db.conn().await;
        conn.execute("UPDATE messages SET body = body || ?1 WHERE id = ?2", (moved_to, card.card)).await?;
        conn.execute("DELETE FROM agent_requests WHERE message_id = ?1", [card.card]).await?;
        return Ok(Done { moved: Some(Vec::new()), settled });
    }
    let (_, stored) = crate::chat::take_off_message(db, card.card).await?;
    Ok(Done { moved: Some(stored), settled })
}

/// Every card of a request in a conversation that is not a direct one, oldest first.
async fn in_channels(db: &Db) -> ApiResult<Vec<InChannel>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.message_id, r.request_id
             FROM agent_requests r JOIN messages m ON m.id = r.message_id JOIN channels c ON c.id = m.channel_id
             WHERE c.kind <> 'direct' ORDER BY m.created_at",
            (),
        )
        .await?;
    let mut cards = Vec::new();
    while let Some(row) = rows.next().await? {
        cards.push(InChannel { card: row.id(0)?, request: row.id(1)? });
    }
    Ok(cards)
}

/// Whether the card `card` is still in a channel, to be moved (as `in_channels` finds the cards).
async fn in_its_channel(db: &Db, card: Id) -> ApiResult<bool> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT 1 FROM agent_requests r JOIN messages m ON m.id = r.message_id JOIN channels c ON c.id = m.channel_id
             WHERE r.message_id = ?1 AND c.kind <> 'direct'",
            [card],
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

/// The card `card` as it is now, if it still is one.
async fn as_it_is(db: &Db, card: Id) -> ApiResult<Option<AsItIs>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.kind, r.state, m.channel_id, m.author_id, m.body, m.push, m.created_at,
                    (SELECT u.id FROM users u WHERE u.id = r.decided_by AND u.is_agent = 0),
                    (SELECT u.id FROM users u WHERE u.id = r.asked_by AND u.is_agent = 0),
                    EXISTS (SELECT 1 FROM messages t WHERE t.thread_root = m.id)
             FROM agent_requests r JOIN messages m ON m.id = r.message_id WHERE r.message_id = ?1",
            [card],
        )
        .await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    Ok(Some(AsItIs {
        kind: row.get(0)?,
        state: row.get(1)?,
        channel: row.id(2)?,
        agent: row.id(3)?,
        body: row.get(4)?,
        push: row.get(5)?,
        at: row.get(6)?,
        decider: row.id_if_any(7)?,
        asker: row.id_if_any(8)?,
        replied: row.get::<i64>(9)? != 0,
    }))
}

/// A card's text as its copies say it: without the mentions it began with (the people it was for, who now each have
/// their copy) and the sentence cards in channels ended with, saying who could decide them.
fn cleaned(body: &str) -> String {
    let (mut text, mentioned) = match without_mentions(body) {
        Some(rest) => (rest.to_owned(), true),
        None => (body.to_owned(), false),
    };
    for line in OLD_LINES {
        for before in ["\n", " ", ""] {
            text = text.replace(&format!("{before}{line}"), "");
        }
    }
    if !mentioned {
        return text;
    }
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// What `body` says after the mentions it begins with (`@ada, @bo: `), if it begins with some.
fn without_mentions(body: &str) -> Option<&str> {
    let mut rest = body;
    loop {
        rest = rest.strip_prefix('@')?;
        let end = rest.find([',', ':', ' ', '\n'])?;
        if end == 0 {
            return None;
        }
        rest = &rest[end..];
        match rest.strip_prefix(", ") {
            Some(next) => rest = next,
            None => return rest.strip_prefix(": "),
        }
    }
}

/// Copies `card` (`found`: as it is) into the agent's direct conversation with `person` (opened if need be), unless
/// its request has a card there already, saying `body`, with its mark and request (`subject`: the channel the request
/// is about, kept with the copy). A copy that is a record (`record`: of a request settled) is put at the moment the
/// card was posted (the first free after it: no two messages share one, see `MessageAt`), and read already by the
/// person unless something new to them comes before it; one waiting is posted now, new to them.
async fn copy_to(
    db: &Db,
    card: &InChannel,
    found: &AsItIs,
    person: Id,
    subject: Option<Id>,
    body: &str,
    record: bool,
) -> ApiResult<()> {
    let (direct, _) = crate::chat::direct_made(db, person, found.agent).await?;
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT 1 FROM agent_requests r JOIN messages m ON m.id = r.message_id WHERE r.request_id = ?1 AND m.channel_id = ?2",
            (card.request, direct.id),
        )
        .await?;
    if rows.next().await?.is_some() {
        return Ok(());
    }
    drop(rows);
    let row = crate::chat::NewRow { push: found.push.as_deref(), ..crate::chat::NewRow::new(direct.id, found.agent, body) };
    let copy = crate::chat::insert_message(&conn, row).await?;
    conn.execute(
        "INSERT INTO agent_requests (message_id, request_id, tool, action, summary, deciders, state, decided_by, created_at,
                                     decided_at, kind, agent_id, asked_by, asked_in, asked_thread, input_hash, result,
                                     replaced_by, replaces_waiting, replaced_clashed, replaced_by_clashed, channel_id)
         SELECT ?1, request_id, tool, action, summary, deciders, state, decided_by, created_at, decided_at, kind,
                agent_id, asked_by, COALESCE(NULLIF(asked_in, ''), ?2), asked_thread, input_hash, result,
                replaced_by, replaces_waiting, replaced_clashed, replaced_by_clashed, COALESCE(channel_id, ?3)
         FROM agent_requests WHERE message_id = ?4",
        (copy, found.channel, subject, card.card),
    )
    .await?;
    // (A copy whose card was replaced by one moved already names that one's copy here, if there is one.)
    let mut rows = conn
        .query(
            "SELECT r.replaced_by FROM agent_requests r WHERE r.message_id = ?1 AND r.replaced_by IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM agent_requests o WHERE o.message_id = r.replaced_by)",
            [copy],
        )
        .await?;
    let gone: Option<Id> = match rows.next().await? {
        Some(row) => Some(row.id(0)?),
        None => None,
    };
    drop(rows);
    if let Some(gone) = gone {
        point_at_copy(&conn, copy, direct.id, gone).await?;
    }
    if !record {
        return Ok(());
    }
    let at = free_after(&conn, found.at).await?;
    conn.execute("UPDATE messages SET created_at = ?1 WHERE id = ?2", (at, copy)).await?;
    let mut rows = conn
        .query(
            "SELECT EXISTS (SELECT 1 FROM messages m WHERE m.channel_id = ?1 AND m.thread_root IS NULL AND m.id <> ?2
                            AND m.author_id <> ?3 AND m.created_at < ?4
                            AND m.created_at > COALESCE((SELECT upto_at FROM reads
                                                         WHERE user_id = ?3 AND channel_id = ?1 AND thread_root = ''), 0))",
            (direct.id, copy, person, at),
        )
        .await?;
    let unread_before = match rows.next().await? {
        Some(row) => row.get::<i64>(0)? != 0,
        None => false,
    };
    drop(rows);
    drop(conn);
    if !unread_before {
        crate::reads::advance(db, person, direct.id, None, MessageAt { id: copy, at }, now()).await?;
    }
    Ok(())
}

/// The first moment after `at` no message was posted at (no two share one, see `MessageAt`), looked for a window of
/// moments at a time.
async fn free_after(conn: &turso::Connection, at: i64) -> ApiResult<i64> {
    const WINDOW: i64 = 256;
    let mut from = at;
    loop {
        let mut rows = conn
            .query(
                "SELECT created_at FROM messages WHERE created_at > ?1 AND created_at <= ?2 ORDER BY created_at",
                (from, from + WINDOW),
            )
            .await?;
        let mut taken = std::collections::BTreeSet::new();
        while let Some(row) = rows.next().await? {
            taken.insert(row.get::<i64>(0)?);
        }
        drop(rows);
        if let Some(free) = (from + 1..=from + WINDOW).find(|moment| !taken.contains(moment)) {
            return Ok(free);
        }
        from += WINDOW;
    }
}

/// Each card in a direct conversation replaced by `card` (a card in a channel, about to go) names instead the copy of
/// its request in its own conversation, or no card when that conversation has none, and its text says so. (Cards
/// still in a channel are pointed so as their copies are made, see `copy_to`.)
async fn point_at_copies(db: &Db, card: Id) -> ApiResult<()> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.message_id, m.channel_id FROM agent_requests r JOIN messages m ON m.id = r.message_id
             JOIN channels c ON c.id = m.channel_id
             WHERE r.replaced_by = ?1 AND r.message_id <> ?1 AND c.kind = 'direct'",
            [card],
        )
        .await?;
    let mut pointing: Vec<(Id, Id)> = Vec::new();
    while let Some(row) = rows.next().await? {
        pointing.push((row.id(0)?, row.id(1)?));
    }
    drop(rows);
    for (old, channel) in pointing {
        point_at_copy(&conn, old, channel, card).await?;
    }
    Ok(())
}

/// The card `old` (in the conversation `channel`), replaced by the card `gone` (moved from its channel), names instead
/// the copy in its conversation of the request `gone` began (a card in a channel was its request's first), or no card
/// when there is none there, and its text says so.
async fn point_at_copy(conn: &turso::Connection, old: Id, channel: Id, gone: Id) -> ApiResult<()> {
    let mut rows = conn
        .query(
            "SELECT r.message_id FROM agent_requests r JOIN messages m ON m.id = r.message_id
             WHERE r.request_id = ?1 AND m.channel_id = ?2 AND r.message_id <> ?1 LIMIT 1",
            (gone, channel),
        )
        .await?;
    let copy: Option<Id> = match rows.next().await? {
        Some(row) => Some(row.id(0)?),
        None => None,
    };
    drop(rows);
    let link = format!("[a newer proposal](/?m={gone})");
    let now_said = copy.map_or_else(|| "a newer proposal".to_owned(), |copy| format!("[a newer proposal](/?m={copy})"));
    conn.execute("UPDATE agent_requests SET replaced_by = ?1 WHERE message_id = ?2", (copy, old)).await?;
    conn.execute("UPDATE messages SET body = REPLACE(body, ?1, ?2) WHERE id = ?3", (link, now_said, old)).await?;
    Ok(())
}

/// Whether `card`'s request has a copy in a direct conversation (so it may go: it was copied).
async fn has_copies(db: &Db, card: &InChannel) -> ApiResult<bool> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT 1 FROM agent_requests r JOIN messages m ON m.id = r.message_id JOIN channels c ON c.id = m.channel_id
             WHERE r.request_id = ?1 AND c.kind = 'direct' AND r.message_id <> ?2 LIMIT 1",
            (card.request, card.card),
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Id, Message, User};

    use super::super::{CHANNEL_PROPOSAL, PERMISSION, PROPOSAL, REPLACED, for_viewer};
    use super::*;
    use crate::ids::{c, m, u};

    /// The cards in the conversation `channel`, as `who` sees them.
    async fn cards_in(db: &Db, channel: Id, who: &User) -> Vec<Message> {
        let mut all = crate::chat::messages_in(db, channel, None, None).await.unwrap();
        all.retain(|m| m.permission.is_some());
        for_viewer(db, &mut all, who).await.unwrap();
        all
    }

    /// Where `who` has read the conversation `channel` up to (outside threads), if anywhere.
    async fn read_upto(db: &Db, who: Id, channel: Id) -> Option<i64> {
        let conn = db.conn().await;
        let mut rows = conn
            .query("SELECT upto_at FROM reads WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ''", (who, channel))
            .await
            .unwrap();
        rows.next().await.unwrap().map(|row| row.get(0).unwrap())
    }

    /// What the query `sql`, counting rows, answers.
    async fn count_of(db: &Db, sql: &str) -> i64 {
        let conn = db.conn().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// How many messages and cards there are in all.
    async fn count(db: &Db) -> (i64, i64) {
        let conn = db.conn().await;
        let mut rows =
            conn.query("SELECT (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM agent_requests)", ()).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        (row.get::<i64>(0).unwrap(), row.get::<i64>(1).unwrap())
    }

    /// A workspace in a folder of its own named after `name`, with `rows` written in its database.
    async fn workspace(name: &str, rows: &str) -> (std::path::PathBuf, crate::AppState) {
        let data = std::env::temp_dir().join(format!("polybius-relocate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state.db.conn().await.execute_batch(rows).await.unwrap();
        (data, state)
    }

    #[test]
    fn copies_say_neither_the_mentions_nor_who_could_decide() {
        let said = "@ada, @bo: may I change AGENTS.md?\nOnly a head can approve or deny it, in Polybius.\n\nApproved by Ada.";
        assert_eq!(cleaned(said), "May I change AGENTS.md?\n\nApproved by Ada.");
        let said = "@bo: Commits held. Only the channel's leads and the workspace's heads can approve or deny it, in Polybius.";
        assert_eq!(cleaned(said), "Commits held.");
        assert_eq!(cleaned("may I? @ada said so"), "may I? @ada said so");
        assert_eq!(cleaned("@ada said so: fine"), "@ada said so: fine");
    }

    #[tokio::test]
    async fn cards_in_channels_move_to_those_they_wait_on_or_concern_once() {
        // Ada is a head, Bo leads #engine, Claude is the agent. Five cards from before, in channels: a proposal for
        // the workspace's file waiting, one for #engine's file waiting (the
        // channel it is for not kept), one Ada approved that Bo replied to in a thread, one replaced by the first, and
        // a permission denied for the agent's own work, which no person decided or asked for.
        let (data, state) = workspace(
            "moves",
            &format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{ada}', 'ada', 'Ada', 'head', 0, 1), ('{bo}', 'bo', 'Bo', 'member', 0, 2),
                        ('{k}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{ada}', 0), ('{c2}', 'channel', 'engine', '{bo}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{ada}', 0, 'member'), ('{c1}', '{bo}', 0, 'member'), ('{c1}', '{k}', 0, 'member'),
                        ('{c2}', '{bo}', 0, 'lead'), ('{c2}', '{k}', 0, 'member');
                 INSERT INTO messages (id, channel_id, author_id, body, created_at, thread_root) VALUES
                     ('{p}', '{c1}', '{k}', '@ada: may I change AGENTS.md?\nOnly a head can approve or deny it, in Polybius.', 10000, NULL),
                     ('{e}', '{c2}', '{k}', '@bo: may I change this channel''s AGENTS.md?\nOnly the channel''s leads and the workspace''s heads can approve or deny it, in Polybius.', 11000, NULL),
                     ('{d}', '{c1}', '{k}', '@ada: may I change AGENTS.md?\nOnly a head can approve or deny it, in Polybius.\n\nApproved by Ada.', 12000, NULL),
                     ('{r}', '{c1}', '{k}', '@ada: may I? Replaced by [a newer proposal](/?m={p}).', 9000, NULL),
                     ('{reply}', '{c1}', '{bo}', 'Thanks!', 13000, '{d}'),
                     ('{t}', '{c1}', '{k}', '@ada: may I run cargo? Denied.', 20000, NULL);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in, replaced_by, decided_by)
                 VALUES ('{p}', '{p}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'pending', 10, '{k}', '{bo}', '{c1}', NULL, NULL),
                        ('{e}', '{e}', '{CHANNEL_PROPOSAL}', 'AGENTS.md', 'Change', '', 'leads', 'pending', 11, '{k}', '{bo}', '{c1}', NULL, NULL),
                        ('{d}', '{d}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'allowed', 12, '{k}', '{bo}', '{c1}', NULL, '{ada}'),
                        ('{r}', '{r}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', '{REPLACED}', 9, '{k}', '{ada}', '{c1}', '{p}', NULL),
                        ('{t}', '{t}', '{PERMISSION}', 'Bash', 'cargo', '', 'heads', 'denied', 20, '{k}', '{k}', '{c1}', NULL, NULL);
                 INSERT INTO instructions_proposals (request_id, base, content) VALUES ('{e}', NULL, 'Test with cargo.');",
                ada = u(1),
                bo = u(2),
                k = u(3),
                c1 = c(1),
                c2 = c(2),
                p = m(10),
                e = m(11),
                d = m(12),
                r = m(13),
                reply = m(14),
                t = m(15),
            ),
        )
        .await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let files = state.layout.files();
        assert_eq!(relocate_in(&state.db, &files).await.unwrap().moved, 4);

        // Ada's conversation with the agent holds, by the agent, each its request still: the replaced card she asked
        // for and the one she approved, at the moments they were posted, read already; then the two waiting on her,
        // new to her. Bo's holds only #engine's card, waiting on him: not the one he asked for, which Ada decided.
        let adas = crate::chat::direct_of(&state.db, claude.id, ada.id).await.unwrap().unwrap().id;
        let bos = crate::chat::direct_of(&state.db, claude.id, bo.id).await.unwrap().unwrap().id;
        let in_adas = cards_in(&state.db, adas, &ada).await;
        let requests = |cards: &[Message]| cards.iter().map(|m| m.permission.as_ref().unwrap().id).collect::<Vec<_>>();
        assert_eq!(requests(&in_adas), [m(13), m(12), m(10), m(11)]);
        assert!(in_adas.iter().all(|m| m.author_id == claude.id));
        let states = in_adas.iter().map(|m| m.permission.as_ref().unwrap().state.clone()).collect::<Vec<_>>();
        assert_eq!(states, [REPLACED, "allowed", "pending", "pending"]);
        let at = |id| crate::chat::position_of(&state.db, id);
        assert_eq!((at(in_adas[0].id).await.unwrap(), at(in_adas[1].id).await.unwrap()), (Some(9001), Some(12001)));
        assert_eq!(read_upto(&state.db, ada.id, adas).await, Some(12001));
        assert!(in_adas[2].permission.as_ref().unwrap().may_decide && in_adas[3].permission.as_ref().unwrap().may_decide);
        let in_bos = cards_in(&state.db, bos, &bo).await;
        assert_eq!(requests(&in_bos), [m(11)]);
        assert!(in_bos[0].permission.as_ref().unwrap().may_decide);
        assert_eq!(in_bos[0].permission.as_ref().unwrap().targets, ["Bo", "Ada"]);
        // The copies say neither the mentions nor who could decide, the old way; those waiting say who is asked now.
        assert_eq!(in_adas[1].body, "May I change AGENTS.md?\n\nApproved by Ada.");
        assert_eq!(
            in_adas[2].body,
            "May I change AGENTS.md?\nEvery head is asked, each here: whoever decides first decides for all."
        );
        assert_eq!(
            in_bos[0].body,
            "May I change this channel's AGENTS.md?\n\
             #engine's leads and the workspace's heads are asked, each here: whoever decides first decides for all."
        );
        // The replaced one names the copy in Ada's own conversation.
        let replaced = in_adas[0].permission.as_ref().unwrap();
        assert_eq!(replaced.replaced_by, Some(in_adas[2].id));
        assert!(in_adas[0].body.ends_with(&format!("Replaced by [a newer proposal](/?m={}).", in_adas[2].id)));

        // In the channels, only the permission no person decided or asked for is left, as its record; the card Bo
        // replied to stays, as a plain message saying where its card went.
        assert_eq!(requests(&cards_in(&state.db, c(1), &ada).await), [m(15)]);
        assert!(cards_in(&state.db, c(2), &ada).await.is_empty());
        for gone in [m(10), m(11), m(13)] {
            assert!(crate::chat::message_by_id(&state.db, gone).await.unwrap().is_none());
        }
        let kept = crate::chat::message_by_id(&state.db, m(12)).await.unwrap().unwrap();
        assert!(kept.permission.is_none() && kept.body.ends_with(MOVED_TO_DECIDER), "{}", kept.body);
        assert!(crate::chat::message_by_id(&state.db, m(14)).await.unwrap().is_some());
        // A link to a card that went opens the copy of whoever follows it.
        let open = |who: &User, id: Id| {
            let (state, who) = (state.clone(), who.clone());
            async move {
                let named = axum::extract::Path(polybius_protocol::Named::Id(id));
                crate::chat::get_message(axum::extract::State(state), crate::auth::CurrentUser(who), named).await.map(|m| m.0.id)
            }
        };
        assert_eq!(open(&ada, m(11)).await.unwrap(), in_adas[3].id);
        assert_eq!(open(&bo, m(11)).await.unwrap(), in_bos[0].id);
        assert!(open(&bo, m(10)).await.is_err(), "Bo has no copy of the heads' proposal");
        // The request whose first card went is found by its id, and decided from its copy.
        let found = super::super::resolve(&state.db, m(11)).await.unwrap().unwrap();
        assert_eq!(found.request, m(11));
        let decided = super::super::decide_with(&state, &bo, in_bos[0].id, false).await.unwrap().0;
        assert_eq!((decided.state.as_str(), decided.decided_by.as_deref()), ("denied", Some("Bo")));
        assert_eq!(cards_in(&state.db, adas, &ada).await[3].permission.as_ref().unwrap().state, "denied");

        // Once done, there is nothing left to do.
        let before = count(&state.db).await;
        assert_eq!(relocate_in(&state.db, &files).await.unwrap().moved, 0);
        assert_eq!(count(&state.db).await, before);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_card_waiting_on_no_one_is_settled_and_goes_to_the_person_who_asked() {
        // No head: Bo asked for a change of the workspace's file, and its card waits in #general on no one.
        let (data, state) = workspace(
            "no-one",
            &format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{bo}', 'bo', 'Bo', 'member', 0, 2), ('{k}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{bo}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{bo}', 0, 'member'), ('{c1}', '{k}', 0, 'member');
                 INSERT INTO messages (id, channel_id, author_id, body, created_at, thread_root)
                 VALUES ('{p}', '{c1}', '{k}', 'May I change AGENTS.md?', 5000, NULL);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in)
                 VALUES ('{p}', '{p}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'pending', 5, '{k}', '{bo}', '{c1}');",
                bo = u(2),
                k = u(3),
                c1 = c(1),
                p = m(10),
            ),
        )
        .await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (bo, claude) = (users[0].clone(), users[1].clone());
        let done = relocate_in(&state.db, &state.layout.files()).await.unwrap();
        assert_eq!((done.moved, done.settled.as_slice()), (1, [m(10)].as_slice()));

        // It is settled, outdated, and its record is in Bo's conversation with the agent, where it was posted, read.
        let bos = crate::chat::direct_of(&state.db, claude.id, bo.id).await.unwrap().unwrap().id;
        let in_bos = cards_in(&state.db, bos, &bo).await;
        assert_eq!(in_bos.len(), 1);
        let card = in_bos[0].permission.as_ref().unwrap();
        assert_eq!((card.id, card.state.as_str(), card.may_decide), (m(10), "outdated", false));
        assert_eq!(in_bos[0].body, format!("May I change AGENTS.md?\n\n{NO_ONE_LEFT}"));
        assert_eq!(crate::chat::position_of(&state.db, in_bos[0].id).await.unwrap(), Some(5001));
        assert_eq!(read_upto(&state.db, bo.id, bos).await, Some(5001));
        assert!(crate::chat::message_by_id(&state.db, m(10)).await.unwrap().is_none());
        // Once the workspace has started, the agent is told, where the work was asked, woken for it.
        tell_settled(&state).await;
        let told = late::told_in_tests()
            .iter()
            .find(|t| t.said.contains(&format!("request {}", m(10))) && t.said.contains(NO_ONE_LEFT))
            .cloned()
            .expect("the agent is told its request was settled");
        assert_eq!((told.agent, told.place, told.wake), (claude.id, (c(1), None), late::Wake::Yes));
        assert!(told.said.starts_with(&format!("Your request {} (change) was settled.", m(10))), "{}", told.said);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn held_commits_settled_as_they_move_are_flagged_and_their_agent_told_once() {
        // No head: commits the agent made for Bo wait in #general on its branch, held for their authorship.
        let held = crate::work::authorship::Held {
            channel: c(1),
            channel_name: "general".into(),
            branch: "claude/held".into(),
            tip: "0".repeat(40),
            base: "1".repeat(40),
            landing: "main".into(),
            asked_by: "Bo".into(),
            asked: Some("Bo".into()),
            author: None,
            agent: u(3),
            place: None,
            attributed_to: vec!["Dee".into()],
            commits: Vec::new(),
            others: 0,
            unknown: Vec::new(),
            unknown_asked: Vec::new(),
            not_allowed: Vec::new(),
            instructions: Vec::new(),
            ahead: Vec::new(),
            outcome: None,
        };
        let summary = serde_json::to_string(&held).unwrap().replace('\'', "''");
        let (data, state) = workspace(
            "held",
            &format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{bo}', 'bo', 'Bo', 'member', 0, 2), ('{k}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{bo}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{bo}', 0, 'member'), ('{c1}', '{k}', 0, 'member');
                 INSERT INTO messages (id, channel_id, author_id, body, created_at, thread_root)
                 VALUES ('{h}', '{c1}', '{k}', 'Commits held.', 5000, NULL);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in)
                 VALUES ('{h}', '{h}', '{AUTHORSHIP}', 'git', 'Bring in commits', '{summary}', 'heads', 'pending', 5, '{k}',
                         '{bo}', '{c1}');
                 INSERT INTO agent_branches (channel_id, branch, why, files, created_at)
                 VALUES ('{c1}', 'claude/held', 'authorship', '', 0);",
                bo = u(2),
                k = u(3),
                c1 = c(1),
                h = m(20),
            ),
        )
        .await;
        let claude = crate::auth::all_users(&state.db).await.unwrap()[1].clone();
        let done = relocate_in(&state.db, &state.layout.files()).await.unwrap();
        assert_eq!(done.settled, [m(20)]);
        let untold = || count_of(&state.db, "SELECT COUNT(*) FROM agent_requests WHERE untold = 1");
        assert_eq!(untold().await, 1, "its record is marked until its agent is told");

        // As the workspace starts, its branch is flagged as settled, and the agent told to leave it.
        tell_settled(&state).await;
        let why = count_of(&state.db, "SELECT COUNT(*) FROM agent_branches WHERE why = 'authorship-outdated'");
        assert_eq!(why.await, 1);
        let told_of_it = || {
            late::told_in_tests()
                .iter()
                .filter(|t| t.said.contains(&format!("request {}", m(20))) && t.said.contains(NO_ONE_LEFT))
                .cloned()
                .collect::<Vec<_>>()
        };
        let told = told_of_it();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].agent, claude.id);
        assert!(told[0].said.starts_with("Your commits held on claude/held in #general"), "{}", told[0].said);
        // Told, it is no longer marked: the next start tells it nothing again.
        assert_eq!(untold().await, 0);
        tell_settled(&state).await;
        assert_eq!(told_of_it().len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_card_that_cannot_move_is_left_whole_and_the_others_move_threads_kept() {
        // Ada is a head. In #general, a proposal waits on her; one she approved began a thread only the agent replied
        // in. The first cannot move: while the moves run, the earlier versions of edited messages are not where they
        // are kept, and it would take its own off as it goes.
        let (data, state) = workspace(
            "fails",
            &format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{ada}', 'ada', 'Ada', 'head', 0, 1), ('{k}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'general', '{ada}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{ada}', 0, 'member'), ('{c1}', '{k}', 0, 'member');
                 INSERT INTO messages (id, channel_id, author_id, body, created_at, thread_root) VALUES
                     ('{p}', '{c1}', '{k}', 'May I change AGENTS.md?', 10000, NULL),
                     ('{d}', '{c1}', '{k}', 'May I change AGENTS.md?\n\nApproved by Ada.', 11000, NULL),
                     ('{reply}', '{c1}', '{k}', 'Done: it is committed.', 12000, '{d}');
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in, decided_by)
                 VALUES ('{p}', '{p}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'pending', 10, '{k}', '{ada}', '{c1}', NULL),
                        ('{d}', '{d}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'allowed', 11, '{k}', '{ada}', '{c1}', '{ada}');",
                ada = u(1),
                k = u(3),
                c1 = c(1),
                p = m(10),
                d = m(11),
                reply = m(12),
            ),
        )
        .await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, claude) = (users[0].clone(), users[1].clone());
        let moves = || async {
            let away = |from: &str, to: &str| format!("ALTER TABLE {from} RENAME TO {to}");
            state.db.conn().await.execute(away("message_edits", "edits_away"), ()).await.unwrap();
            let done = relocate_in(&state.db, &state.layout.files()).await.unwrap();
            state.db.conn().await.execute(away("edits_away", "message_edits"), ()).await.unwrap();
            done
        };
        let done = moves().await;
        assert_eq!((done.moved, done.failed.len()), (1, 1));
        assert_eq!(done.failed[0].0, m(10));

        // The one that could not move is as it was, and none of its copies is left: Ada's conversation with the agent
        // holds only the record of the one she approved.
        let waiting = cards_in(&state.db, c(1), &ada).await;
        assert_eq!(waiting.len(), 1);
        assert_eq!((waiting[0].id, waiting[0].permission.as_ref().unwrap().state.as_str()), (m(10), "pending"));
        let adas = crate::chat::direct_of(&state.db, claude.id, ada.id).await.unwrap().unwrap().id;
        let in_adas = cards_in(&state.db, adas, &ada).await;
        assert_eq!(in_adas.len(), 1);
        assert_eq!(in_adas[0].permission.as_ref().unwrap().id, m(11));
        // The one the agent alone replied to stays, a plain message saying where its card went, its thread whole.
        let kept = crate::chat::message_by_id(&state.db, m(11)).await.unwrap().unwrap();
        assert!(kept.permission.is_none() && kept.body.ends_with(MOVED_TO_DECIDER), "{}", kept.body);
        assert!(crate::chat::message_by_id(&state.db, m(12)).await.unwrap().is_some());

        // Nothing is left half done: the next start tries the one left again, and changes nothing else.
        let before = count(&state.db).await;
        assert_eq!(before, (4, 2));
        let again = moves().await;
        assert_eq!((again.moved, again.failed.len()), (0, 1));
        assert_eq!(count(&state.db).await, before);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_card_that_stays_as_its_record_is_still_named_by_the_cards_it_replaced() {
        // A permission no person decided or asked for, in #general, replaced a proposal whose card is in Ada's
        // conversation with the agent already. It concerns no person, so it stays where it is, as its record.
        let (data, state) = workspace(
            "stays",
            &format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{ada}', 'ada', 'Ada', 'head', 0, 1), ('{k}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{ada}', 0), ('{dm}', 'direct', '', '{ada}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{ada}', 0, 'member'), ('{c1}', '{k}', 0, 'member'),
                        ('{dm}', '{ada}', 0, 'member'), ('{dm}', '{k}', 0, 'member');
                 INSERT INTO messages (id, channel_id, author_id, body, created_at, thread_root) VALUES
                     ('{r}', '{dm}', '{k}', 'May I? Replaced by [a newer proposal](/?m={t}).', 9000, NULL),
                     ('{t}', '{c1}', '{k}', 'May I run cargo? Denied.', 10000, NULL);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in, replaced_by, decided_by)
                 VALUES ('{r}', '{r}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', '{REPLACED}', 9, '{k}', '{ada}', '{dm}', '{t}', NULL),
                        ('{t}', '{t}', '{PERMISSION}', 'Bash', 'cargo', '', 'heads', 'denied', 10, '{k}', '{k}', '{c1}', NULL, NULL);",
                ada = u(1),
                k = u(3),
                c1 = c(1),
                dm = c(2),
                r = m(10),
                t = m(11),
            ),
        )
        .await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let ada = users[0].clone();
        let done = relocate_in(&state.db, &state.layout.files()).await.unwrap();
        assert_eq!((done.moved, done.failed.len()), (0, 0));
        assert_eq!(cards_in(&state.db, c(1), &ada).await.len(), 1);
        let replaced = &cards_in(&state.db, c(2), &ada).await[0];
        assert_eq!(replaced.permission.as_ref().unwrap().replaced_by, Some(m(11)));
        assert!(replaced.body.ends_with(&format!("Replaced by [a newer proposal](/?m={}).", m(11))), "{}", replaced.body);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
