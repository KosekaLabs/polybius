//! Moves the cards of requests posted in a channel, from before requests lived only in direct conversations, into the
//! agent's direct conversation with each person the request waits on now (see `approvals`): the heads, or the leads of
//! the channel it is about and the heads. Each copy keeps its card's text, state, decision, result and request, so a
//! request decided stays decided, and one waiting can be decided from any copy. Copies a request has already in a
//! direct conversation stay as they are. A card that began a thread others replied in stays in its channel as a plain
//! message (their words are theirs), saying where its card went; any other goes, as a deletion removes it.
//!
//! It runs for every workspace as Polybius starts (see `workspaces::convert`), and finds nothing left to do once done:
//! what it does is read from where the cards are, so running it again changes nothing.

use polybius_protocol::{Id, MessageAt};

use super::{deciders_now, subject};
use crate::{
    db::{Db, RowIds, now},
    error::ApiResult,
};

/// A card in a channel: its message, its request and kind, its conversation, its author (the agent), its text and
/// push (Polybius's mark), and whether others replied to it in a thread.
struct InChannel {
    card: Id,
    request: Id,
    kind: String,
    channel: Id,
    agent: Id,
    body: String,
    push: Option<String>,
    replied: bool,
}

/// What a card that stays as a plain message says of where its card went.
const MOVED: &str = "\n\n(This card moved to the direct conversations of the people it waits on.)";

/// Moves every card in a channel of the workspace's database `db` into direct conversations (`files`: where its
/// attachments are kept, for the cards that go). Answers how many cards moved.
pub(crate) async fn relocate_in(db: &Db, files: &std::path::Path) -> ApiResult<usize> {
    let cards = in_channels(db).await?;
    let mut moved = 0;
    for card in &cards {
        let subject = subject(db, card.request, &card.kind).await?;
        let people = deciders_now(db, &card.kind, subject.as_ref()).await?;
        if people.is_empty() {
            tracing::warn!("The card {} stays in its channel: no one could be asked now", card.card);
            continue;
        }
        for person in &people {
            copy_to(db, card, person.id, subject.as_ref().map(|c| c.id)).await?;
        }
        moved += 1;
    }
    // (Once every card has its copies: a proposal replaced by one in a channel names the copy in its own conversation.)
    for card in &cards {
        point_at_copies(db, card.card).await?;
    }
    for card in &cards {
        if !has_copies(db, card).await? {
            continue;
        }
        if card.replied {
            let conn = db.conn().await;
            conn.execute("DELETE FROM agent_requests WHERE message_id = ?1", [card.card]).await?;
            conn.execute("UPDATE messages SET body = body || ?1 WHERE id = ?2", (MOVED, card.card)).await?;
        } else {
            crate::chat::remove_message(db, files, card.card).await?;
        }
    }
    if moved > 0 {
        tracing::info!("{moved} card(s) moved from channels into direct conversations");
    }
    Ok(moved)
}

/// Every card of a request in a conversation that is not a direct one, oldest first.
async fn in_channels(db: &Db) -> ApiResult<Vec<InChannel>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.message_id, r.request_id, r.kind, m.channel_id, m.author_id, m.body, m.push,
                    EXISTS (SELECT 1 FROM messages t WHERE t.thread_root = m.id AND t.author_id <> m.author_id)
             FROM agent_requests r JOIN messages m ON m.id = r.message_id JOIN channels c ON c.id = m.channel_id
             WHERE c.kind <> 'direct' ORDER BY m.created_at",
            (),
        )
        .await?;
    let mut cards = Vec::new();
    while let Some(row) = rows.next().await? {
        cards.push(InChannel {
            card: row.id(0)?,
            request: row.id(1)?,
            kind: row.get(2)?,
            channel: row.id(3)?,
            agent: row.id(4)?,
            body: row.get(5)?,
            push: row.get(6)?,
            replied: row.get::<i64>(7)? != 0,
        });
    }
    Ok(cards)
}

