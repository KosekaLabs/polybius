//! Moves the cards of requests posted in a channel, from before requests lived only in direct conversations, into
//! direct conversations with the agent (see `approvals`). A card still waiting goes to each person it waits on now: the
//! heads, or the leads of the channel it is about and the heads; one waiting on no one any more is settled first, as
//! outdated. A card settled goes only to the person who decided it, or, if no person did, to the person who asked for
//! the work, at the moment it was posted and read already: it is a record, not news. Each copy keeps its card's text
//! (without the mentions and the last line cards in channels had, saying who could decide them), state, decision,
//! result and request, so a request decided stays decided, and one waiting can be decided from any copy. Copies a
//! request has already in a direct conversation stay as they are. A card that began a thread others replied in stays
//! in its channel as a plain message (their words are theirs), saying where its card went; any other goes, as a
//! deletion removes it. A card settled that concerns no person stays where it is, as its record.
//!
//! It runs for every workspace as Polybius starts (see `workspaces::convert`), and finds nothing left to do once done:
//! what it does is read from where the cards are, so running it again changes nothing.

use std::path::Path;

use polybius_protocol::{Id, MessageAt};

use super::{asked_each, deciders_now, deciding_leads, settle_saying, subject};
use crate::{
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
/// whether others replied to it in a thread.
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

/// Moves every card in a channel of the workspace's database `db` into direct conversations (`files`: where its
/// attachments are kept, for the cards that go), each card as one change. Answers how many cards moved.
pub(crate) async fn relocate_in(db: &Db, files: &Path) -> ApiResult<usize> {
    let mut moved = 0;
    for card in in_channels(db).await? {
        if let Some(stored) = at_once(db, card).await? {
            crate::files::remove_stored(files, &stored).await;
            moved += 1;
        }
    }
    if moved > 0 {
        tracing::info!("{moved} card(s) moved from channels into direct conversations");
    }
    Ok(moved)
}

/// Moves `card` (see `move_card`) as one change: its copies and its removal, or nothing if a step fails. It runs apart,
/// to its end, so the one connection is never left inside an open transaction; and before the workspace starts (see
/// `workspaces::convert`), so nothing else writes in between. Answers, if it moved, the attachments whose files are to
/// be deleted now that it is in.
async fn at_once(db: &Db, card: InChannel) -> ApiResult<Option<Vec<Id>>> {
    let db = db.clone();
    tokio::spawn(async move {
        db.conn().await.execute("BEGIN IMMEDIATE", ()).await?;
        let moved = move_card(&db, &card).await;
        let conn = db.conn().await;
        let ended = match &moved {
            Ok(_) => conn.execute("COMMIT", ()).await,
            Err(_) => conn.execute("ROLLBACK", ()).await,
        };
        if let Err(e) = ended {
            let _ = conn.execute("ROLLBACK", ()).await;
            moved?;
            return Err(e.into());
        }
        moved
    })
    .await
    .map_err(|_| ApiError::Internal)?
}

/// Moves `card` (see the module's text): its copies, then the card itself out of its channel. Answers, if it moved,
/// the attachments of its thread whose files are to be deleted; none if it stays where it is.
async fn move_card(db: &Db, card: &InChannel) -> ApiResult<Option<Vec<Id>>> {
    let Some(mut found) = as_it_is(db, card.card).await? else { return Ok(None) };
    let subject = subject(db, card.request, &found.kind).await?;
    let kept = subject.as_ref().map(|c| c.id);
    let mut moved_to = MOVED_TO_DECIDERS;
    if found.state == "pending" {
        let people = deciders_now(db, &found.kind, subject.as_ref()).await?;
        if people.is_empty() {
            tracing::warn!("The card {} waits on no one any more: it is settled as outdated", card.card);
            settle_saying(db, card.request, "outdated", None, Some(NO_ONE_LEFT.to_owned()), None).await?;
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
    point_at_copies(db, card.card).await?;
    if !has_copies(db, card).await? {
        return Ok(None);
    }
    if found.replied {
        let conn = db.conn().await;
        conn.execute("UPDATE messages SET body = body || ?1 WHERE id = ?2", (moved_to, card.card)).await?;
        conn.execute("DELETE FROM agent_requests WHERE message_id = ?1", [card.card]).await?;
        return Ok(Some(Vec::new()));
    }
    let (_, stored) = crate::chat::take_off_message(db, card.card).await?;
    Ok(Some(stored))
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

/// The card `card` as it is now, if it still is one.
async fn as_it_is(db: &Db, card: Id) -> ApiResult<Option<AsItIs>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.kind, r.state, m.channel_id, m.author_id, m.body, m.push, m.created_at,
                    (SELECT u.id FROM users u WHERE u.id = r.decided_by AND u.is_agent = 0),
                    (SELECT u.id FROM users u WHERE u.id = r.asked_by AND u.is_agent = 0),
                    EXISTS (SELECT 1 FROM messages t WHERE t.thread_root = m.id AND t.author_id <> m.author_id)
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
        assert_eq!(relocate_in(&state.db, &files).await.unwrap(), 4);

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
        assert_eq!(relocate_in(&state.db, &files).await.unwrap(), 0);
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
        assert_eq!(relocate_in(&state.db, &state.layout.files()).await.unwrap(), 1);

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
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