/// Copies `card` into the agent's direct conversation with `person` (opened if need be), unless its request has a card
/// there already: same text, mark and request, as it stands (`subject`: the channel the request is about, kept with the
/// copy). A copy already decided, posted where the person had read everything, leaves them caught up.
async fn copy_to(db: &Db, card: &InChannel, person: Id, subject: Option<Id>) -> ApiResult<()> {
    let (direct, _) = crate::chat::direct_made(db, person, card.agent).await?;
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
    let mut rows = conn
        .query(
            "SELECT COALESCE((SELECT MAX(created_at) FROM messages WHERE channel_id = ?1 AND thread_root IS NULL), 0),
                    COALESCE((SELECT upto_at FROM reads WHERE user_id = ?2 AND channel_id = ?1 AND thread_root = ''), 0),
                    (SELECT state FROM agent_requests WHERE message_id = ?3)",
            (direct.id, person, card.card),
        )
        .await?;
    let Some(row) = rows.next().await? else { return Ok(()) };
    let (newest, read, state): (i64, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
    drop(rows);
    let row = crate::chat::NewRow { push: card.push.as_deref(), ..crate::chat::NewRow::new(direct.id, card.agent, &card.body) };
    let copy = crate::chat::insert_message(&conn, row).await?;
    conn.execute(
        "INSERT INTO agent_requests (message_id, request_id, tool, action, summary, deciders, state, decided_by, created_at,
                                     decided_at, kind, agent_id, asked_by, asked_in, asked_thread, input_hash, result,
                                     replaced_by, replaces_waiting, replaced_clashed, replaced_by_clashed, channel_id)
         SELECT ?1, request_id, tool, action, summary, deciders, state, decided_by, created_at, decided_at, kind,
                COALESCE(agent_id, ?2), asked_by, COALESCE(NULLIF(asked_in, ''), ?3), asked_thread, input_hash, result,
                replaced_by, replaces_waiting, replaced_clashed, replaced_by_clashed, COALESCE(channel_id, ?4)
         FROM agent_requests WHERE message_id = ?5",
        (copy, card.agent, card.channel, subject, card.card),
    )
    .await?;
    if state != "pending" && read >= newest {
        let mut rows = conn.query("SELECT created_at FROM messages WHERE id = ?1", [copy]).await?;
        let at: Option<i64> = match rows.next().await? {
            Some(row) => Some(row.get(0)?),
            None => None,
        };
        drop(rows);
        drop(conn);
        if let Some(at) = at {
            crate::reads::advance(db, person, direct.id, None, MessageAt { id: copy, at }, now()).await?;
        }
    }
    Ok(())
}

/// Each card replaced by `card` (a card in a channel, about to go) names instead the copy of its request in its own
/// conversation, or no card when that conversation has none, and its text says so.
async fn point_at_copies(db: &Db, card: Id) -> ApiResult<()> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.message_id, m.channel_id, (SELECT request_id FROM agent_requests WHERE message_id = ?1)
             FROM agent_requests r JOIN messages m ON m.id = r.message_id WHERE r.replaced_by = ?1 AND r.message_id <> ?1",
            [card],
        )
        .await?;
    let mut pointing: Vec<(Id, Id, Id)> = Vec::new();
    while let Some(row) = rows.next().await? {
        pointing.push((row.id(0)?, row.id(1)?, row.id(2)?));
    }
    drop(rows);
    for (old, channel, request) in pointing {
        let mut rows = conn
            .query(
                "SELECT r.message_id FROM agent_requests r JOIN messages m ON m.id = r.message_id
                 WHERE r.request_id = ?1 AND m.channel_id = ?2 AND r.message_id <> ?3 LIMIT 1",
                (request, channel, card),
            )
            .await?;
        let copy: Option<Id> = match rows.next().await? {
            Some(row) => Some(row.id(0)?),
            None => None,
        };
        drop(rows);
        let link = format!("[a newer proposal](/?m={card})");
        let now_said = copy.map_or_else(|| "a newer proposal".to_owned(), |copy| format!("[a newer proposal](/?m={copy})"));
        conn.execute("UPDATE agent_requests SET replaced_by = ?1 WHERE message_id = ?2", (copy, old)).await?;
        conn.execute("UPDATE messages SET body = REPLACE(body, ?1, ?2) WHERE id = ?3", (link, now_said, old)).await?;
    }
    Ok(())
}

/// Whether `card`'s request has a copy outside the channel it is in now (so it may go: it was copied).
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

    use super::super::{CHANNEL_PROPOSAL, PROPOSAL, REPLACED, for_viewer};
    use super::*;
    use crate::ids::{c, m, u};

    /// The cards in the conversation `channel`, as `who` sees them.
    async fn cards_in(db: &Db, channel: Id, who: &User) -> Vec<Message> {
        let mut all = crate::chat::messages_in(db, channel, None, None).await.unwrap();
        all.retain(|m| m.permission.is_some());
        for_viewer(db, &mut all, who).await.unwrap();
        all
    }

    #[tokio::test]
    async fn cards_in_channels_move_to_the_direct_conversations_of_those_they_wait_on_once() {
        let data = std::env::temp_dir().join(format!("polybius-relocate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        // Ada is a head, Bo leads #engine, Claude is the agent. Four cards from before, in channels: a proposal for the
        // workspace's file waiting (its agent not kept, as in the oldest), one for #engine's file waiting (the channel
        // it is for not kept), one decided that Bo replied to in a thread, and one replaced by the first.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{ada}', 'ada', 'Ada', 'head', 0, 1), ('{bo}', 'bo', 'Bo', 'member', 0, 2),
                        ('{k}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{ada}', 0), ('{c2}', 'channel', 'engine', '{bo}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES ('{c1}', '{ada}', 0, 'member'), ('{c1}', '{bo}', 0, 'member'), ('{c1}', '{k}', 0, 'member'),
                        ('{c2}', '{bo}', 0, 'lead'), ('{c2}', '{k}', 0, 'member');
                 INSERT INTO messages (id, channel_id, author_id, body, created_at, thread_root) VALUES
                     ('{p}', '{c1}', '{k}', '@ada: may I change AGENTS.md?', 10, NULL),
                     ('{e}', '{c2}', '{k}', '@bo: may I change this channel''s AGENTS.md?', 11, NULL),
                     ('{d}', '{c1}', '{k}', '@ada: may I change AGENTS.md? Approved by Ada.', 12, NULL),
                     ('{r}', '{c1}', '{k}', '@ada: may I? Replaced by [a newer proposal](/?m={p}).', 9, NULL),
                     ('{reply}', '{c1}', '{bo}', 'Thanks!', 13, '{d}');
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in, replaced_by)
                 VALUES ('{p}', '{p}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'pending', 10, NULL, '{bo}', '{c1}', NULL),
                        ('{e}', '{e}', '{CHANNEL_PROPOSAL}', 'AGENTS.md', 'Change', '', 'leads', 'pending', 11, '{k}', '{bo}', '{c1}', NULL),
                        ('{d}', '{d}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', 'allowed', 12, '{k}', '{bo}', '{c1}', NULL),
                        ('{r}', '{r}', '{PROPOSAL}', 'AGENTS.md', 'Change', '', 'heads', '{REPLACED}', 9, '{k}', '{bo}', '{c1}', '{p}');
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
            ))
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let files = state.layout.files();
        assert_eq!(relocate_in(&state.db, &files).await.unwrap(), 4);

        // The heads' cards are in Ada's conversation with the agent, by the agent, each its request still; #engine's in
        // Bo's and in Ada's.
        let adas = crate::chat::direct_of(&state.db, claude.id, ada.id).await.unwrap().unwrap().id;
        let bos = crate::chat::direct_of(&state.db, claude.id, bo.id).await.unwrap().unwrap().id;
        let in_adas = cards_in(&state.db, adas, &ada).await;
        let requests = |cards: &[Message]| cards.iter().map(|m| m.permission.as_ref().unwrap().id).collect::<Vec<_>>();
        assert_eq!(requests(&in_adas), [m(13), m(10), m(11), m(12)]);
        assert!(in_adas.iter().all(|m| m.author_id == claude.id));
        let states = in_adas.iter().map(|m| m.permission.as_ref().unwrap().state.clone()).collect::<Vec<_>>();
        assert_eq!(states, [REPLACED, "pending", "pending", "allowed"]);
        assert!(in_adas[1].permission.as_ref().unwrap().may_decide && in_adas[2].permission.as_ref().unwrap().may_decide);
        let in_bos = cards_in(&state.db, bos, &bo).await;
        assert_eq!(requests(&in_bos), [m(11)]);
        assert!(in_bos[0].permission.as_ref().unwrap().may_decide);
        assert_eq!(in_bos[0].permission.as_ref().unwrap().targets, ["Bo", "Ada"]);
        // The replaced one names the copy in Ada's own conversation.
        let replaced = in_adas[0].permission.as_ref().unwrap();
        assert_eq!(replaced.replaced_by, Some(in_adas[1].id));
        assert!(in_adas[0].body.ends_with(&format!("Replaced by [a newer proposal](/?m={}).", in_adas[1].id)));

        // No card is left in a channel: the one Bo replied to stays, as a plain message saying where its card went.
        for channel in [c(1), c(2)] {
            assert!(cards_in(&state.db, channel, &ada).await.is_empty());
        }
        for gone in [m(10), m(11), m(13)] {
            assert!(crate::chat::message_by_id(&state.db, gone).await.unwrap().is_none());
        }
        let kept = crate::chat::message_by_id(&state.db, m(12)).await.unwrap().unwrap();
        assert!(kept.permission.is_none() && kept.body.ends_with(MOVED), "{}", kept.body);
        assert!(crate::chat::message_by_id(&state.db, m(14)).await.unwrap().is_some());
        // The request whose first card went is found by its id, and decided from its copy.
        let found = super::super::resolve(&state.db, m(11)).await.unwrap().unwrap();
        assert_eq!(found.request, m(11));
        let decided = super::super::decide_with(&state, &bo, in_bos[0].id, false).await.unwrap().0;
        assert_eq!((decided.state.as_str(), decided.decided_by.as_deref()), ("denied", Some("Bo")));
        assert_eq!(cards_in(&state.db, adas, &ada).await[2].permission.as_ref().unwrap().state, "denied");

        // Once done, there is nothing left to do.
        let count = || {
            let db = state.db.clone();
            async move {
                let conn = db.conn().await;
                let mut rows = conn.query("SELECT (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM agent_requests)", ()).await.unwrap();
                let row = rows.next().await.unwrap().unwrap();
                (row.get::<i64>(0).unwrap(), row.get::<i64>(1).unwrap())
            }
        };
        let before = count().await;
        assert_eq!(relocate_in(&state.db, &files).await.unwrap(), 0);
        assert_eq!(count().await, before);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
